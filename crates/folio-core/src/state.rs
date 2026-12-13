//! Persistent application state: session restore, crash detection, per-folder
//! view preferences, recent history, customizable toolbar, and keyboard
//! shortcuts with conflict detection.

use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

const MAX_RECENT_ITEMS: usize = 50;
const MAX_FOLDER_PREFS: usize = 512;

fn atomic_write_json<T: Serialize>(dir: &Path, filename: &str, value: &T) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let target = dir.join(filename);
    let temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(temp.as_file(), value)?;
    temp.as_file().sync_all()?;
    temp.persist(&target).map_err(|err| err.error)?;
    Ok(())
}

fn read_json_or_default<T: for<'de> Deserialize<'de> + Default>(
    dir: &Path,
    filename: &str,
) -> io::Result<T> {
    let target = dir.join(filename);
    match fs::read(&target) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid {filename}: {err}"),
            )
        }),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(err) => Err(err),
    }
}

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

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FolderPreferencesStore {
    entries: HashMap<String, FolderPreferences>,
}

impl FolderPreferencesStore {
    const FILE: &'static str = "folder_prefs.json";

    pub fn load(config_dir: &Path) -> io::Result<Self> {
        read_json_or_default(config_dir, Self::FILE)
    }

    pub fn save(&self, config_dir: &Path) -> io::Result<()> {
        atomic_write_json(config_dir, Self::FILE, self)
    }

    pub fn get(&self, path: &Path) -> Option<FolderPreferences> {
        self.entries
            .get(&path.to_string_lossy().into_owned())
            .copied()
    }

    pub fn set(&mut self, path: &Path, prefs: FolderPreferences) {
        let key = path.to_string_lossy().into_owned();
        if !self.entries.contains_key(&key)
            && self.entries.len() >= MAX_FOLDER_PREFS
            && let Some(first) = self.entries.keys().next().cloned()
        {
            self.entries.remove(&first);
        }
        self.entries.insert(key, prefs);
    }

    pub fn remove(&mut self, path: &Path) {
        self.entries.remove(&path.to_string_lossy().into_owned());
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

impl RecentHistory {
    const FILE: &'static str = "recent.json";

    pub fn load(config_dir: &Path) -> io::Result<Self> {
        read_json_or_default(config_dir, Self::FILE)
    }

    pub fn save(&self, config_dir: &Path) -> io::Result<()> {
        atomic_write_json(config_dir, Self::FILE, self)
    }

    pub fn record(&mut self, path: PathBuf, is_dir: bool) {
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

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PaneSession {
    pub history: Vec<PathBuf>,
    pub current: usize,
}

impl PaneSession {
    pub fn single(path: PathBuf) -> Self {
        Self {
            history: vec![path],
            current: 0,
        }
    }

    pub fn active_path(&self) -> Option<&Path> {
        self.history.get(self.current).map(PathBuf::as_path)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TabSession {
    pub primary: PaneSession,
    pub secondary: Option<PaneSession>,
    pub active_pane: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WindowSession {
    pub tabs: Vec<TabSession>,
    pub active_tab: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct SessionState {
    pub clean_shutdown: bool,
    pub windows: Vec<WindowSession>,
}

impl SessionState {
    const FILE: &'static str = "session.json";

    pub fn load(config_dir: &Path) -> io::Result<Self> {
        let path = config_dir.join(Self::FILE);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|err| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Invalid session file: {err}"),
                )
            }),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self {
                clean_shutdown: true,
                windows: Vec::new(),
            }),
            Err(err) => Err(err),
        }
    }

    pub fn save(&self, config_dir: &Path) -> io::Result<()> {
        atomic_write_json(config_dir, Self::FILE, self)
    }

    /// Returns true if a previous session exited uncleanly (crash or kill).
    pub fn crashed_previously(&self) -> bool {
        !self.clean_shutdown && !self.windows.is_empty()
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
pub struct Settings {
    pub default_layout: LayoutMode,
    pub default_sort: SortField,
    pub default_descending: bool,
    pub confirm_trash: bool,
    pub confirm_permanent_delete: bool,
    pub startup_behavior: StartupBehavior,
    pub compact_mode: bool,
    pub max_concurrent_transfers: usize,
    pub toolbar_items: Vec<ToolbarItem>,
    pub shortcuts: BTreeMap<String, String>,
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

impl Settings {
    const FILE: &'static str = "settings.json";

    pub fn load(config_dir: &Path) -> io::Result<Self> {
        let mut settings: Self = read_json_or_default(config_dir, Self::FILE)?;
        settings.max_concurrent_transfers = settings.max_concurrent_transfers.clamp(1, 8);
        if settings.toolbar_items.is_empty() {
            settings.toolbar_items = ToolbarItem::ALL.to_vec();
        }
        for (action, key) in default_shortcuts() {
            settings.shortcuts.entry(action).or_insert(key);
        }
        Ok(settings)
    }

    pub fn save(&self, config_dir: &Path) -> io::Result<()> {
        atomic_write_json(config_dir, Self::FILE, self)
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
}
