//! Per-folder view preferences, saved as `folder_prefs.json`.

use std::{
    collections::{BTreeMap, HashMap},
    io,
    path::Path,
};

use serde::{Deserialize, Serialize};

use super::FolderPreferences;
use crate::store::{self, Document};

/// Folders remembered before the least recently used one is forgotten.
pub const MAX_FOLDER_PREFS: usize = 1000;

/// How two spellings of a folder path are decided to be the same folder.
///
/// Neither rule touches the file system: no canonicalization, no symlink
/// resolution, so a lookup never blocks on a slow or offline volume.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PathRules {
    /// Case-insensitive for ASCII letters, `/` equals `\`, trailing separators
    /// are ignored and `\\?\` prefixes are dropped. Non-ASCII letters must
    /// match exactly.
    Windows,
    /// Exact spelling.
    Exact,
}

impl Default for PathRules {
    fn default() -> Self {
        Self::for_this_platform()
    }
}

impl PathRules {
    pub const fn for_this_platform() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Exact
        }
    }

    /// The comparison key of a path. The path's own spelling is stored
    /// separately, so display and diagnostics keep what the system reported.
    pub fn key(self, path: &str) -> String {
        match self {
            Self::Windows => {
                let separated = path.replace('/', "\\");
                let mut key = strip_verbatim_prefix(&separated);
                // Keep the separator of a drive root (“C:\”) and of a bare “\”.
                while key.len() > 1 && key.ends_with('\\') && !key[..key.len() - 1].ends_with(':') {
                    key.pop();
                }
                key.make_ascii_lowercase();
                key
            }
            Self::Exact => path.to_owned(),
        }
    }
}

/// Turns the extended spellings of a Windows path into the ordinary one, so
/// `\\?\C:\Users` and `C:\Users` name the same folder: `\\?\C:\x` becomes
/// `C:\x` and `\\?\UNC\server\share` becomes `\\server\share`. Other
/// verbatim forms (such as volume GUIDs) are left as they are. Expects `/`
/// to have been replaced with `\` already.
fn strip_verbatim_prefix(path: &str) -> String {
    let Some(rest) = path.strip_prefix(r"\\?\") else {
        return path.to_owned();
    };
    if let Some(share) = rest
        .get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case(r"UNC\"))
        .map(|_| &rest[4..])
    {
        return format!(r"\\{share}");
    }
    let bytes = rest.as_bytes();
    let starts_with_drive = bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
    if starts_with_drive {
        rest.to_owned()
    } else {
        path.to_owned()
    }
}

#[derive(Clone, Debug)]
struct Entry {
    /// The spelling the path was first saved with.
    spelling: String,
    preferences: FolderPreferences,
    /// 1 for the least recently used entry, counting up. Never read from disk.
    rank: u64,
}

/// The on-disk shape: `entries` is the format of earlier versions, and
/// `recency` lists the spellings from least to most recently used.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct FolderPreferencesFile {
    entries: BTreeMap<String, FolderPreferences>,
    recency: Vec<String>,
}

/// Preferences remembered for folders, indexed by [`PathRules`] key.
///
/// “Used” means shown or changed. A logical clock instead of timestamps keeps
/// eviction deterministic. Ranks are rebuilt from the saved order on load, so
/// a hand-edited file cannot overflow the clock.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "FolderPreferencesFile", into = "FolderPreferencesFile")]
pub struct FolderPreferencesStore {
    rules: PathRules,
    clock: u64,
    entries: HashMap<String, Entry>,
}

impl Default for FolderPreferencesStore {
    fn default() -> Self {
        Self::new(PathRules::for_this_platform())
    }
}

impl Document for FolderPreferencesStore {
    const FILE_NAME: &'static str = "folder_prefs.json";
    const DESCRIPTION: &'static str = "Folder view preferences";
    const VERSION: u32 = 1;
    const MAX_BYTES: u64 = 8 * 1024 * 1024;
}

impl From<FolderPreferencesFile> for FolderPreferencesStore {
    fn from(file: FolderPreferencesFile) -> Self {
        let mut store = Self::new(PathRules::for_this_platform());
        // Position in `recency` (1-based) is the rank; unlisted entries are
        // the oldest. Spellings that name the same folder keep the newest.
        let listed: HashMap<&str, u64> = (1_u64..)
            .zip(&file.recency)
            .map(|(position, spelling)| (spelling.as_str(), position))
            .collect();
        for (spelling, preferences) in file.entries {
            let rank = listed.get(spelling.as_str()).copied().unwrap_or(0);
            let key = store.rules.key(&spelling);
            let is_newer = store
                .entries
                .get(&key)
                .is_none_or(|existing| existing.rank < rank);
            if is_newer {
                store.entries.insert(
                    key,
                    Entry {
                        spelling,
                        preferences,
                        rank,
                    },
                );
            }
        }
        store.renumber_ranks();
        store
    }
}

impl From<FolderPreferencesStore> for FolderPreferencesFile {
    fn from(store: FolderPreferencesStore) -> Self {
        let mut by_use: Vec<_> = store.entries.into_values().collect();
        by_use.sort_by_key(|entry| entry.rank);
        Self {
            recency: by_use.iter().map(|entry| entry.spelling.clone()).collect(),
            entries: by_use
                .into_iter()
                .map(|entry| (entry.spelling, entry.preferences))
                .collect(),
        }
    }
}

impl FolderPreferencesStore {
    pub fn new(rules: PathRules) -> Self {
        Self {
            rules,
            clock: 0,
            entries: HashMap::new(),
        }
    }

    pub fn load(config_dir: &Path) -> io::Result<Self> {
        store::read_document(config_dir)
    }

    pub fn save(&self, config_dir: &Path) -> io::Result<()> {
        store::save_document(config_dir, self)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn key(&self, path: &Path) -> String {
        self.rules.key(&path.to_string_lossy())
    }

    /// The saved preferences for `path`, without counting as a use.
    pub fn get(&self, path: &Path) -> Option<FolderPreferences> {
        self.entries
            .get(&self.key(path))
            .map(|entry| entry.preferences)
    }

    /// The saved preferences for `path`, marking the folder as recently used.
    /// The new rank reaches disk with the next save; a lookup never needs one.
    pub fn get_and_touch(&mut self, path: &Path) -> Option<FolderPreferences> {
        let key = self.key(path);
        self.clock += 1;
        let entry = self.entries.get_mut(&key)?;
        entry.rank = self.clock;
        Some(entry.preferences)
    }

    pub fn set(&mut self, path: &Path, preferences: FolderPreferences) {
        let key = self.key(path);
        self.clock += 1;
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.preferences = preferences;
            entry.rank = self.clock;
            return;
        }
        self.entries.insert(
            key,
            Entry {
                spelling: path.to_string_lossy().into_owned(),
                preferences,
                rank: self.clock,
            },
        );
        self.evict_over_limit();
    }

    pub fn remove(&mut self, path: &Path) {
        let key = self.key(path);
        self.entries.remove(&key);
    }

    /// Renumbers the ranks to 1, 2, 3… in their current order and drops the
    /// least recently used entries over the limit.
    fn renumber_ranks(&mut self) {
        let mut ordered: Vec<_> = self.entries.drain().collect();
        ordered.sort_by(|(_, first), (_, second)| {
            first
                .rank
                .cmp(&second.rank)
                .then_with(|| first.spelling.cmp(&second.spelling))
        });
        let excess = ordered.len().saturating_sub(MAX_FOLDER_PREFS);
        ordered.drain(..excess);
        self.clock = 0;
        for (rank, (key, mut entry)) in (1_u64..).zip(ordered) {
            entry.rank = rank;
            self.clock = rank;
            self.entries.insert(key, entry);
        }
    }

    fn evict_over_limit(&mut self) {
        while self.entries.len() > MAX_FOLDER_PREFS {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.rank)
                .map(|(key, _)| key.clone())
            else {
                return;
            };
            self.entries.remove(&oldest);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::*;
    use crate::state::{LayoutMode, SortField};

    fn grid() -> FolderPreferences {
        FolderPreferences {
            layout: LayoutMode::Grid,
            ..FolderPreferences::default()
        }
    }

    fn details() -> FolderPreferences {
        FolderPreferences {
            layout: LayoutMode::Details,
            sort: SortField::Size,
            ..FolderPreferences::default()
        }
    }

    #[test]
    fn windows_rules_ignore_ascii_case_prefixes_and_separator_style() {
        let rules = PathRules::Windows;
        let plain = rules.key(r"C:\Users\Ada");
        assert_eq!(rules.key(r"c:\users\ada"), plain);
        assert_eq!(rules.key(r"\\?\C:\Users\Ada"), plain);
        assert_eq!(rules.key(r"\\?\c:\USERS\ada\"), plain);
        assert_eq!(rules.key("C:/Users/Ada"), plain);
        assert_eq!(
            rules.key(r"\\?\UNC\server\share\x"),
            rules.key(r"\\SERVER\share\x")
        );
        assert_ne!(rules.key(r"C:\Users\Ada"), rules.key(r"D:\Users\Ada"));
    }

    #[test]
    fn windows_rules_keep_drive_roots_and_leave_unknown_verbatim_forms() {
        let rules = PathRules::Windows;
        assert_eq!(rules.key(r"C:\"), r"c:\");
        assert_eq!(rules.key(r"\\?\C:\"), r"c:\");
        // A volume GUID has no ordinary spelling, so it is only case-folded.
        assert_eq!(
            rules.key(r"\\?\Volume{ABC}\x"),
            r"\\?\volume{abc}\x".to_owned()
        );
        // Only ASCII letters are folded.
        assert_ne!(rules.key(r"C:\Ärger"), rules.key(r"C:\ärger"));
    }

    #[test]
    fn exact_rules_distinguish_case_and_keep_the_spelling() {
        let rules = PathRules::Exact;
        assert_ne!(rules.key("/Users/Ada"), rules.key("/users/ada"));
        assert_eq!(rules.key("/Users/Ada"), "/Users/Ada");
    }

    #[test]
    fn spellings_of_one_folder_share_a_single_entry() {
        let mut store = FolderPreferencesStore::new(PathRules::Windows);
        store.set(Path::new(r"C:\Photos"), grid());
        store.set(Path::new(r"\\?\c:\photos"), details());
        assert_eq!(store.len(), 1);
        assert_eq!(store.get(Path::new("C:/PHOTOS")), Some(details()));
        // The first spelling is what gets saved.
        let file: FolderPreferencesFile = store.into();
        assert_eq!(file.recency, [r"C:\Photos"]);
    }

    #[test]
    fn the_least_recently_used_folder_is_forgotten_over_the_limit() {
        let mut store = FolderPreferencesStore::new(PathRules::Exact);
        for index in 0..MAX_FOLDER_PREFS {
            store.set(Path::new(&format!("/f{index}")), grid());
        }
        // Using the oldest folder protects it from eviction.
        assert!(store.get_and_touch(Path::new("/f0")).is_some());
        store.set(Path::new("/new"), details());

        assert_eq!(store.len(), MAX_FOLDER_PREFS);
        assert!(store.get(Path::new("/f0")).is_some());
        assert!(store.get(Path::new("/f1")).is_none());
        assert!(store.get(Path::new("/new")).is_some());
    }

    #[test]
    fn a_plain_lookup_does_not_count_as_a_use() {
        let mut store = FolderPreferencesStore::new(PathRules::Exact);
        for index in 0..MAX_FOLDER_PREFS {
            store.set(Path::new(&format!("/f{index}")), grid());
        }
        assert!(store.get(Path::new("/f0")).is_some());
        store.set(Path::new("/new"), details());
        assert!(store.get(Path::new("/f0")).is_none());
    }

    #[test]
    fn saved_order_survives_a_round_trip_and_ranks_are_renumbered() {
        let dir = tempdir().unwrap();
        let mut store = FolderPreferencesStore::default();
        store.set(Path::new("/a"), grid());
        store.set(Path::new("/b"), grid());
        store.set(Path::new("/c"), grid());
        store.get_and_touch(Path::new("/a"));
        store.save(dir.path()).unwrap();

        let mut loaded = FolderPreferencesStore::load(dir.path()).unwrap();
        assert_eq!(loaded.len(), 3);
        assert_eq!(loaded.clock, 3, "ranks restart at 1 instead of being saved");
        let file: FolderPreferencesFile = loaded.clone().into();
        assert_eq!(file.recency, ["/b", "/c", "/a"]);
        loaded.set(Path::new("/d"), details());
        assert_eq!(loaded.clock, 4);
    }

    #[test]
    fn files_of_earlier_versions_still_load() {
        let dir = tempdir().unwrap();
        let old = r#"{"entries":{"/work/photos":{"layout":"Gallery","sort":"Modified","descending":true,"grouped":false,"extensions":true,"size_column":true,"date_column":true,"large_icons":false}}}"#;
        fs::write(dir.path().join("folder_prefs.json"), old).unwrap();

        let loaded = FolderPreferencesStore::load(dir.path()).unwrap();
        let prefs = loaded.get(Path::new("/work/photos")).unwrap();
        assert_eq!(prefs.layout, LayoutMode::Gallery);
        assert!(prefs.descending);
    }

    #[test]
    fn a_file_over_the_limit_keeps_the_most_recent_entries() {
        let dir = tempdir().unwrap();
        let total = MAX_FOLDER_PREFS + 200;
        let entries: BTreeMap<_, _> = (0..total)
            .map(|index| (format!("/f{index:04}"), grid()))
            .collect();
        let recency: Vec<_> = (0..total).map(|index| format!("/f{index:04}")).collect();
        let file = FolderPreferencesFile { entries, recency };
        fs::write(
            dir.path().join("folder_prefs.json"),
            serde_json::to_vec(&file).unwrap(),
        )
        .unwrap();

        let loaded = FolderPreferencesStore::load(dir.path()).unwrap();
        assert_eq!(loaded.len(), MAX_FOLDER_PREFS);
        assert!(loaded.get(Path::new("/f0199")).is_none());
        assert!(loaded.get(Path::new("/f0200")).is_some());
        assert!(loaded.get(Path::new("/f1199")).is_some());
    }

    #[test]
    fn saved_numbers_cannot_overflow_the_clock() {
        let dir = tempdir().unwrap();
        // Ranks are not part of the file format, so unknown numeric fields in
        // an edited file are ignored and the clock starts from the entry count.
        let edited = r#"{"entries":{"/a":{"layout":"List","sort":"Name","descending":false,"grouped":false,"extensions":true,"size_column":true,"date_column":true,"large_icons":false,"rank":18446744073709551615}},"recency":["/a"],"clock":18446744073709551615}"#;
        fs::write(dir.path().join("folder_prefs.json"), edited).unwrap();

        let mut loaded = FolderPreferencesStore::load(dir.path()).unwrap();
        assert_eq!(loaded.clock, 1);
        loaded.set(Path::new("/b"), grid());
        loaded.get_and_touch(Path::new("/a"));
        assert_eq!(loaded.clock, 3);
    }

    #[test]
    fn a_newer_file_is_reported_instead_of_loaded() {
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("folder_prefs.json"),
            br#"{"version":9,"entries":{}}"#,
        )
        .unwrap();
        assert!(FolderPreferencesStore::load(dir.path()).is_err());
    }
}
