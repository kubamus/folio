//! Reading and writing Folio's small JSON state files.
//!
//! Every function here is synchronous and takes the settings folder as an
//! argument, so callers decide which thread runs the I/O and tests can point
//! at a temporary folder instead of the user's real configuration.
//!
//! A state file that cannot be understood is never silently replaced:
//! - missing: defaults, nothing to report;
//! - malformed or too large for this version: moved aside to
//!   `<name>.corrupt-<seconds>`, then defaults and a notice;
//! - written by a newer version, or unreadable right now: defaults in memory,
//!   the file stays untouched and must not be saved over (`writable == false`).

use std::{
    fs,
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Temporary files of [`write_atomic`] start with this, so leftovers from a
/// crash can be told apart from every other file in the folder.
const TEMP_FILE_PREFIX: &str = ".folio-write-";
/// Leftover temporary files younger than this may belong to a write that
/// another Folio process is making right now.
const STALE_TEMP_FILE_AGE: Duration = Duration::from_secs(60);
/// Oversized files are only scanned for their version up to this size.
/// Anything larger is left alone instead of being read to the end.
const VERSION_SCAN_LIMIT: u64 = 64 * 1024 * 1024;

/// A versioned JSON file stored in the settings folder.
///
/// The top-level JSON value must be an object. [`encode_document`] adds the
/// `"version"` field and the loaders check it before parsing. Files written
/// before versions existed have no such field and count as version 1.
pub trait Document: Serialize + DeserializeOwned + Default {
    const FILE_NAME: &'static str;
    /// Human-readable name used in messages, for example “Recent items”.
    const DESCRIPTION: &'static str;
    const VERSION: u32;
    /// Larger files are treated as malformed instead of being read into memory,
    /// and a document that would encode larger than this is never written.
    const MAX_BYTES: u64;
}

/// The result of loading one document: a usable value plus what to tell the user.
#[derive(Debug)]
pub struct Loaded<T> {
    pub value: T,
    /// `false` when saving would destroy data this version cannot read back,
    /// so the document must stay untouched for the rest of the session.
    pub writable: bool,
    pub notice: Option<String>,
}

impl<T: Default> Loaded<T> {
    fn defaults(writable: bool, notice: Option<String>) -> Self {
        Self {
            value: T::default(),
            writable,
            notice,
        }
    }
}

/// What reading a document's file found, before deciding what to do about it.
enum Inspection<T> {
    Missing,
    Ready(T),
    /// This version cannot use the contents: not JSON, the wrong shape, or
    /// larger than the document's limit.
    Damaged(String),
    NewerVersion,
    /// The file may be fine but cannot be read right now (permissions, a lock).
    Unreadable(String),
}

/// Loads a document for the application. Never fails: every problem becomes
/// defaults plus a notice, and a damaged file is moved aside.
pub fn load_document<T: Document>(folder: &Path) -> Loaded<T> {
    let path = folder.join(T::FILE_NAME);
    match inspect::<T>(&path) {
        Inspection::Missing => Loaded::defaults(true, None),
        Inspection::Ready(value) => Loaded {
            value,
            writable: true,
            notice: None,
        },
        Inspection::Damaged(reason) => quarantine::<T>(&path, reason),
        Inspection::NewerVersion => newer_version::<T>(),
        // Saving defaults over a file that is only unreadable right now
        // would lose real data.
        Inspection::Unreadable(detail) => Loaded::defaults(
            false,
            Some(format!(
                "Couldn’t read {} ({detail}). Changes won’t be saved in this session.",
                T::DESCRIPTION.to_lowercase()
            )),
        ),
    }
}

/// Loads a document without touching the file: defaults when it is missing,
/// an error for anything that [`load_document`] would set aside or protect.
pub fn read_document<T: Document>(folder: &Path) -> io::Result<T> {
    let path = folder.join(T::FILE_NAME);
    match inspect::<T>(&path) {
        Inspection::Missing => Ok(T::default()),
        Inspection::Ready(value) => Ok(value),
        Inspection::Damaged(reason) => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid {}: {reason}", T::FILE_NAME),
        )),
        Inspection::NewerVersion => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} was saved by a newer version of Folio", T::FILE_NAME),
        )),
        Inspection::Unreadable(detail) => Err(io::Error::other(detail)),
    }
}

/// Serializes `document` (with its version) and replaces its file atomically.
pub fn save_document<T: Document>(folder: &Path, document: &T) -> io::Result<()> {
    write_atomic(folder, T::FILE_NAME, &encode_document(document)?)
}

fn inspect<T: Document>(path: &Path) -> Inspection<T> {
    let bytes = match read_limited(path, T::MAX_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return inspect_oversized::<T>(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Inspection::Missing,
        Err(error) => return Inspection::Unreadable(error.to_string()),
    };
    let value: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => return Inspection::Damaged(error.to_string()),
    };
    // Serde would also accept a JSON array for a struct (reading it
    // position by position), so the shape is checked before parsing.
    let Some(fields) = value.as_object() else {
        return Inspection::Damaged("the top-level value is not a JSON object".into());
    };
    // Only a missing version means “version 1”. A version of any other type
    // says the file is not what this program wrote.
    match fields.get("version") {
        None => {}
        Some(version) => match version.as_u64() {
            Some(found) if found > u64::from(T::VERSION) => return Inspection::NewerVersion,
            Some(_) => {}
            None => {
                return Inspection::Damaged(format!(
                    "the version is {version}, not a whole number"
                ));
            }
        },
    }
    match serde_json::from_value(value) {
        Ok(value) => Inspection::Ready(value),
        Err(error) => Inspection::Damaged(error.to_string()),
    }
}

/// Handles a file larger than the document's limit. The size check must not
/// hide a newer version's file: such a file is left untouched, exactly like a
/// small one. Only a file that is oversized for *this* version is set aside.
fn inspect_oversized<T: Document>(path: &Path) -> Inspection<T> {
    inspect_oversized_within(path, VERSION_SCAN_LIMIT)
}

/// [`inspect_oversized`] with the scan limit as a parameter, so tests do not
/// need a 64 MiB file.
fn inspect_oversized_within<T: Document>(path: &Path, scan_limit: u64) -> Inspection<T> {
    let too_large = || Inspection::Damaged(format!("larger than {} bytes", T::MAX_BYTES));
    let too_large_to_check =
        || Inspection::Unreadable(format!("larger than {scan_limit} bytes, left unchanged"));
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) => return Inspection::Unreadable(error.to_string()),
    };
    match file.metadata() {
        Ok(info) if info.len() > scan_limit => return too_large_to_check(),
        Ok(_) => {}
        Err(error) => return Inspection::Unreadable(error.to_string()),
    }
    // Streams the file, skipping every value but `version`, so a large file
    // is never held in memory. The reader itself stops at the scan limit, in
    // case the file keeps growing after its size was checked.
    let mut reader = BufReader::new(file.take(scan_limit));
    let header = serde_json::from_reader::<_, VersionHeader>(&mut reader);
    if reader.get_ref().limit() == 0 {
        // The limit was reached before the end of the file was seen.
        return too_large_to_check();
    }
    match header {
        Ok(VersionHeader {
            version: Some(found),
        }) if found > u64::from(T::VERSION) => Inspection::NewerVersion,
        // A read failure says nothing about the contents, so the file may
        // still be a newer version's: leave it in place.
        Err(error) if error.is_io() => Inspection::Unreadable(error.to_string()),
        _ => too_large(),
    }
}

/// The only part of an oversized document that is looked at. Deserializing it
/// requires a JSON object (not an array) and a whole-number `version`.
struct VersionHeader {
    version: Option<u64>,
}

impl<'de> Deserialize<'de> for VersionHeader {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HeaderVisitor;

        impl<'de> serde::de::Visitor<'de> for HeaderVisitor {
            type Value = VersionHeader;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut fields: A,
            ) -> Result<Self::Value, A::Error> {
                let mut version = None;
                while let Some(name) = fields.next_key::<std::borrow::Cow<str>>()? {
                    if name == "version" {
                        version = Some(fields.next_value::<u64>()?);
                    } else {
                        fields.next_value::<serde::de::IgnoredAny>()?;
                    }
                }
                Ok(VersionHeader { version })
            }
        }

        deserializer.deserialize_map(HeaderVisitor)
    }
}

fn newer_version<T: Document>() -> Loaded<T> {
    Loaded::defaults(
        false,
        Some(format!(
            "{} was saved by a newer version of Folio. It’s ignored and left unchanged.",
            T::FILE_NAME
        )),
    )
}

/// Serializes a document including its version field. Fails with
/// [`io::ErrorKind::FileTooLarge`] when the result is larger than the loader
/// accepts, so a file that could not be read back is never written.
pub fn encode_document<T: Document>(document: &T) -> io::Result<Vec<u8>> {
    let mut value = serde_json::to_value(document)?;
    let serde_json::Value::Object(fields) = &mut value else {
        return Err(io::Error::other("State documents must be JSON objects"));
    };
    fields.insert("version".into(), T::VERSION.into());
    let bytes = serde_json::to_vec_pretty(&value)?;
    if bytes.len() as u64 > T::MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!(
                "{} would be larger than {} bytes",
                T::FILE_NAME,
                T::MAX_BYTES
            ),
        ));
    }
    Ok(bytes)
}

/// Writes `bytes` to `folder/file_name` so readers see the old or the new
/// content, never a partial file. The temporary file is created beside the
/// target (same volume) and removed automatically if any step fails.
pub fn write_atomic(folder: &Path, file_name: &str, bytes: &[u8]) -> io::Result<()> {
    write_atomic_with(folder, file_name, |file| file.write_all(bytes))
}

/// [`write_atomic`] for content that is produced while it is written, so a
/// large file never has to exist in memory as a whole.
pub fn write_atomic_with(
    folder: &Path,
    file_name: &str,
    write: impl FnOnce(&mut io::BufWriter<&fs::File>) -> io::Result<()>,
) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let temp = tempfile::Builder::new()
        .prefix(TEMP_FILE_PREFIX)
        .tempfile_in(folder)?;
    let mut writer = io::BufWriter::with_capacity(256 * 1024, temp.as_file());
    write(&mut writer)?;
    writer.flush()?;
    drop(writer);
    temp.as_file().sync_all()?;
    temp.persist(folder.join(file_name))
        .map_err(|error| error.error)?;
    Ok(())
}

/// Deletes temporary files that a crash left behind (see [`write_atomic`]).
/// Best effort, and blocking: call it from a background thread. Files that
/// are only seconds old are kept, since another running Folio may be writing.
pub fn remove_stale_temp_files(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let is_temp_file = entry
            .file_name()
            .to_string_lossy()
            .starts_with(TEMP_FILE_PREFIX);
        let is_stale = entry
            .metadata()
            .ok()
            .filter(fs::Metadata::is_file)
            .and_then(|info| info.modified().ok())
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= STALE_TEMP_FILE_AGE);
        if is_temp_file && is_stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Reads a file, returning `None` when it is larger than `limit`.
fn read_limited(path: &Path, limit: u64) -> io::Result<Option<Vec<u8>>> {
    let file = fs::File::open(path)?;
    let mut bytes = Vec::new();
    // Read one byte past the limit to tell “exactly at the limit” from “over”.
    file.take(limit + 1).read_to_end(&mut bytes)?;
    Ok((bytes.len() as u64 <= limit).then_some(bytes))
}

/// Moves an unreadable document aside and continues with defaults. When the
/// file cannot be moved, saving stays disabled so the original is not
/// overwritten.
fn quarantine<T: Document>(path: &Path, reason: String) -> Loaded<T> {
    let description = T::DESCRIPTION.to_lowercase();
    match move_aside(path) {
        Ok(backup) => Loaded::defaults(
            true,
            Some(format!(
                "Couldn’t read {description}, so Folio started with defaults. The damaged file was kept as {}.",
                backup.display()
            )),
        ),
        Err(error) => Loaded::defaults(
            false,
            Some(format!(
                "Couldn’t read {description} ({reason}) and couldn’t set the file aside ({error}). Changes won’t be saved in this session."
            )),
        ),
    }
}

/// Renames `path` to a unique `<name>.corrupt-<unix seconds>[-n]` sibling.
fn move_aside(path: &Path) -> io::Result<PathBuf> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("State file has no name"))?
        .to_string_lossy()
        .into_owned();
    for attempt in 0.. {
        let suffix = if attempt == 0 {
            String::new()
        } else {
            format!("-{attempt}")
        };
        let backup = path.with_file_name(format!("{name}.corrupt-{seconds}{suffix}"));
        if !backup.exists() {
            fs::rename(path, &backup)?;
            return Ok(backup);
        }
    }
    unreachable!("the loop only ends by returning")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[derive(Serialize, Deserialize, Default, PartialEq, Debug)]
    #[serde(default)]
    struct Sample {
        count: u32,
        label: String,
    }

    impl Document for Sample {
        const FILE_NAME: &'static str = "sample.json";
        const DESCRIPTION: &'static str = "Sample data";
        const VERSION: u32 = 2;
        const MAX_BYTES: u64 = 128;
    }

    fn save(folder: &Path, sample: &Sample) {
        save_document(folder, sample).unwrap();
    }

    fn folder_names(folder: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn documents_round_trip_with_their_version() {
        let folder = tempdir().unwrap();
        let sample = Sample {
            count: 7,
            label: "seven".into(),
        };
        save(folder.path(), &sample);

        let text = fs::read_to_string(folder.path().join("sample.json")).unwrap();
        assert!(text.contains("\"version\": 2"));
        let loaded = load_document::<Sample>(folder.path());
        assert_eq!(loaded.value, sample);
        assert!(loaded.writable && loaded.notice.is_none());
    }

    #[test]
    fn a_file_without_a_version_counts_as_version_one() {
        let folder = tempdir().unwrap();
        fs::write(folder.path().join("sample.json"), br#"{"count":4}"#).unwrap();
        let loaded = load_document::<Sample>(folder.path());
        assert_eq!(loaded.value.count, 4);
        assert!(loaded.writable && loaded.notice.is_none());
    }

    #[test]
    fn a_missing_document_loads_defaults_silently() {
        let folder = tempdir().unwrap();
        let loaded = load_document::<Sample>(folder.path());
        assert_eq!(loaded.value, Sample::default());
        assert!(loaded.writable && loaded.notice.is_none());
        assert_eq!(
            read_document::<Sample>(folder.path()).unwrap(),
            Sample::default()
        );
    }

    #[test]
    fn malformed_json_is_set_aside_and_defaults_are_used() {
        let folder = tempdir().unwrap();
        fs::write(folder.path().join("sample.json"), b"{ not json").unwrap();

        let loaded = load_document::<Sample>(folder.path());
        assert_eq!(loaded.value, Sample::default());
        assert!(loaded.writable);
        assert!(loaded.notice.unwrap().contains("sample.json.corrupt-"));
        let names = folder_names(folder.path());
        assert_eq!(names.len(), 1);
        assert!(names[0].starts_with("sample.json.corrupt-"));
    }

    #[test]
    fn strict_reading_reports_problems_without_touching_the_file() {
        let folder = tempdir().unwrap();
        fs::write(folder.path().join("sample.json"), b"{ not json").unwrap();
        assert!(read_document::<Sample>(folder.path()).is_err());
        assert_eq!(folder_names(folder.path()), ["sample.json"]);

        fs::write(folder.path().join("sample.json"), br#"{"version":3}"#).unwrap();
        assert!(read_document::<Sample>(folder.path()).is_err());
        assert_eq!(folder_names(folder.path()), ["sample.json"]);
    }

    #[test]
    fn repeated_corruption_never_overwrites_an_earlier_backup() {
        let folder = tempdir().unwrap();
        for _ in 0..3 {
            fs::write(folder.path().join("sample.json"), b"oops").unwrap();
            assert!(load_document::<Sample>(folder.path()).writable);
        }
        assert_eq!(folder_names(folder.path()).len(), 3);
    }

    #[test]
    fn wrong_field_types_count_as_malformed() {
        let folder = tempdir().unwrap();
        fs::write(folder.path().join("sample.json"), br#"{"count":"many"}"#).unwrap();
        let loaded = load_document::<Sample>(folder.path());
        assert!(loaded.writable && loaded.notice.is_some());
        assert_eq!(folder_names(folder.path()).len(), 1);
        assert_ne!(folder_names(folder.path())[0], "sample.json");
    }

    #[test]
    fn a_version_that_is_not_a_whole_number_or_a_list_is_malformed() {
        for contents in [
            r#"{"version":"2"}"#,
            r#"{"version":-1}"#,
            r#"{"version":1.5}"#,
            r#"{"version":null}"#,
            "[]",
            "[3]",
            r#"["sample"]"#,
        ] {
            let folder = tempdir().unwrap();
            fs::write(folder.path().join("sample.json"), contents).unwrap();

            let loaded = load_document::<Sample>(folder.path());

            assert!(loaded.writable, "{contents}");
            assert!(
                loaded.notice.unwrap().contains("sample.json.corrupt-"),
                "{contents}"
            );
            assert_eq!(loaded.value, Sample::default());
            assert_ne!(folder_names(folder.path())[0], "sample.json", "{contents}");
            assert!(read_document::<Sample>(folder.path()).is_ok());
        }
    }

    #[test]
    fn strict_reading_rejects_the_same_headers() {
        for contents in [r#"{"version":"2"}"#, "[]", "[3]"] {
            let folder = tempdir().unwrap();
            fs::write(folder.path().join("sample.json"), contents).unwrap();
            let error = read_document::<Sample>(folder.path()).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{contents}");
            assert_eq!(
                fs::read(folder.path().join("sample.json")).unwrap(),
                contents.as_bytes(),
                "reading never touches the file"
            );
        }
    }

    #[test]
    fn an_oversized_file_with_a_malformed_header_is_set_aside() {
        let padding = "x".repeat(200);
        for contents in [
            format!(r#"{{"version":"3","label":"{padding}"}}"#),
            format!(r#"["{padding}"]"#),
            format!(r#"[3,"{padding}"]"#),
        ] {
            let folder = tempdir().unwrap();
            fs::write(folder.path().join("sample.json"), &contents).unwrap();

            let loaded = load_document::<Sample>(folder.path());

            assert!(loaded.writable, "{contents}");
            assert_ne!(folder_names(folder.path())[0], "sample.json", "{contents}");
        }
    }

    #[test]
    fn a_newer_version_is_preserved_and_never_saved_over() {
        let folder = tempdir().unwrap();
        let original = br#"{"version":3,"count":9}"#;
        fs::write(folder.path().join("sample.json"), original).unwrap();

        let loaded = load_document::<Sample>(folder.path());
        assert_eq!(loaded.value, Sample::default());
        assert!(!loaded.writable);
        assert!(loaded.notice.unwrap().contains("newer version"));
        assert_eq!(
            fs::read(folder.path().join("sample.json")).unwrap(),
            original
        );
        assert_eq!(folder_names(folder.path()), ["sample.json"]);
    }

    #[test]
    fn an_oversized_document_is_treated_as_malformed() {
        let folder = tempdir().unwrap();
        fs::write(folder.path().join("sample.json"), vec![b' '; 129]).unwrap();
        let loaded = load_document::<Sample>(folder.path());
        assert!(loaded.writable && loaded.notice.is_some());
        assert_ne!(folder_names(folder.path())[0], "sample.json");
    }

    #[test]
    fn an_oversized_file_from_a_newer_version_is_left_untouched() {
        let folder = tempdir().unwrap();
        // `version` comes last, as it does in files this program writes, and
        // the padding makes the file larger than the 128-byte limit.
        let original = format!(r#"{{"label":"{}","version":3}}"#, "x".repeat(200));
        fs::write(folder.path().join("sample.json"), &original).unwrap();

        let loaded = load_document::<Sample>(folder.path());

        assert!(!loaded.writable);
        assert!(loaded.notice.unwrap().contains("newer version"));
        assert_eq!(
            fs::read(folder.path().join("sample.json")).unwrap(),
            original.as_bytes()
        );
        assert_eq!(folder_names(folder.path()), ["sample.json"]);
    }

    #[test]
    fn a_file_too_large_to_scan_is_protected_not_set_aside() {
        let folder = tempdir().unwrap();
        let path = folder.path().join("sample.json");
        let original = format!(r#"{{"label":"{}","version":3}}"#, "x".repeat(400));
        fs::write(&path, &original).unwrap();

        // Larger than the scan limit according to the file's size.
        assert!(matches!(
            inspect_oversized_within::<Sample>(&path, 100),
            Inspection::Unreadable(_)
        ));
        // The size was within the limit when checked, but the reader stops
        // before the end (a file that kept growing): same outcome.
        let file_size = original.len() as u64;
        assert!(matches!(
            inspect_oversized_within::<Sample>(&path, file_size - 1),
            Inspection::Unreadable(_)
        ));
        assert!(matches!(
            inspect_oversized_within::<Sample>(&path, file_size + 1),
            Inspection::NewerVersion
        ));
        assert_eq!(fs::read(&path).unwrap(), original.as_bytes());
    }

    #[test]
    fn an_oversized_file_from_this_version_is_set_aside() {
        let folder = tempdir().unwrap();
        let original = format!(r#"{{"label":"{}","version":2}}"#, "x".repeat(200));
        fs::write(folder.path().join("sample.json"), original).unwrap();

        let loaded = load_document::<Sample>(folder.path());

        assert!(loaded.writable);
        assert!(loaded.notice.unwrap().contains("sample.json.corrupt-"));
        assert_ne!(folder_names(folder.path())[0], "sample.json");
    }

    #[test]
    fn an_unreadable_path_disables_saving_without_touching_it() {
        let folder = tempdir().unwrap();
        // A directory where the file should be: reading fails with an I/O error
        // that is not “not found”.
        fs::create_dir(folder.path().join("sample.json")).unwrap();
        let loaded = load_document::<Sample>(folder.path());
        assert!(!loaded.writable);
        assert!(loaded.notice.is_some());
        assert!(folder.path().join("sample.json").is_dir());
    }

    #[test]
    fn a_document_larger_than_its_limit_is_never_written() {
        let folder = tempdir().unwrap();
        let sample = Sample {
            count: 1,
            label: "x".repeat(500),
        };
        let error = save_document(folder.path(), &sample).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
        assert!(folder_names(folder.path()).is_empty());
    }

    #[test]
    fn atomic_writes_replace_the_file_and_leave_no_temporary_files() {
        let folder = tempdir().unwrap();
        write_atomic(folder.path(), "sample.json", b"first").unwrap();
        write_atomic(folder.path(), "sample.json", b"second").unwrap();
        assert_eq!(
            fs::read(folder.path().join("sample.json")).unwrap(),
            b"second"
        );
        assert_eq!(folder_names(folder.path()), ["sample.json"]);
    }

    #[test]
    fn temporary_files_are_recognizable_and_only_stale_ones_are_removed() {
        let folder = tempdir().unwrap();
        write_atomic(folder.path(), "sample.json", b"kept").unwrap();
        let stale = folder.path().join(format!("{TEMP_FILE_PREFIX}stale"));
        let fresh = folder.path().join(format!("{TEMP_FILE_PREFIX}fresh"));
        let unrelated = folder.path().join("notes.tmp");
        for path in [&stale, &fresh, &unrelated] {
            fs::write(path, b"x").unwrap();
        }
        let long_ago = SystemTime::now() - Duration::from_secs(3600);
        fs::File::options()
            .write(true)
            .open(&stale)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();

        remove_stale_temp_files(folder.path());

        assert!(!stale.exists());
        assert!(
            fresh.exists(),
            "a recent file may be another process's write"
        );
        assert!(unrelated.exists());
        assert!(folder.path().join("sample.json").exists());
    }

    #[test]
    fn a_failed_replacement_keeps_the_old_file_and_cleans_up() {
        let folder = tempdir().unwrap();
        write_atomic(folder.path(), "sample.json", b"original").unwrap();
        // Replacing a directory with a file fails at the final rename.
        fs::create_dir(folder.path().join("blocked")).unwrap();
        assert!(write_atomic(folder.path(), "blocked", b"new").is_err());

        assert_eq!(
            fs::read(folder.path().join("sample.json")).unwrap(),
            b"original"
        );
        assert_eq!(folder_names(folder.path()), ["blocked", "sample.json"]);
    }
}
