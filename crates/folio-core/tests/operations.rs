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
