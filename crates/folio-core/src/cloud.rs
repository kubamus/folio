//! Cloud-backed folders: provider recognition, safeguards against accidental
//! downloads, explicit downloads, and sync conflict copies.
//!
//! The rule for the whole application: **only an explicit user action may read
//! the content of an online-only item.** Listing, metadata, icons, search
//! indexing and previews use [`ensure_local`] or the placeholder check before
//! they open a file, and show a download action instead of reading it.

use std::{
    fmt, fs, io,
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

use folio_platform::SyncRoot;

/// The error returned when something other than an explicit download tries to
/// read an online-only item.
#[derive(Debug)]
pub struct OnlineOnlyError {
    name: String,
}

impl OnlineOnlyError {
    pub fn for_path(path: &Path) -> Self {
        Self {
            name: path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
                .into_owned(),
        }
    }
}

impl fmt::Display for OnlineOnlyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "“{}” is stored online only. Download it to use it here.",
            self.name
        )
    }
}

impl std::error::Error for OnlineOnlyError {}

/// Whether `error` says an item was refused because it is online only.
pub fn is_online_only_error(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|inner| inner.is::<OnlineOnlyError>())
}

/// Look at an item without opening it and refuse it when its content is not
/// on this device. Call this before any code that reads file content.
pub fn ensure_local(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    if folio_platform::is_placeholder(path, &metadata) {
        return Err(io::Error::other(OnlineOnlyError::for_path(path)));
    }
    Ok(metadata)
}

/// How a download request ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Download {
    /// The system continues in the background. Refresh to see the result.
    Started,
    /// The content was read from the provider and is now on this device.
    Completed { bytes: u64 },
}

/// Make an online-only file available on this device. Only call this because
/// the user asked for this file. Blocks until a provider that downloads on
/// read has delivered everything, so run it on a worker. `bytes` receives the
/// progress.
pub fn download(path: &Path, cancelled: &AtomicBool, bytes: &AtomicU64) -> io::Result<Download> {
    if folio_platform::cloud_start_download(path)? {
        return Ok(Download::Started);
    }
    // Providers on Windows download a placeholder when its content is read.
    let mut file = fs::File::open(path)?;
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let count = file.read(&mut buffer)?;
        if count == 0 {
            return Ok(Download::Completed { bytes: total });
        }
        total += count as u64;
        bytes.store(total, Ordering::Relaxed);
    }
}

/// The sync roots of the cloud providers on this device.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Providers {
    roots: Vec<SyncRoot>,
}

/// The provider a folder in the user's home belongs to, by its usual name.
/// Providers register real sync roots with the system where it exposes them;
/// this covers the others that follow naming conventions.
pub fn provider_for_folder_name(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    [
        ("onedrive", "OneDrive"),
        ("dropbox", "Dropbox"),
        ("google drive", "Google Drive"),
        ("googledrive", "Google Drive"),
        ("iclouddrive", "iCloud Drive"),
        ("icloud", "iCloud Drive"),
        ("box", "Box"),
        ("pcloud", "pCloud"),
        ("nextcloud", "Nextcloud"),
        ("mega", "MEGA"),
        ("proton drive", "Proton Drive"),
        ("sync", "Sync.com"),
    ]
    .into_iter()
    .find(|(prefix, _)| {
        lower == *prefix
            || lower
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with([' ', '-', '_']))
    })
    .map(|(_, provider)| provider)
}

impl Providers {
    pub fn from_roots(roots: Vec<SyncRoot>) -> Self {
        Self { roots }
    }

    /// Ask the system for registered sync roots, then add well-known folders
    /// in `home` that no registration covered. Reads directory names only.
    /// Blocks, so run it on a worker.
    pub fn detect(home: &Path) -> Self {
        let mut roots = folio_platform::sync_roots();
        let mut known = |provider: &str, path: PathBuf| {
            if !roots.iter().any(|root| root.path == path) && path.is_dir() {
                roots.push(SyncRoot {
                    provider: provider.to_owned(),
                    path,
                });
            }
        };
        for variable in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
            if let Some(path) = std::env::var_os(variable).filter(|value| !value.is_empty()) {
                known("OneDrive", PathBuf::from(path));
            }
        }
        let mut named = Vec::new();
        if let Ok(entries) = fs::read_dir(home) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(provider) = provider_for_folder_name(&name.to_string_lossy()) {
                    named.push((provider, entry.path()));
                }
            }
        }
        for (provider, path) in named {
            known(provider, path);
        }
        roots.sort_by(|left, right| left.path.cmp(&right.path));
        Self { roots }
    }

    pub fn roots(&self) -> &[SyncRoot] {
        &self.roots
    }

    /// The provider root that contains `path`. The deepest root wins.
    pub fn provider_for(&self, path: &Path) -> Option<&SyncRoot> {
        self.roots
            .iter()
            .filter(|root| path.starts_with(&root.path))
            .max_by_key(|root| root.path.as_os_str().len())
    }
}

/// If `file_name` looks like a copy a sync provider made to keep both sides of
/// a conflict, the name of the file it was copied from. This is a naming
/// heuristic: callers must check that the original exists before saying so.
///
/// Recognized forms:
/// - `report (Ann's conflicted copy 2026-01-02).docx` (Dropbox, Nextcloud),
/// - `report.sync-conflict-20260102-120000-ABCDEFG.docx` (Syncthing),
/// - `report-COMPUTERNAME.docx` (OneDrive; needs `computer_name`).
pub fn conflict_original(file_name: &str, computer_name: Option<&str>) -> Option<String> {
    let (stem, extension) = match file_name.rfind('.') {
        Some(dot) if dot > 0 => (&file_name[..dot], &file_name[dot..]),
        _ => (file_name, ""),
    };
    if let Some(open) = stem.rfind(" (")
        && stem.ends_with(')')
        && stem[open..].to_lowercase().contains("conflicted copy")
    {
        return Some(format!("{}{extension}", &stem[..open]));
    }
    if let Some(marker) = stem.find(".sync-conflict-") {
        return Some(format!("{}{extension}", &stem[..marker]));
    }
    let computer = computer_name.filter(|name| !name.is_empty())?;
    let suffix = format!("-{}", computer.to_lowercase());
    let lower = stem.to_lowercase();
    // OneDrive numbers repeated conflicts: `report-PC-1.docx`.
    let trimmed = lower
        .rsplit_once('-')
        .filter(|(_, tail)| !tail.is_empty() && tail.chars().all(|ch| ch.is_ascii_digit()))
        .map_or(lower.as_str(), |(head, _)| head);
    if trimmed.ends_with(&suffix) && trimmed.len() > suffix.len() {
        return Some(format!(
            "{}{extension}",
            &stem[..trimmed.len() - suffix.len()]
        ));
    }
    None
}

/// A short label for a state, for badges and accessibility text.
pub fn availability_label(state: &folio_platform::CloudState) -> &'static str {
    use folio_platform::CloudAvailability::*;
    match (state.availability, state.syncing) {
        (OnlineOnly, true) => "Downloading",
        (OnlineOnly, false) => "Online only",
        (AlwaysKeep, true) => "Always keep on this device · syncing",
        (AlwaysKeep, false) => "Always keep on this device",
        (Local, true) => "Syncing",
        (Local, false) => "On this device",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn conflict_copies_are_traced_to_their_original() {
        assert_eq!(
            conflict_original("Budget (Ann's conflicted copy 2026-01-02).xlsx", None).as_deref(),
            Some("Budget.xlsx")
        );
        assert_eq!(
            conflict_original("notes.sync-conflict-20260102-120000-ABCDEFG.md", None).as_deref(),
            Some("notes.md")
        );
        assert_eq!(
            conflict_original("Plan-DESKTOP-7K2.docx", Some("desktop-7k2")).as_deref(),
            Some("Plan.docx")
        );
        assert_eq!(
            conflict_original("Plan-DESKTOP-7K2-3.docx", Some("DESKTOP-7K2")).as_deref(),
            Some("Plan.docx")
        );
        assert_eq!(
            conflict_original("Plan-final.docx", Some("DESKTOP-7K2")),
            None
        );
        assert_eq!(
            conflict_original("-DESKTOP-7K2.docx", Some("DESKTOP-7K2")),
            None
        );
        assert_eq!(conflict_original("holiday (2).jpg", None), None);
    }

    #[test]
    fn provider_names_follow_conventions() {
        assert_eq!(
            provider_for_folder_name("OneDrive - Contoso"),
            Some("OneDrive")
        );
        assert_eq!(provider_for_folder_name("Dropbox"), Some("Dropbox"));
        assert_eq!(
            provider_for_folder_name("Google Drive"),
            Some("Google Drive")
        );
        assert_eq!(
            provider_for_folder_name("iCloudDrive"),
            Some("iCloud Drive")
        );
        assert_eq!(provider_for_folder_name("Boxing"), None);
        assert_eq!(provider_for_folder_name("Documents"), None);
    }

    #[test]
    fn the_deepest_sync_root_names_the_provider() {
        let providers = Providers::from_roots(vec![
            SyncRoot {
                provider: "Outer".into(),
                path: PathBuf::from("/home/a/Sync"),
            },
            SyncRoot {
                provider: "Inner".into(),
                path: PathBuf::from("/home/a/Sync/Work"),
            },
        ]);
        let inside = Path::new("/home/a/Sync/Work/file.txt");
        assert_eq!(providers.provider_for(inside).unwrap().provider, "Inner");
        assert!(providers.provider_for(Path::new("/home/a/Other")).is_none());
        assert!(
            providers
                .provider_for(Path::new("/home/a/Syncing/file"))
                .is_none()
        );
    }

    #[test]
    fn local_files_pass_the_hydration_check() {
        let folder = tempdir().unwrap();
        let file = folder.path().join("local.txt");
        fs::write(&file, b"data").unwrap();
        assert_eq!(ensure_local(&file).unwrap().len(), 4);
        assert_eq!(
            ensure_local(&folder.path().join("missing"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[cfg(windows)]
    #[test]
    fn online_only_files_are_refused_without_being_opened() {
        let folder = tempdir().unwrap();
        let file = folder.path().join("remote.bin");
        fs::write(&file, b"placeholder").unwrap();
        assert!(
            std::process::Command::new("attrib.exe")
                .arg("+O")
                .arg(&file)
                .status()
                .unwrap()
                .success()
        );
        let error = ensure_local(&file).unwrap_err();
        assert!(is_online_only_error(&error));
        assert!(error.to_string().contains("remote.bin"));
        assert!(!is_online_only_error(&io::Error::other("other")));
    }

    #[test]
    fn a_download_reads_a_file_and_reports_progress() {
        let folder = tempdir().unwrap();
        let file = folder.path().join("data.bin");
        fs::write(&file, vec![7u8; 3 * 1024 * 1024 + 5]).unwrap();
        let bytes = AtomicU64::new(0);
        let outcome = download(&file, &AtomicBool::new(false), &bytes);
        #[cfg(windows)]
        {
            assert_eq!(
                outcome.unwrap(),
                Download::Completed {
                    bytes: 3 * 1024 * 1024 + 5
                }
            );
            assert_eq!(bytes.load(Ordering::Relaxed), 3 * 1024 * 1024 + 5);
        }
        #[cfg(not(windows))]
        let _ = outcome;
    }

    #[cfg(windows)]
    #[test]
    fn a_cancelled_download_stops_before_reading() {
        let folder = tempdir().unwrap();
        let file = folder.path().join("data.bin");
        fs::write(&file, b"data").unwrap();
        let error = download(&file, &AtomicBool::new(true), &AtomicU64::new(0)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Interrupted);
    }
}
