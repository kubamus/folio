use folio_core::operations::{Conflict, Operation, Progress, child};
use std::{ffi::OsStr, fs, io, path::Path};
use tempfile::tempdir;

#[test]
fn editors_reject_traversal_and_reserved_names() {
    for name in ["", ".", "..", "a/b", "/evil", "folder/", "a\0b"] {
        assert!(
            child(Path::new("root"), OsStr::new(name)).is_err(),
            "{name}"
        );
    }
    #[cfg(windows)]
    for name in [
        "NUL.txt",
        "a:b",
        "C:evil",
        r"..\sibling",
        "Lpt3.abc",
        "trailing.",
    ] {
        assert!(child(Path::new("root"), OsStr::new(name)).is_err());
    }
}

#[test]
fn copied_tree_is_complete_or_absent_and_never_merged() {
    let dir = tempdir().unwrap();
    let from = dir.path().join("archive");
    let to = dir.path().join("target");
    fs::create_dir(&from).unwrap();
    fs::write(from.join("Łódź.txt"), b"abc").unwrap();
    let operation = Operation::Copy {
        from: from.clone(),
        to: to.clone(),
    };
    let cancelled = Progress::default();
    cancelled.cancel();
    assert_eq!(
        operation.run(Conflict::Ask, &cancelled).unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    assert!(!to.exists());
    let progress = Progress::default();
    operation.run(Conflict::Ask, &progress).unwrap();
    assert_eq!(fs::read(to.join("Łódź.txt")).unwrap(), b"abc");
    assert_eq!(progress.bytes(), 3);
    assert!(operation.run(Conflict::Replace, &progress).is_err());
    assert!(operation.run(Conflict::Skip, &progress).unwrap().is_none());
    let extra = operation
        .run(Conflict::KeepBoth, &progress)
        .unwrap()
        .unwrap();
    assert_eq!(extra.path(), dir.path().join("target (2)"));
    assert!(
        Operation::Copy {
            from: from.clone(),
            to: from.join("sub")
        }
        .run(Conflict::Ask, &progress)
        .is_err()
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
}

#[test]
fn move_undo_redo_rejects_reuse_and_intervening_edits() {
    let root = tempdir().unwrap();
    let from = root.path().join("old");
    let to = root.path().join("new");
    fs::write(&from, b"record").unwrap();
    let progress = Progress::default();
    let undo = Operation::Move {
        from: from.clone(),
        to: to.clone(),
    }
    .run(Conflict::Ask, &progress)
    .unwrap()
    .unwrap()
    .into_undo()
    .unwrap();
    fs::write(&from, b"unrelated").unwrap();
    assert!(undo.apply(&progress).is_err());
    assert_eq!(fs::read(&from).unwrap(), b"unrelated");
    fs::remove_file(&from).unwrap();
    let redo = undo.apply(&progress).unwrap().into_undo().unwrap();
    assert_eq!(fs::read(&from).unwrap(), b"record");
    let undo = redo.apply(&progress).unwrap().into_undo().unwrap();
    fs::write(&to, b"edited after rename").unwrap();
    assert!(undo.apply(&progress).is_err());
    assert!(!from.exists());
}

#[test]
fn create_is_exclusive_and_permanent_delete_has_no_undo() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("notes");
    let progress = Progress::default();
    Operation::CreateFile(file.clone())
        .run(Conflict::Ask, &progress)
        .unwrap();
    fs::write(&file, b"important").unwrap();
    assert!(
        Operation::CreateFile(file.clone())
            .run(Conflict::Replace, &progress)
            .is_err()
    );
    assert_eq!(fs::read(&file).unwrap(), b"important");
    assert!(
        Operation::DeletePermanently(file.clone())
            .run(Conflict::Ask, &progress)
            .unwrap()
            .unwrap()
            .into_undo()
            .is_none()
    );
    assert!(!file.exists());
}

#[test]
fn link_to_another_folder_cannot_escape_a_copy_or_deletion() {
    let dir = tempdir().unwrap();
    let from = dir.path().join("source");
    let outside = dir.path().join("outside");
    fs::create_dir(&from).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("keep"), b"safe").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, from.join("link")).unwrap();
    #[cfg(windows)]
    {
        let result=std::process::Command::new("powershell.exe")
            .args(["-NoProfile","-NonInteractive","-Command","New-Item -ItemType Junction -Path $env:FOLIO_LINK -Target $env:FOLIO_TARGET -ErrorAction Stop | Out-Null"])
            .env("FOLIO_LINK",from.join("link")).env("FOLIO_TARGET",&outside).status().unwrap();
        assert!(result.success());
    }
    let progress = Progress::default();
    let target = dir.path().join("copy");
    assert!(
        Operation::Copy {
            from: from.clone(),
            to: target.clone()
        }
        .run(Conflict::Ask, &progress)
        .is_err()
    );
    assert!(!target.exists());
    Operation::DeletePermanently(from)
        .run(Conflict::Ask, &progress)
        .unwrap();
    assert_eq!(fs::read(outside.join("keep")).unwrap(), b"safe");
}

#[test]
#[ignore = "Requires a desktop session with working native trash and restore support"]
fn recycle_and_restore_only_the_exact_item() {
    let root = tempdir().unwrap();
    let path = root.path().join("folio-recycle-test.txt");
    fs::write(&path, b"recover me").unwrap();
    let progress = Progress::default();
    let undo = Operation::Recycle(path.clone())
        .run(Conflict::Ask, &progress)
        .unwrap()
        .unwrap()
        .into_undo()
        .unwrap();
    assert!(!path.exists());
    fs::write(&path, b"collision").unwrap();
    assert!(undo.apply(&progress).is_err());
    fs::remove_file(&path).unwrap();
    undo.apply(&progress).unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"recover me");
}

#[test]
fn collision_cannot_damage_destination_or_replace_the_source() {
    let dir = tempdir().unwrap();
    let from = dir.path().join("from.txt");
    let to = dir.path().join("to.txt");
    fs::write(&from, b"new contents").unwrap();
    fs::write(&to, b"old contents").unwrap();
    let progress = Progress::default();
    let op = Operation::Copy {
        from: from.clone(),
        to: to.clone(),
    };
    assert_eq!(
        op.run(Conflict::Ask, &progress).unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(fs::read(&to).unwrap(), b"old contents");
    let copy = op.run(Conflict::KeepBoth, &progress).unwrap().unwrap();
    assert_eq!(copy.path(), dir.path().join("to (2).txt"));
    assert_eq!(fs::read(copy.path()).unwrap(), b"new contents");
    let same = Operation::Copy {
        from: from.clone(),
        to: from.clone(),
    };
    assert!(same.run(Conflict::Replace, &progress).is_err());
    assert_eq!(fs::read(&from).unwrap(), b"new contents");
}

#[cfg(windows)]
#[test]
fn locked_file_failure_preserves_both_files_and_cleans_staging() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempdir().unwrap();
    let source = dir.path().join("locked.txt");
    let destination = dir.path().join("existing.txt");
    fs::write(&source, b"new").unwrap();
    fs::write(&destination, b"old").unwrap();
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&source)
        .unwrap();
    let result = Operation::Copy {
        from: source.clone(),
        to: destination.clone(),
    }
    .run(Conflict::Replace, &Progress::default());
    assert!(result.is_err());
    drop(lock);
    assert_eq!(fs::read(&source).unwrap(), b"new");
    assert_eq!(fs::read(&destination).unwrap(), b"old");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[cfg(windows)]
#[test]
fn copy_preserves_alternate_streams_and_modified_time() {
    let root = tempdir().unwrap();
    let path = root.path().join("report.txt");
    fs::write(&path, b"report").unwrap();
    let stream = root.path().join("report.txt:extra");
    fs::write(stream, b"extra").unwrap();
    let target = root.path().join("duplicate.txt");
    Operation::Copy {
        from: path.clone(),
        to: target.clone(),
    }
    .run(Conflict::Ask, &Progress::default())
    .unwrap();
    assert_eq!(
        fs::read(root.path().join("duplicate.txt:extra")).unwrap(),
        b"extra"
    );
    assert_eq!(
        fs::metadata(target).unwrap().modified().unwrap(),
        fs::metadata(path).unwrap().modified().unwrap()
    );
}

#[test]
fn guarded_removal_rejects_replaced_items() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("draft");
    fs::write(&path, b"first").unwrap();
    let removal = folio_core::operations::Removal::prepare(path.clone(), true).unwrap();
    fs::remove_file(&path).unwrap();
    fs::write(&path, b"changed after confirmation opened").unwrap();
    assert!(
        Operation::RemoveConfirmed(removal)
            .run(Conflict::Ask, &Progress::default())
            .is_err()
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        b"changed after confirmation opened"
    );
}

#[cfg(windows)]
#[test]
fn copy_and_rename_beyond_legacy_windows_path_limit() {
    let root = tempdir().unwrap();
    let mut parent = root.path().to_owned();
    for _ in 0..6 {
        parent.push("a".repeat(55));
    }
    fs::create_dir_all(&parent).unwrap();
    let from = parent.join("报告.txt");
    let to = parent.join("copy.txt");
    fs::write(&from, b"record").unwrap();
    let progress = Progress::default();
    Operation::Copy {
        from: from.clone(),
        to: to.clone(),
    }
    .run(Conflict::Ask, &progress)
    .unwrap();
    let renamed = parent.join("Łódź.txt");
    Operation::Move {
        from: to.clone(),
        to: renamed.clone(),
    }
    .run(Conflict::Ask, &progress)
    .unwrap();
    assert_eq!(fs::read(renamed).unwrap(), b"record");
    assert_eq!(fs::read(from).unwrap(), b"record");
    assert!(!to.exists());
}

#[test]
fn copy_folder_preserves_modified_time() {
    let root = tempdir().unwrap();
    let from = root.path().join("source-dir");
    let to = root.path().join("copied-dir");
    fs::create_dir(&from).unwrap();
    fs::write(from.join("child.txt"), b"data").unwrap();
    let expected = fs::metadata(&from).unwrap().modified().unwrap();
    Operation::Copy {
        from: from.clone(),
        to: to.clone(),
    }
    .run(Conflict::Ask, &Progress::default())
    .unwrap();
    assert_eq!(fs::metadata(&to).unwrap().modified().unwrap(), expected);
}

#[cfg(windows)]
#[test]
fn offline_cloud_placeholder_is_detected_and_not_copied() {
    let root = tempdir().unwrap();
    let placeholder = root.path().join("cloud.bin");
    fs::write(&placeholder, b"placeholder").unwrap();
    assert!(
        std::process::Command::new("attrib.exe")
            .arg("+O")
            .arg(&placeholder)
            .status()
            .unwrap()
            .success()
    );
    let meta = fs::symlink_metadata(&placeholder).unwrap();
    assert!(folio_platform::is_placeholder(&placeholder, &meta));
    let target = root.path().join("copied.bin");
    assert!(
        Operation::Copy {
            from: placeholder.clone(),
            to: target.clone(),
        }
        .run(Conflict::Ask, &Progress::default())
        .is_err()
    );
    assert!(!target.exists());
}
