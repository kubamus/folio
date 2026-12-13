use std::{ffi::OsStr, fs, io, path::Path};

use folio_core::{Directory, EntryKind, Scan};
use tempfile::tempdir;

fn read_all(path: &Path) -> Directory {
    let mut scan = Scan::open(path).unwrap();
    loop {
        let directory = scan.advance(|| false).unwrap();
        if directory.is_complete() {
            return directory;
        }
    }
}

#[test]
fn empty_and_missing_folders_are_distinct() {
    let parent = tempdir().unwrap();
    let empty = read_all(parent.path());
    assert!(empty.is_complete() && empty.is_empty());
    assert!(
        matches!(Scan::open(&parent.path().join("missing")), Err(e) if e.kind() == io::ErrorKind::NotFound)
    );
}

#[test]
fn sorts_folders_first_and_filters_unicode_without_reading_children() {
    let parent = tempdir().unwrap();
    let folder = parent.path().join("zeta");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("nested"), []).unwrap();
    for file in ["beta.txt", "alpha.txt", "ŁÓDŹ.txt"] {
        fs::write(parent.path().join(file), []).unwrap();
    }
    let directory = read_all(parent.path());
    let rows = directory.rows("", true, || false).unwrap();
    let names: Vec<_> = rows.iter().map(|&id| directory.entry(id).name()).collect();
    assert_eq!(names, ["zeta", "alpha.txt", "beta.txt", "ŁÓDŹ.txt"]);
    assert_eq!(directory.entry(rows[0]).kind(), EntryKind::Folder);
    assert_eq!(directory.entry(rows[1]).kind(), EntryKind::File);
    assert_eq!(directory.rows("łódź", true, || false).unwrap(), [rows[3]]);
    assert_eq!(directory.rows(".TXT", true, || false).unwrap(), rows[1..]);
    assert!(directory.rows("nested", true, || false).unwrap().is_empty());
}

#[test]
fn progressive_scans_keep_ids_and_honor_cancellation() {
    let parent = tempdir().unwrap();
    for id in 0..768 {
        fs::write(parent.path().join(format!("row-{id}")), []).unwrap();
    }
    let mut scan = Scan::open(parent.path()).unwrap();
    let first = scan.advance(|| false).unwrap();
    assert!(!first.is_empty() && !first.is_complete());
    let second = scan.advance(|| false).unwrap();
    assert!(second.len() > first.len());
    let last = scan.advance(|| false).unwrap();
    assert!(last.is_complete());
    let mut ids = last.rows("", true, || false).unwrap();
    ids.sort_unstable();
    assert!(ids.into_iter().eq(0..768));
    for id in 0..first.len() {
        assert_eq!(first.entry(id).name(), last.entry(id).name());
    }
    let mut scan = Scan::open(parent.path()).unwrap();
    scan.advance(|| false).unwrap();
    assert_eq!(
        scan.advance(|| true).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    assert_eq!(
        last.rows("", true, || true).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
}

#[test]
fn hidden_filter_respects_platform_conventions() {
    let parent = tempdir().unwrap();
    let hidden = parent.path().join(".hidden");
    fs::write(&hidden, []).unwrap();
    #[cfg(windows)]
    assert!(
        std::process::Command::new("attrib.exe")
            .arg("+H")
            .arg(&hidden)
            .status()
            .unwrap()
            .success()
    );
    let directory = read_all(parent.path());
    assert!(directory.rows("", false, || false).unwrap().is_empty());
    assert_eq!(directory.rows("", true, || false).unwrap().len(), 1);
    assert_eq!(directory.entry(0).name(), OsStr::new(".hidden"));
}

#[cfg(unix)]
#[test]
fn preserves_non_utf8_names_and_does_not_follow_links() {
    use std::os::unix::{ffi::OsStrExt, fs::symlink};
    let parent = tempdir().unwrap();
    let name = OsStr::from_bytes(b"bad-\xff");
    let written = fs::write(parent.path().join(name), []);
    // APFS rejects invalid UTF-8 before read_dir can see the entry. Still
    // exercise the symlink and a native filename on that volume.
    #[cfg(target_os = "macos")]
    let name = if written
        .as_ref()
        .is_err_and(|e| e.raw_os_error() == Some(92))
    {
        assert!(!parent.path().join(name).exists());
        let valid = OsStr::new("書類");
        fs::write(parent.path().join(valid), []).unwrap();
        valid
    } else {
        written.unwrap();
        name
    };
    #[cfg(not(target_os = "macos"))]
    written.unwrap();
    symlink(parent.path(), parent.path().join("cycle")).unwrap();
    let directory = read_all(parent.path());
    assert_eq!(directory.len(), 2);
    assert!((0..2).any(|id| directory.entry(id).name() == name));
    assert!((0..2).any(|id| directory.entry(id).kind() == EntryKind::Link));
}

#[test]
fn recursive_scan_exposes_relative_names_without_matching_parent_names() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("needle")).unwrap();
    fs::write(dir.path().join("needle/other.txt"), b"test").unwrap();
    fs::write(dir.path().join("needle/needle.png"), b"test").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path(), dir.path().join("needle/loop")).unwrap();
    let mut scan = Scan::recursive(dir.path(), true).unwrap();
    let directory = scan.advance(|| false).unwrap();
    assert!(directory.is_complete());
    let rows = directory.rows("needle", true, || false).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        Path::new(directory.entry(rows[1]).name()),
        Path::new("needle/needle.png")
    );
}
