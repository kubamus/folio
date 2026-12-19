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
    // Reading a shortcut or alias opens the file, which would download an
    // online-only item. Report nothing instead.
    if is_placeholder(path, &meta) {
        return None;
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

/// Avoid following links. On Windows that means symbolic links and junctions.
/// Other reparse points, such as cloud placeholders and compressed or
/// deduplicated files, are ordinary files and folders to the user. Cloud
/// placeholders are recognized separately by [`is_placeholder`].
pub fn is_redirect(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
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

// ---------------------------------------------------------------------------
// Cloud-backed folders
// ---------------------------------------------------------------------------

/// Where the content of a cloud-backed file lives right now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloudAvailability {
    /// Only a placeholder is on this device. Reading the content downloads it.
    OnlineOnly,
    /// The content is on this device and may be removed to free space.
    Local,
    /// The user asked the provider to always keep the content on this device.
    AlwaysKeep,
}

/// The sync state of one cloud-backed item, as far as the provider exposes it
/// through public file system metadata. Never read from the file content.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CloudState {
    pub availability: CloudAvailability,
    /// The provider has local changes it has not uploaded yet, or a download
    /// is in progress.
    pub syncing: bool,
    /// A provider-specific problem, in words for the user.
    pub error: Option<String>,
}

/// A broad reason a cloud provider could not supply a file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloudIssue {
    /// The sync app is not running.
    ProviderNotRunning,
    /// The provider cannot reach the cloud, so the file cannot be downloaded.
    Offline,
    /// The provider needs the user to sign in again.
    SignInRequired,
    /// The provider timed out or gave up on the request.
    TimedOut,
    /// The file is open in a program that blocks the provider.
    InUse,
    /// The account or device has no room left.
    OutOfSpace,
    /// The provider refused access.
    AccessDenied,
    /// The provider is not in a state to do this (not in sync, read-only).
    NotAvailable,
}

impl CloudIssue {
    pub fn explanation(self) -> &'static str {
        match self {
            Self::ProviderNotRunning => "The sync app is not running. Start it and try again.",
            Self::Offline => "The sync app cannot reach the cloud. Check the internet connection.",
            Self::SignInRequired => "The sync app needs you to sign in again.",
            Self::TimedOut => "The sync app did not answer in time. Try again later.",
            Self::InUse => "The file is in use. Close it in other programs and try again.",
            Self::OutOfSpace => "There is not enough space on this device or in the account.",
            Self::AccessDenied => "The sync app does not allow this action for this item.",
            Self::NotAvailable => {
                "The sync app cannot do this right now. Wait for syncing to finish."
            }
        }
    }
}

/// Explain a failure reported by a cloud provider.
pub fn cloud_issue(error: &io::Error) -> Option<CloudIssue> {
    classify_cloud_code(error.raw_os_error()?)
}

/// A folder tree that a sync provider manages on this device.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncRoot {
    pub provider: String,
    pub path: PathBuf,
}

// ---------------------------------------------------------------------------
// Native search engines (Windows Search, Spotlight)
// ---------------------------------------------------------------------------

/// Whether the operating system's own index covers a folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NativeCoverage {
    Indexed,
    NotIndexed,
    /// The search service cannot be asked, for example because it is turned
    /// off. The reason is shown to the user.
    Unavailable(String),
}

/// A question for the operating system's search index.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NativeQuery {
    /// Words that must all appear, each anywhere in the file name or, when
    /// `content` is set, anywhere in the content. A word may contain spaces
    /// (a quoted phrase).
    pub terms: Vec<String>,
    pub content: bool,
    pub tag: Option<String>,
    pub limit: usize,
}

// ---------------------------------------------------------------------------
// Network locations
// ---------------------------------------------------------------------------

/// A broad reason a network location cannot be used, derived from the
/// operating system's error code so that it can be explained in plain words.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NetworkIssue {
    /// The server or network cannot be reached.
    Unreachable,
    TimedOut,
    /// An established connection was lost.
    Disconnected,
    /// The server wants credentials the system does not have.
    AuthRequired,
    AccessDenied,
    /// The server or share does not exist.
    NotFound,
    /// The file is open elsewhere.
    Locked,
    /// The cached handle is no longer valid on the server.
    Stale,
}

impl NetworkIssue {
    pub fn explanation(self) -> &'static str {
        match self {
            Self::Unreachable => "The server or network cannot be reached.",
            Self::TimedOut => "The server did not answer in time.",
            Self::Disconnected => "The connection to the server was lost.",
            Self::AuthRequired => "The server needs a user name and password.",
            Self::AccessDenied => "You do not have permission to use this location.",
            Self::NotFound => "The server or shared folder was not found.",
            Self::Locked => "The item is in use by another computer or program.",
            Self::Stale => "The server no longer recognizes this item. Refresh the folder.",
        }
    }

    /// Whether trying again later can succeed without the user changing
    /// anything.
    pub fn is_transient(self) -> bool {
        matches!(
            self,
            Self::Unreachable | Self::TimedOut | Self::Disconnected | Self::Locked | Self::Stale
        )
    }
}

/// Explain an I/O failure on a network location, if the code is one that
/// network file systems report.
pub fn network_issue(error: &io::Error) -> Option<NetworkIssue> {
    if error.kind() == io::ErrorKind::TimedOut {
        return Some(NetworkIssue::TimedOut);
    }
    classify_network_code(error.raw_os_error()?)
}

/// One computer found on the network.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetworkServer {
    pub name: String,
}

/// One shared folder offered by a server.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NetworkShare {
    pub name: String,
    pub comment: String,
}

/// Run a helper program and collect its standard output. Polls so that the
/// caller can cancel, and kills the helper when `cancelled` is set or `timeout`
/// passes. Call on a worker thread.
pub fn run_helper(
    mut command: std::process::Command,
    cancelled: &std::sync::atomic::AtomicBool,
    timeout: std::time::Duration,
) -> io::Result<Vec<u8>> {
    use std::{
        io::Read,
        process::Stdio,
        sync::atomic::Ordering,
        time::{Duration, Instant},
    };
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut output = child.stdout.take().expect("piped output");
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = output.read_to_end(&mut bytes);
        bytes
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if cancelled.load(Ordering::Relaxed) || started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err(if cancelled.load(Ordering::Relaxed) {
                io::ErrorKind::Interrupted.into()
            } else {
                io::Error::new(io::ErrorKind::TimedOut, "The search service did not answer")
            });
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    let bytes = reader.join().unwrap_or_default();
    if status.success() {
        Ok(bytes)
    } else {
        Err(io::Error::other("The search service reported an error"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_inspection_never_opens_an_online_only_shortcut() {
        let folder = tempfile::tempdir().unwrap();
        let shortcut = folder.path().join("documents.lnk");
        fs::write(&shortcut, b"not a real shortcut").unwrap();
        #[cfg(windows)]
        {
            assert!(
                std::process::Command::new("attrib.exe")
                    .arg("+O")
                    .arg(&shortcut)
                    .status()
                    .unwrap()
                    .success()
            );
            assert_eq!(inspect_link(&shortcut), None);
        }
        #[cfg(not(windows))]
        let _ = shortcut;
    }

    #[test]
    fn timeouts_are_recognized_without_an_os_code() {
        let error = io::Error::from(io::ErrorKind::TimedOut);
        assert_eq!(network_issue(&error), Some(NetworkIssue::TimedOut));
        assert!(NetworkIssue::TimedOut.is_transient());
        assert!(!NetworkIssue::AuthRequired.is_transient());
    }

    #[cfg(windows)]
    #[test]
    fn junctions_and_symlinks_redirect_but_ordinary_folders_do_not() {
        let folder = tempfile::tempdir().unwrap();
        let target = folder.path().join("target");
        let junction = folder.path().join("junction");
        fs::create_dir(&target).unwrap();
        // `mklink /J` needs no elevated rights.
        let created = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&target)
            .output()
            .unwrap();
        assert!(created.status.success(), "{created:?}");
        assert!(is_redirect(&fs::symlink_metadata(&junction).unwrap()));
        assert!(!is_redirect(&fs::symlink_metadata(&target).unwrap()));
    }
}
