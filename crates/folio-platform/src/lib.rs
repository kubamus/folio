//! OS-specific file manager services. Call these on worker threads.
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;

use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinkKind {
    Symlink,
    MacAlias,
    WindowsShortcut,
}

impl LinkKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Symlink => "Symbolic link",
            Self::MacAlias => "macOS alias",
            Self::WindowsShortcut => "Windows shortcut",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkInfo {
    pub kind: LinkKind,
    pub target: Option<PathBuf>,
    pub broken: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileAttributes {
    pub readonly: bool,
    pub hidden: bool,
    pub unix_mode: Option<u32>,
    pub windows_attributes: Option<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OpenWithApp {
    pub name: String,
    pub path: PathBuf,
}

/// Inspect whether `path` is a symlink, macOS alias, or Windows shortcut and
/// resolve its target if available without modifying the filesystem.
pub fn inspect_link(path: &Path) -> Option<LinkInfo> {
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.is_symlink() {
        let target = fs::read_link(path).ok();
        let broken = fs::metadata(path).is_err();
        return Some(LinkInfo {
            kind: LinkKind::Symlink,
            target,
            broken,
        });
    }
    inspect_platform_link(path, &meta)
}

/// Create a symbolic link at `link_path` pointing to `target`.
pub fn create_symlink(target: &Path, link_path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path)
    }
    #[cfg(windows)]
    {
        let is_dir = fs::metadata(target).is_ok_and(|meta| meta.is_dir());
        if is_dir {
            std::os::windows::fs::symlink_dir(target, link_path)
        } else {
            std::os::windows::fs::symlink_file(target, link_path)
        }
    }
}

/// Read supported permissions and platform attributes for `path`.
pub fn read_attributes(path: &Path) -> io::Result<FileAttributes> {
    let meta = fs::symlink_metadata(path)?;
    let readonly = meta.permissions().readonly();
    #[cfg(unix)]
    let (hidden, unix_mode, windows_attributes) = {
        use std::os::unix::fs::PermissionsExt;
        let hidden = path
            .file_name()
            .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."));
        (hidden, Some(meta.permissions().mode() & 0o7777), None)
    };
    #[cfg(windows)]
    let (hidden, unix_mode, windows_attributes) = {
        use std::os::windows::fs::MetadataExt;
        let attrs = meta.file_attributes();
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        (attrs & FILE_ATTRIBUTE_HIDDEN != 0, None, Some(attrs))
    };
    Ok(FileAttributes {
        readonly,
        hidden,
        unix_mode,
        windows_attributes,
    })
}

/// Toggle the read-only permission flag on `path`.
pub fn set_readonly(path: &Path, readonly: bool) -> io::Result<()> {
    let mut perms = fs::symlink_metadata(path)?.permissions();
    perms.set_readonly(readonly);
    fs::set_permissions(path, perms)
}

/// Set Unix permission mode bits (e.g. `0o755`) on Unix platforms.
pub fn set_unix_mode(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(mode & 0o7777);
        fs::set_permissions(path, perms)
    }
    #[cfg(not(unix))]
    {
        let _ = (path, mode);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Unix mode bits are not supported on this platform",
        ))
    }
}

/// Collect extended platform-specific metadata key-value pairs for Properties.
pub fn extended_metadata(path: &Path) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    if let Some(link) = inspect_link(path) {
        rows.push(("Link type".into(), link.kind.label().into()));
        if let Some(target) = link.target {
            let status = if link.broken { " (broken)" } else { "" };
            rows.push((
                "Link target".into(),
                format!("{}{status}", target.display()),
            ));
        }
    }
    rows.extend(platform_metadata(path));
    rows
}

/// Avoid following Windows junctions and hydrating cloud placeholders.
pub fn is_redirect(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x400;
        metadata.file_attributes() & REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

pub fn is_placeholder(path: &Path, metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const OFFLINE_OR_RECALL: u32 = 0x1000 | 0x40000 | 0x400000;
        let _ = path;
        metadata.file_attributes() & OFFLINE_OR_RECALL != 0
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        const SF_DATALESS: u32 = 0x40000000;
        metadata.st_flags() & SF_DATALESS != 0
            || path.extension().is_some_and(|ext| ext == "icloud")
    }
}

pub fn checked_text(path: &Path) -> io::Result<&str> {
    path.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "This operation requires a Unicode path",
        )
    })
}
