use std::io::Cursor;

use super::*;

const VECTOR_ARTIFACT: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../packaging/updates/test-vectors/artifact.bin"
));
const VECTOR_SHA256: &str = "77474e7e57e1db8fa43f883b8258c0d1bc439986b81102938710d839f453de8c";

fn vector_artifact() -> Artifact {
    Artifact {
        url: "https://downloads.invalid/a.exe".parse().unwrap(),
        sha256: VECTOR_SHA256.to_owned(),
        size: VECTOR_ARTIFACT.len() as u64,
    }
}

fn open_directory(root: &tempfile::TempDir) -> UpdateDirectory {
    UpdateDirectory::open(root.path().join("updates")).unwrap()
}

fn file_names(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn the_vector_artifact_is_staged_and_verified() {
    let root = tempfile::tempdir().unwrap();
    let directory = open_directory(&root);
    let destination = directory.staged_path("2.0.0".parse().unwrap(), "windows-x86_64", "exe");
    directory
        .stage(
            Cursor::new(VECTOR_ARTIFACT),
            &vector_artifact(),
            &destination,
        )
        .unwrap();
    assert_eq!(fs::read(&destination).unwrap(), VECTOR_ARTIFACT);
    verify_staged_file(&destination, &vector_artifact()).unwrap();
    // Nothing but the staged file is left behind.
    assert_eq!(
        file_names(&root.path().join("updates")),
        ["Folio-2.0.0-windows-x86_64.exe"]
    );
}

#[test]
fn changing_any_single_byte_of_the_artifact_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let directory = open_directory(&root);
    let destination = directory.staged_path("2.0.0".parse().unwrap(), "windows-x86_64", "exe");
    for position in 0..VECTOR_ARTIFACT.len() {
        let mut tampered = VECTOR_ARTIFACT.to_vec();
        tampered[position] ^= 1;
        let result = directory.stage(Cursor::new(tampered), &vector_artifact(), &destination);
        assert!(
            matches!(result, Err(UpdateError::Untrusted(_))),
            "byte {position}"
        );
    }
    assert!(!destination.exists());
    assert!(file_names(&root.path().join("updates")).is_empty());
}

#[test]
fn a_download_of_the_wrong_length_is_rejected() {
    let root = tempfile::tempdir().unwrap();
    let directory = open_directory(&root);
    let destination = directory.staged_path("2.0.0".parse().unwrap(), "windows-x86_64", "exe");
    let too_short = &VECTOR_ARTIFACT[..VECTOR_ARTIFACT.len() - 1];
    let mut too_long = VECTOR_ARTIFACT.to_vec();
    too_long.push(0);
    for body in [too_short.to_vec(), too_long, Vec::new()] {
        let result = directory.stage(Cursor::new(body), &vector_artifact(), &destination);
        assert!(matches!(result, Err(UpdateError::Untrusted(_))));
    }
    assert!(!destination.exists());
}

#[test]
fn a_download_larger_than_the_manifest_size_is_cut_off() {
    struct Endless(u64);
    impl Read for Endless {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.0 += buffer.len() as u64;
            buffer.fill(7);
            Ok(buffer.len())
        }
    }

    let root = tempfile::tempdir().unwrap();
    let directory = open_directory(&root);
    let mut endless = Endless(0);
    let destination = directory.staged_path("2.0.0".parse().unwrap(), "windows-x86_64", "exe");
    let result = directory.stage(&mut endless, &vector_artifact(), &destination);
    assert!(matches!(result, Err(UpdateError::Untrusted(_))));
    // It stopped reading right after the approved size instead of draining the stream.
    assert!(endless.0 <= 2 * READ_CHUNK_BYTES as u64);
}

#[test]
fn a_failing_download_leaves_nothing_behind() {
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("connection reset"))
        }
    }

    let root = tempfile::tempdir().unwrap();
    let directory = open_directory(&root);
    let destination = directory.staged_path("2.0.0".parse().unwrap(), "windows-x86_64", "exe");
    let result = directory.stage(Broken, &vector_artifact(), &destination);
    assert!(matches!(result, Err(UpdateError::Network(_))));
    assert!(file_names(&root.path().join("updates")).is_empty());
}

#[test]
fn a_staged_file_modified_afterwards_fails_verification() {
    let root = tempfile::tempdir().unwrap();
    let directory = open_directory(&root);
    let destination = directory.staged_path("2.0.0".parse().unwrap(), "windows-x86_64", "exe");
    directory
        .stage(
            Cursor::new(VECTOR_ARTIFACT),
            &vector_artifact(),
            &destination,
        )
        .unwrap();

    let mut replaced = VECTOR_ARTIFACT.to_vec();
    replaced[0] ^= 1;
    fs::write(&destination, &replaced).unwrap();
    assert!(verify_staged_file(&destination, &vector_artifact()).is_err());

    fs::write(&destination, &VECTOR_ARTIFACT[1..]).unwrap();
    assert!(verify_staged_file(&destination, &vector_artifact()).is_err());

    fs::remove_file(&destination).unwrap();
    assert!(verify_staged_file(&destination, &vector_artifact()).is_err());
}

#[test]
fn a_staged_folder_is_not_a_file() {
    let root = tempfile::tempdir().unwrap();
    assert!(verify_staged_file(root.path(), &vector_artifact()).is_err());
}

#[cfg(unix)]
#[test]
fn a_symbolic_link_is_not_accepted_as_the_staged_file() {
    let root = tempfile::tempdir().unwrap();
    let real = root.path().join("real");
    fs::write(&real, VECTOR_ARTIFACT).unwrap();
    let link = root.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(verify_staged_file(&link, &vector_artifact()).is_err());
}

#[cfg(unix)]
#[test]
fn a_world_writable_update_folder_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("updates");
    fs::create_dir(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(UpdateDirectory::open(path).is_err());
}

#[test]
fn the_newest_staged_version_is_remembered_between_runs() {
    let root = tempfile::tempdir().unwrap();
    let directory = open_directory(&root);
    assert_eq!(directory.newest_staged_version(), Version::default());
    directory
        .record_staged_version("1.4.2".parse().unwrap())
        .unwrap();
    assert_eq!(
        open_directory(&root).newest_staged_version().to_string(),
        "1.4.2"
    );
}

#[test]
fn a_damaged_version_record_falls_back_to_zero() {
    let root = tempfile::tempdir().unwrap();
    let directory = open_directory(&root);
    fs::write(
        root.path().join("updates").join(NEWEST_STAGED_FILE),
        b"{ nonsense",
    )
    .unwrap();
    assert_eq!(directory.newest_staged_version(), Version::default());
}

#[test]
fn another_process_must_wait_until_the_check_finishes() {
    let root = tempfile::tempdir().unwrap();
    let directory = open_directory(&root);
    let lock = directory.lock_for_check().unwrap();
    assert!(directory.lock_for_check().is_err());
    drop(lock);
    assert!(directory.lock_for_check().is_ok());
}

#[test]
fn stale_downloads_and_old_installers_are_removed_but_the_current_one_stays() {
    let root = tempfile::tempdir().unwrap();
    let directory = open_directory(&root);
    let folder = root.path().join("updates");
    let current = directory.staged_path("2.0.0".parse().unwrap(), "windows-x86_64", "exe");
    for name in [
        "Folio-2.0.0-windows-x86_64.exe",
        "Folio-1.5.0-windows-x86_64.exe",
        "download-abc.part",
        "Folio-notes.txt",
        "download-log.txt",
        NEWEST_STAGED_FILE,
        "notes.txt",
    ] {
        fs::write(folder.join(name), b"x").unwrap();
    }
    directory.remove_stale_files(&current);
    assert_eq!(
        file_names(&folder),
        [
            "Folio-2.0.0-windows-x86_64.exe",
            "Folio-notes.txt",
            "download-log.txt",
            NEWEST_STAGED_FILE,
            "notes.txt"
        ]
    );
}
