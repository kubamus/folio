//! Persistent application state: session restore, crash detection, per-folder
//! view preferences, recent history, customizable toolbar, and keyboard
//! shortcuts with conflict detection.

use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::{
    search::SearchSettings,
    store::{self, Document},
};

mod folder_prefs;
mod session;

pub use folder_prefs::{FolderPreferencesStore, MAX_FOLDER_PREFS, PathRules};
pub use session::{
    MAX_HISTORY_PER_PANE, MAX_TABS_PER_WINDOW, MAX_WINDOWS, PaneSession, SessionState, TabSession,
    WindowSession,
};

const MAX_RECENT_ITEMS: usize = 50;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum LayoutMode {
    #[default]
    List,
    Details,
    Grid,
    Columns,
    Gallery,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum SortField {
    #[default]
    Name,
    Type,
    Size,
    Modified,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct FolderPreferences {
    pub layout: LayoutMode,
    pub sort: SortField,
    pub descending: bool,
    pub grouped: bool,
    pub extensions: bool,
    pub size_column: bool,
    pub date_column: bool,
    pub large_icons: bool,
}

impl Default for FolderPreferences {
    fn default() -> Self {
        Self {
            layout: LayoutMode::List,
            sort: SortField::Name,
            descending: false,
            grouped: false,
            extensions: true,
            size_column: true,
            date_column: true,
            large_icons: false,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RecentItem {
    pub path: PathBuf,
    pub is_dir: bool,
    pub visited_at: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct RecentHistory {
    items: Vec<RecentItem>,
}

impl Document for RecentHistory {
    const FILE_NAME: &'static str = "recent.json";
    const DESCRIPTION: &'static str = "Recent items";
    const VERSION: u32 = 1;
    const MAX_BYTES: u64 = 1024 * 1024;
}

impl RecentHistory {
    pub fn load(config_dir: &Path) -> io::Result<Self> {
        store::read_document::<Self>(config_dir).map(Self::normalized)
    }

    pub fn save(&self, config_dir: &Path) -> io::Result<()> {
        store::save_document(config_dir, self)
    }

    /// Applies the limits to a loaded file, which may have been edited by hand:
    /// no empty paths, no repeats (the newest entry wins), at most
    /// `MAX_RECENT_ITEMS` entries.
    pub fn normalized(mut self) -> Self {
        let mut seen = std::collections::HashSet::new();
        self.items
            .retain(|item| !item.path.as_os_str().is_empty() && seen.insert(item.path.clone()));
        self.items.truncate(MAX_RECENT_ITEMS);
        self
    }

    pub fn record(&mut self, path: PathBuf, is_dir: bool) {
        // A path that is not valid UTF-8 cannot be written to the JSON file,
        // and one such entry would make the whole file unsavable.
        if path.as_os_str().is_empty() || path.to_str().is_none() {
            return;
        }
        self.items.retain(|item| item.path != path);
        let visited_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        self.items.insert(
            0,
            RecentItem {
                path,
                is_dir,
                visited_at,
            },
        );
        self.items.truncate(MAX_RECENT_ITEMS);
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    pub fn items(&self) -> &[RecentItem] {
        &self.items
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum StartupBehavior {
    #[default]
    RestoreSession,
    HomeFolder,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum ToolbarItem {
    Sidebar,
    NewFolder,
    NewFile,
    BulkRename,
    SplitPane,
    QuickLook,
    Preview,
    Properties,
    Archive,
    FolderSize,
    Transfers,
    CommandPalette,
    Settings,
}

impl ToolbarItem {
    pub const ALL: &'static [Self] = &[
        Self::Sidebar,
        Self::NewFolder,
        Self::NewFile,
        Self::BulkRename,
        Self::SplitPane,
        Self::QuickLook,
        Self::Preview,
        Self::Properties,
        Self::Archive,
        Self::FolderSize,
        Self::Transfers,
        Self::CommandPalette,
        Self::Settings,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Sidebar => "Sidebar",
            Self::NewFolder => "New folder",
            Self::NewFile => "New file",
            Self::BulkRename => "Bulk rename",
            Self::SplitPane => "Split pane",
            Self::QuickLook => "Quick Look",
            Self::Preview => "Preview",
            Self::Properties => "Properties",
            Self::Archive => "Compress / Extract",
            Self::FolderSize => "Folder sizes",
            Self::Transfers => "Transfers",
            Self::CommandPalette => "Command palette",
            Self::Settings => "Settings",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShortcutConflict {
    pub shortcut: String,
    pub actions: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub default_layout: LayoutMode,
    pub default_sort: SortField,
    pub default_descending: bool,
    pub confirm_trash: bool,
    /// Ignored: permanent deletion always asks for confirmation. The field is
    /// still read and written so files from earlier versions keep loading;
    /// [`Settings::normalized`] resets it to `true`.
    pub confirm_permanent_delete: bool,
    pub startup_behavior: StartupBehavior,
    pub compact_mode: bool,
    pub max_concurrent_transfers: usize,
    pub toolbar_items: Vec<ToolbarItem>,
    pub shortcuts: BTreeMap<String, String>,
    pub search: SearchSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_layout: LayoutMode::List,
            default_sort: SortField::Name,
            default_descending: false,
            confirm_trash: true,
            confirm_permanent_delete: true,
            startup_behavior: StartupBehavior::RestoreSession,
            compact_mode: false,
            max_concurrent_transfers: 2,
            toolbar_items: ToolbarItem::ALL.to_vec(),
            shortcuts: default_shortcuts(),
            search: SearchSettings::default(),
        }
    }
}

pub fn default_shortcuts() -> BTreeMap<String, String> {
    let mac = cfg!(target_os = "macos");
    let entries = [
        (
            "new_folder",
            if mac { "cmd-shift-n" } else { "ctrl-shift-n" },
        ),
        ("new_file", if mac { "cmd-alt-n" } else { "ctrl-alt-n" }),
        ("rename", "f2"),
        (
            "bulk_rename",
            if mac { "cmd-shift-r" } else { "ctrl-shift-r" },
        ),
        ("quick_look", "space"),
        ("toggle_preview", if mac { "cmd-alt-p" } else { "alt-p" }),
        ("split_pane", if mac { "cmd-\\" } else { "ctrl-\\" }),
        ("command_palette", if mac { "cmd-k" } else { "ctrl-k" }),
        ("settings", if mac { "cmd-," } else { "ctrl-," }),
        ("properties", if mac { "cmd-i" } else { "alt-enter" }),
        ("list_view", if mac { "cmd-1" } else { "ctrl-1" }),
        ("details_view", if mac { "cmd-2" } else { "ctrl-2" }),
        ("grid_view", if mac { "cmd-3" } else { "ctrl-3" }),
        ("column_view", if mac { "cmd-4" } else { "ctrl-4" }),
        ("gallery_view", if mac { "cmd-5" } else { "ctrl-5" }),
    ];
    entries
        .into_iter()
        .map(|(action, key)| (action.to_owned(), key.to_owned()))
        .collect()
}

impl Document for Settings {
    const FILE_NAME: &'static str = "settings.json";
    const DESCRIPTION: &'static str = "Settings";
    const VERSION: u32 = 1;
    const MAX_BYTES: u64 = 1024 * 1024;
}

impl Settings {
    pub fn load(config_dir: &Path) -> io::Result<Self> {
        store::read_document::<Self>(config_dir).map(Self::normalized)
    }

    pub fn save(&self, config_dir: &Path) -> io::Result<()> {
        store::save_document(config_dir, self)
    }

    /// Brings loaded values back into their valid ranges and fills in
    /// anything a hand-edited or older file left out.
    pub fn normalized(mut self) -> Self {
        self.max_concurrent_transfers = self.max_concurrent_transfers.clamp(1, 8);
        self.confirm_permanent_delete = true;
        self.search = self.search.normalized();
        if self.toolbar_items.is_empty() {
            self.toolbar_items = ToolbarItem::ALL.to_vec();
        }
        for (action, key) in default_shortcuts() {
            self.shortcuts.entry(action).or_insert(key);
        }
        self
    }

    pub fn default_folder_preferences(&self) -> FolderPreferences {
        FolderPreferences {
            layout: self.default_layout,
            sort: self.default_sort,
            descending: self.default_descending,
            ..Default::default()
        }
    }

    /// Detect any normalized shortcut bound to more than one action.
    pub fn shortcut_conflicts(&self) -> Vec<ShortcutConflict> {
        let mut by_key: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (action, key) in &self.shortcuts {
            let normalized = key.trim().to_ascii_lowercase();
            if normalized.is_empty() {
                continue;
            }
            by_key.entry(normalized).or_default().push(action.clone());
        }
        by_key
            .into_iter()
            .filter(|(_, actions)| actions.len() > 1)
            .map(|(shortcut, actions)| ShortcutConflict { shortcut, actions })
            .collect()
    }

    pub fn toggle_toolbar_item(&mut self, item: ToolbarItem) {
        if let Some(pos) = self
            .toolbar_items
            .iter()
            .position(|&existing| existing == item)
        {
            if self.toolbar_items.len() > 1 {
                self.toolbar_items.remove(pos);
            }
        } else {
            self.toolbar_items.push(item);
        }
    }

    pub fn move_toolbar_item(&mut self, item: ToolbarItem, delta: isize) {
        let Some(pos) = self
            .toolbar_items
            .iter()
            .position(|&existing| existing == item)
        else {
            return;
        };
        let target =
            (pos as isize + delta).clamp(0, self.toolbar_items.len() as isize - 1) as usize;
        if target != pos {
            self.toolbar_items.remove(pos);
            self.toolbar_items.insert(target, item);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn session_detects_unclean_shutdown_and_restores_panes() {
        let dir = tempdir().unwrap();
        let initial = SessionState::load(dir.path()).unwrap();
        assert!(!initial.crashed_previously());

        let state = SessionState {
            clean_shutdown: false,
            windows: vec![WindowSession {
                active_tab: 0,
                tabs: vec![TabSession {
                    primary: PaneSession::single(PathBuf::from("/tmp/a")),
                    secondary: Some(PaneSession::single(PathBuf::from("/tmp/b"))),
                    active_pane: 1,
                }],
            }],
        };
        state.save(dir.path()).unwrap();

        let reloaded = SessionState::load(dir.path()).unwrap();
        assert!(reloaded.crashed_previously());
        assert_eq!(reloaded.windows[0].tabs[0].active_pane, 1);
    }

    #[test]
    fn settings_detects_shortcut_conflicts_and_persists_toolbar() {
        let dir = tempdir().unwrap();
        let mut settings = Settings::default();
        assert!(settings.shortcut_conflicts().is_empty());

        settings
            .shortcuts
            .insert("rename".into(), settings.shortcuts["quick_look"].clone());
        let conflicts = settings.shortcut_conflicts();
        assert_eq!(conflicts.len(), 1);
        assert!(conflicts[0].actions.contains(&"rename".to_string()));
        assert!(conflicts[0].actions.contains(&"quick_look".to_string()));

        settings.toggle_toolbar_item(ToolbarItem::FolderSize);
        assert!(!settings.toolbar_items.contains(&ToolbarItem::FolderSize));
        settings.save(dir.path()).unwrap();

        let loaded = Settings::load(dir.path()).unwrap();
        assert!(!loaded.toolbar_items.contains(&ToolbarItem::FolderSize));
    }

    #[test]
    fn recent_history_deduplicates_and_clears() {
        let dir = tempdir().unwrap();
        let mut recent = RecentHistory::default();
        recent.record(PathBuf::from("/a"), true);
        recent.record(PathBuf::from("/b"), false);
        recent.record(PathBuf::from("/a"), true);
        assert_eq!(recent.items().len(), 2);
        assert_eq!(recent.items()[0].path, PathBuf::from("/a"));
        recent.save(dir.path()).unwrap();

        let mut loaded = RecentHistory::load(dir.path()).unwrap();
        assert_eq!(loaded.items().len(), 2);
        loaded.clear();
        loaded.save(dir.path()).unwrap();
        assert!(RecentHistory::load(dir.path()).unwrap().items().is_empty());
    }

    #[test]
    fn folder_preferences_round_trip() {
        let dir = tempdir().unwrap();
        let mut store = FolderPreferencesStore::default();
        let prefs = FolderPreferences {
            layout: LayoutMode::Gallery,
            sort: SortField::Modified,
            descending: true,
            ..Default::default()
        };
        store.set(Path::new("/work/photos"), prefs);
        store.save(dir.path()).unwrap();

        let loaded = FolderPreferencesStore::load(dir.path()).unwrap();
        assert_eq!(loaded.get(Path::new("/work/photos")), Some(prefs));
    }

    #[test]
    fn settings_ignore_the_old_permanent_delete_opt_out() {
        let dir = tempdir().unwrap();
        std::fs::write(
            dir.path().join("settings.json"),
            br#"{"confirm_permanent_delete":false,"confirm_trash":false,"max_concurrent_transfers":99}"#,
        )
        .unwrap();

        let loaded = Settings::load(dir.path()).unwrap();
        assert!(
            loaded.confirm_permanent_delete,
            "permanent deletion always asks"
        );
        assert!(!loaded.confirm_trash, "other fields are kept");
        assert_eq!(loaded.max_concurrent_transfers, 8);
        assert_eq!(loaded.toolbar_items, ToolbarItem::ALL);
    }

    #[test]
    fn settings_files_gain_a_version_and_old_files_load() {
        let dir = tempdir().unwrap();
        Settings::default().save(dir.path()).unwrap();
        let text = std::fs::read_to_string(dir.path().join("settings.json")).unwrap();
        assert!(text.contains("\"version\": 1"));

        // Files from before versions existed have no `version` field.
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value.as_object_mut().unwrap().remove("version");
        std::fs::write(dir.path().join("settings.json"), value.to_string()).unwrap();
        assert_eq!(Settings::load(dir.path()).unwrap(), Settings::default());
    }

    #[test]
    fn every_document_protects_a_newer_or_damaged_file() {
        fn check<T: Document>() {
            let dir = tempdir().unwrap();
            let path = dir.path().join(T::FILE_NAME);

            std::fs::write(&path, br#"{"version":99}"#).unwrap();
            let newer = store::load_document::<T>(dir.path());
            assert!(
                !newer.writable && newer.notice.is_some(),
                "{}",
                T::FILE_NAME
            );
            assert_eq!(std::fs::read(&path).unwrap(), br#"{"version":99}"#);

            std::fs::write(&path, b"{ nope").unwrap();
            let damaged = store::load_document::<T>(dir.path());
            assert!(
                damaged.writable && damaged.notice.is_some(),
                "{}",
                T::FILE_NAME
            );
            assert!(!path.exists(), "the damaged file was moved aside");

            // Headers this program never writes: a version that is not a
            // whole number, and a list where an object belongs (serde would
            // read a list into a struct position by position).
            for header in [
                &br#"{"version":"2"}"#[..],
                br#"{"version":-1}"#,
                br#"{"version":1.5}"#,
                br#"{"version":1.0}"#,
                br#"{"version":null}"#,
                br#"{"version":[1]}"#,
                b"[]",
                b"[1]",
                b"null",
                b"7",
            ] {
                let name = format!("{} with {}", T::FILE_NAME, String::from_utf8_lossy(header));
                std::fs::write(&path, header).unwrap();
                let loaded = store::load_document::<T>(dir.path());
                assert!(loaded.writable && loaded.notice.is_some(), "{name}");
                assert!(!path.exists(), "{name} was moved aside");
            }
        }
        check::<Settings>();
        check::<FolderPreferencesStore>();
        check::<RecentHistory>();
        check::<SessionState>();
        check::<crate::journal::Journal>();
        check::<crate::search::SavedSearches>();
        check::<crate::network::Connections>();
    }

    #[test]
    fn recent_history_limits_are_applied_to_loaded_files() {
        let dir = tempdir().unwrap();
        let items: Vec<_> = (0..80)
            .map(|index| {
                serde_json::json!({"path": format!("/f{}", index % 70), "is_dir": true, "visited_at": index})
            })
            .chain([serde_json::json!({"path": "", "is_dir": true, "visited_at": 0})])
            .collect();
        std::fs::write(
            dir.path().join("recent.json"),
            serde_json::json!({"items": items}).to_string(),
        )
        .unwrap();

        let loaded = RecentHistory::load(dir.path()).unwrap();
        assert_eq!(loaded.items().len(), MAX_RECENT_ITEMS);
        assert!(
            loaded
                .items()
                .iter()
                .all(|item| !item.path.as_os_str().is_empty())
        );
        let mut paths: Vec<_> = loaded.items().iter().map(|item| &item.path).collect();
        paths.dedup();
        assert_eq!(paths.len(), MAX_RECENT_ITEMS);
    }

    #[test]
    fn recording_more_than_the_limit_forgets_the_oldest_items() {
        let mut recent = RecentHistory::default();
        for index in 0..MAX_RECENT_ITEMS + 10 {
            recent.record(PathBuf::from(format!("/f{index}")), true);
        }
        assert_eq!(recent.items().len(), MAX_RECENT_ITEMS);
        assert_eq!(recent.items()[0].path, PathBuf::from("/f59"));
    }
}
