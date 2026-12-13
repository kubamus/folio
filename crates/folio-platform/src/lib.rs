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

use std::{fs, io, path::Path};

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
