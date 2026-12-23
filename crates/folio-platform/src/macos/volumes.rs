//! Which mounted volumes to show, and by what name.

use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path};

use objc2_foundation::{NSFileManager, NSString};

/// The name Finder shows for the volume mounted at `root`, such as
/// `Macintosh HD` for `/`. `None` for a volume that macOS keeps out of file
/// managers, such as the system's own volumes below `/System/Volumes`.
pub fn volume_name(root: &Path) -> Option<String> {
    let path = CString::new(root.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statfs` holds only integers and character arrays, for which
    // all-zero bytes are a valid value.
    let mut volume = unsafe { std::mem::zeroed::<libc::statfs>() };
    // SAFETY: the path is NUL terminated and `volume` is a writable record.
    if unsafe { libc::statfs(path.as_ptr(), &mut volume) } != 0 {
        return None;
    }
    if volume.f_flags & libc::MNT_DONTBROWSE as u32 != 0 {
        return None;
    }
    let path = NSString::from_str(crate::checked_text(root).ok()?);
    let name = NSFileManager::defaultManager().displayNameAtPath(&path);
    Some(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_startup_disk_is_shown_by_name_and_system_volumes_are_not() {
        let name = volume_name(Path::new("/")).unwrap();
        assert!(!name.is_empty() && name != "/", "{name:?}");
        assert_eq!(volume_name(Path::new("/System/Volumes/Data")), None);
        assert_eq!(volume_name(Path::new("/dev")), None);
        assert_eq!(volume_name(Path::new("/definitely/not/mounted")), None);
    }
}
