//! Helpers for tests that need links and hidden items on every platform.

use std::{fs, path::Path};

#[cfg(windows)]
use std::process::Command;

/// Make `link` a folder link (a symbolic link, or a junction on Windows,
/// which needs no special rights) that points at `target`.
pub fn make_folder_link(link: &Path, target: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    assert!(
        Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap()
            .status
            .success(),
        "could not create a junction"
    );
}

/// Replace the real folder `folder` with a link to `target`.
pub fn replace_folder_with_link(folder: &Path, target: &Path) {
    fs::remove_dir_all(folder).unwrap();
    make_folder_link(folder, target);
}

/// Mark `path` hidden. Names that start with a dot are hidden on macOS and
/// Linux already; Windows needs the hidden attribute.
pub fn hide(path: &Path) {
    #[cfg(windows)]
    assert!(
        Command::new("attrib.exe")
            .arg("+H")
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
    #[cfg(not(windows))]
    let _ = path;
}

/// Mark `path` as online-only, as a cloud provider's placeholder is. Only
/// Windows can do this without a provider.
#[cfg(windows)]
pub fn make_online_only(path: &Path) {
    assert!(
        Command::new("attrib.exe")
            .arg("+O")
            .arg(path)
            .status()
            .unwrap()
            .success()
    );
}
