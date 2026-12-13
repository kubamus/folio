//! Application-wide persistent state shared across windows and tabs:
//! settings, per-folder view preferences, recent history, transfer queue,
//! operation journal, and crash/session recovery.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use folio_core::{
    journal::{Journal, JournalBatch},
    queue::TransferQueue,
    state::{
        FolderPreferences, FolderPreferencesStore, RecentHistory, SessionState, Settings,
        WindowSession,
    },
};
use gpui_kit::*;

pub(crate) struct AppState {
    pub config_dir: PathBuf,
    pub settings: Settings,
    pub folder_prefs: FolderPreferencesStore,
    pub recent: RecentHistory,
    pub journal: Journal,
    pub transfers: Arc<TransferQueue>,
    pub restored_session: Option<SessionState>,
    pub crashed_previously: bool,
    pub interrupted_batches: Vec<JournalBatch>,
}

impl Global for AppState {}

impl AppState {
    pub fn default_config_dir() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("Folio")
    }

    pub fn load_from(config_dir: PathBuf) -> Self {
        let settings = Settings::load(&config_dir).unwrap_or_default();
        let folder_prefs = FolderPreferencesStore::load(&config_dir).unwrap_or_default();
        let recent = RecentHistory::load(&config_dir).unwrap_or_default();
        let journal = Journal::load(&config_dir).unwrap_or_default();
        let session = SessionState::load(&config_dir).ok();
        let crashed_previously = session
            .as_ref()
            .is_some_and(SessionState::crashed_previously);
        let interrupted_batches = journal.interrupted_batches().into_iter().cloned().collect();
        let transfers = Arc::new(TransferQueue::new(settings.max_concurrent_transfers));
        Self {
            config_dir,
            settings,
            folder_prefs,
            recent,
            journal,
            transfers,
            restored_session: session,
            crashed_previously,
            interrupted_batches,
        }
    }

    pub fn init(cx: &mut App, state: Self) {
        cx.set_global(state);
    }

    pub fn ensure(cx: &mut App) {
        if cx.try_global::<Self>().is_none() {
            let dir = std::env::temp_dir().join(format!("folio-test-{}", std::process::id()));
            cx.set_global(Self::load_from(dir));
        }
    }

    pub fn get(cx: &App) -> Option<&Self> {
        cx.try_global::<Self>()
    }

    pub fn update<R>(cx: &mut App, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
        cx.has_global::<Self>().then(|| f(cx.global_mut::<Self>()))
    }

    pub fn save_settings(cx: &mut App) {
        if let Some(state) = cx.try_global::<Self>() {
            let dir = state.config_dir.clone();
            let settings = state.settings.clone();
            state
                .transfers
                .set_max_concurrent(settings.max_concurrent_transfers);
            cx.background_spawn(async move {
                let _ = settings.save(&dir);
            })
            .detach();
        }
    }

    pub fn record_recent(path: PathBuf, is_dir: bool, cx: &mut App) {
        if let Some((dir, recent)) = Self::update(cx, |state| {
            state.recent.record(path, is_dir);
            (state.config_dir.clone(), state.recent.clone())
        }) {
            cx.background_spawn(async move {
                let _ = recent.save(&dir);
            })
            .detach();
        }
    }

    pub fn clear_recent(cx: &mut App) {
        if let Some((dir, recent)) = Self::update(cx, |state| {
            state.recent.clear();
            (state.config_dir.clone(), state.recent.clone())
        }) {
            cx.background_spawn(async move {
                let _ = recent.save(&dir);
            })
            .detach();
        }
    }

    pub fn folder_preferences_for(path: &Path, cx: &App) -> FolderPreferences {
        if let Some(state) = cx.try_global::<Self>() {
            state
                .folder_prefs
                .get(path)
                .unwrap_or_else(|| state.settings.default_folder_preferences())
        } else {
            FolderPreferences::default()
        }
    }

    pub fn save_folder_preferences(path: &Path, prefs: FolderPreferences, cx: &mut App) {
        if let Some((dir, store)) = Self::update(cx, |state| {
            state.folder_prefs.set(path, prefs);
            (state.config_dir.clone(), state.folder_prefs.clone())
        }) {
            cx.background_spawn(async move {
                let _ = store.save(&dir);
            })
            .detach();
        }
    }

    pub fn save_session(windows: Vec<WindowSession>, clean_shutdown: bool, cx: &mut App) {
        if let Some(state) = cx.try_global::<Self>() {
            let dir = state.config_dir.clone();
            let session = SessionState {
                clean_shutdown,
                windows,
            };
            cx.background_spawn(async move {
                let _ = session.save(&dir);
            })
            .detach();
        }
    }

    pub fn dismiss_recovery(cx: &mut App) {
        if let Some((dir, journal)) = Self::update(cx, |state| {
            state.crashed_previously = false;
            state.interrupted_batches.clear();
            state.journal.dismiss_interrupted();
            (state.config_dir.clone(), state.journal.clone())
        }) {
            cx.background_spawn(async move {
                let _ = journal.save(&dir);
            })
            .detach();
        }
    }
}
