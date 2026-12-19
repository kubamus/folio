//! Application-wide persistent state shared across windows and tabs:
//! settings, per-folder view preferences, recent history, transfer queue,
//! operation journal, and crash/session recovery.
//!
//! Storage rules:
//! - Files live in one folder (see [`AppState::state_folder_from_environment`]).
//!   Each is a small versioned JSON document replaced atomically.
//! - The UI thread never touches the disk. It hands a copy of each changed
//!   document to one background writer task (see [`writer`]) that serializes
//!   and writes it. Frequent changes are debounced first.
//! - A file that cannot be understood is never silently replaced: damaged
//!   files are set aside, newer-version and unreadable files stay untouched
//!   and are not saved over for the rest of the session. The user is told
//!   about each through the notices shown in the windows.
//! - Two Folio processes do not coordinate: whichever writes last wins for
//!   each whole file.

#[cfg(test)]
mod tests;
mod writer;

use std::{
    collections::{HashMap, HashSet},
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use async_channel::{Receiver, Sender};
use folio_core::{
    journal::{Journal, JournalBatch},
    network::Connections,
    queue::TransferQueue,
    search::SavedSearches,
    state::{
        FolderPreferences, FolderPreferencesStore, RecentHistory, SessionState, Settings,
        WindowSession,
    },
    store::{self, Document},
};
use gpui_kit::*;

use writer::{EncodeDocument, WriteRequest, WriterMessage};

/// How long a failed save waits before trying again.
const RETRY_DELAY: Duration = Duration::from_secs(10);

/// One document in the settings folder.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum StateFile {
    Settings,
    FolderPreferences,
    Recent,
    Session,
    Journal,
    SavedSearches,
    Connections,
}

impl StateFile {
    pub(crate) fn file_name(self) -> &'static str {
        match self {
            Self::Settings => Settings::FILE_NAME,
            Self::FolderPreferences => FolderPreferencesStore::FILE_NAME,
            Self::Recent => RecentHistory::FILE_NAME,
            Self::Session => SessionState::FILE_NAME,
            Self::Journal => Journal::FILE_NAME,
            Self::SavedSearches => SavedSearches::FILE_NAME,
            Self::Connections => Connections::FILE_NAME,
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Settings => Settings::DESCRIPTION,
            Self::FolderPreferences => FolderPreferencesStore::DESCRIPTION,
            Self::Recent => RecentHistory::DESCRIPTION,
            Self::Session => SessionState::DESCRIPTION,
            Self::Journal => Journal::DESCRIPTION,
            Self::SavedSearches => SavedSearches::DESCRIPTION,
            Self::Connections => Connections::DESCRIPTION,
        }
    }

    /// Changes are saved this long after the first one of a burst (navigating
    /// quickly, resizing), so a burst produces a single write and a steady
    /// stream of changes still reaches the disk. Settings and the
    /// journal are rare, deliberate changes and are written right away.
    fn debounce(self) -> Duration {
        match self {
            Self::Settings | Self::Journal | Self::SavedSearches | Self::Connections => {
                Duration::ZERO
            }
            Self::FolderPreferences | Self::Recent => Duration::from_millis(500),
            Self::Session => Duration::from_millis(1000),
        }
    }
}

/// Everything read from disk at startup, before any window opens.
pub(crate) struct LoadedState {
    folder: Option<PathBuf>,
    settings: Settings,
    folder_prefs: FolderPreferencesStore,
    recent: RecentHistory,
    journal: Journal,
    session: SessionState,
    saved_searches: SavedSearches,
    connections: Connections,
    /// Files this process must not write: newer or unreadable on disk.
    read_only_files: HashSet<StateFile>,
    notices: Vec<String>,
}

impl LoadedState {
    /// Defaults with nothing saved or loaded.
    pub(crate) fn in_memory() -> Self {
        Self {
            folder: None,
            settings: Settings::default().normalized(),
            folder_prefs: FolderPreferencesStore::default(),
            recent: RecentHistory::default(),
            journal: Journal::default(),
            session: SessionState::default(),
            saved_searches: SavedSearches::default(),
            connections: Connections::default(),
            read_only_files: HashSet::new(),
            notices: Vec::new(),
        }
    }

    /// Reads every state file. Blocks on disk I/O: call it from a background
    /// task. Problems become notices and defaults, never errors.
    pub(crate) fn read(folder: Option<PathBuf>) -> Self {
        let Some(folder) = folder else {
            return Self::in_memory();
        };
        store::remove_stale_temp_files(&folder);
        let mut loaded = Self::in_memory();
        loaded.settings = loaded
            .take(
                StateFile::Settings,
                store::load_document::<Settings>(&folder),
            )
            .normalized();
        loaded.folder_prefs =
            loaded.take(StateFile::FolderPreferences, store::load_document(&folder));
        loaded.recent = loaded
            .take(
                StateFile::Recent,
                store::load_document::<RecentHistory>(&folder),
            )
            .normalized();
        loaded.journal = loaded.take(StateFile::Journal, store::load_document(&folder));
        loaded.session = loaded
            .take(
                StateFile::Session,
                store::load_document::<SessionState>(&folder),
            )
            .sanitized();
        loaded.saved_searches = loaded
            .take(
                StateFile::SavedSearches,
                store::load_document::<SavedSearches>(&folder),
            )
            .normalized();
        loaded.connections = loaded
            .take(
                StateFile::Connections,
                store::load_document::<Connections>(&folder),
            )
            .normalized();
        loaded.folder = Some(folder);
        loaded
    }

    fn take<T>(&mut self, file: StateFile, loaded: store::Loaded<T>) -> T {
        if !loaded.writable {
            self.read_only_files.insert(file);
        }
        self.notices.extend(loaded.notice);
        loaded.value
    }

    pub(crate) fn settings(&self) -> &Settings {
        &self.settings
    }

    pub(crate) fn session(&self) -> &SessionState {
        &self.session
    }
}

/// The state folder for an optional `FOLIO_CONFIG_DIR` value (an empty value
/// counts as unset) and the platform configuration directory.
fn state_folder(
    override_folder: Option<std::ffi::OsString>,
    platform_folder: Option<PathBuf>,
) -> Option<PathBuf> {
    override_folder
        .filter(|folder| !folder.is_empty())
        .map(PathBuf::from)
        .or_else(|| platform_folder.map(|folder| folder.join("Folio")))
}

/// What [`AppState::prepare_write`] decided about saving a file now.
enum WritePlan {
    /// Nothing to do: the state is kept in memory only, or the file on disk
    /// must not be replaced.
    Skip,
    Send {
        writer: Sender<WriterMessage>,
        request: WriteRequest,
        acknowledgement: Receiver<Result<(), String>>,
    },
}

pub(crate) struct AppState {
    folder: Option<PathBuf>,
    pub settings: Settings,
    pub folder_prefs: FolderPreferencesStore,
    pub recent: RecentHistory,
    pub journal: Journal,
    pub saved_searches: SavedSearches,
    pub connections: Connections,
    pub transfers: Arc<TransferQueue>,
    pub crashed_previously: bool,
    pub interrupted_batches: Vec<JournalBatch>,
    /// Messages for the user about problems with the state files. Shown in
    /// every window until dismissed.
    pub notices: Vec<String>,
    /// Files this process must not write: newer or unreadable on disk.
    read_only_files: HashSet<StateFile>,
    /// Changed since they were last handed to the writer.
    unsaved: HashSet<StateFile>,
    /// Files whose last write failed. Keeps one notice per outage.
    failing: HashSet<StateFile>,
    save_timers: HashMap<StateFile, Task<()>>,
    writer: Option<Sender<WriterMessage>>,
    _writer_task: Option<Task<()>>,
    /// Live state of every open window, in the order they were opened.
    windows: Vec<(WindowId, WindowSession)>,
    /// `false` while the app runs; `true` once it is shutting down in order.
    clean_shutdown: bool,
    /// False while a previous session is still being reopened, so a window
    /// that is not back yet cannot overwrite its saved tabs.
    session_saving: bool,
    _quit_subscription: Option<Subscription>,
}

impl Global for AppState {}

impl AppState {
    /// The folder where this process keeps its state, or `None` to keep
    /// everything in memory (used by the native benchmark so it never touches
    /// a real profile). `FOLIO_CONFIG_DIR` replaces the platform default, so
    /// tests and measurements can run against a private folder.
    pub(crate) fn state_folder_from_environment() -> Option<PathBuf> {
        let override_folder = env::var_os("FOLIO_CONFIG_DIR");
        #[cfg(feature = "native-benchmark")]
        if override_folder
            .as_ref()
            .is_none_or(|value| value.is_empty())
            && env::var_os("FOLIO_DESKTOP_BENCH_ENTRIES").is_some()
        {
            return None;
        }
        state_folder(override_folder, dirs::config_dir())
    }

    /// Installs the state read at startup as the application's shared state.
    pub(crate) fn install(loaded: LoadedState, cx: &mut App) {
        let (writer, writer_task) = match &loaded.folder {
            Some(folder) => {
                let (sender, requests) = async_channel::unbounded();
                let task = cx.background_spawn(writer::run(folder.clone(), requests));
                (Some(sender), Some(task))
            }
            None => (None, None),
        };
        // Covers quitting without closing the last window first (the
        // operating system ending the session). The observer gets a fraction
        // of a second and windows are already gone when it runs, so
        // everything needed is kept in memory.
        let quit_subscription = writer
            .is_some()
            .then(|| cx.on_app_quit(Self::flush_for_quit));
        let crashed_previously = loaded.session.crashed_previously();
        let interrupted_batches = loaded
            .journal
            .interrupted_batches()
            .into_iter()
            .cloned()
            .collect();
        let transfers = Arc::new(TransferQueue::new(loaded.settings.max_concurrent_transfers));
        cx.set_global(Self {
            folder: loaded.folder,
            settings: loaded.settings,
            folder_prefs: loaded.folder_prefs,
            recent: loaded.recent,
            journal: loaded.journal,
            saved_searches: loaded.saved_searches,
            connections: loaded.connections,
            transfers,
            crashed_previously,
            interrupted_batches,
            notices: loaded.notices,
            read_only_files: loaded.read_only_files,
            unsaved: HashSet::new(),
            failing: HashSet::new(),
            save_timers: HashMap::new(),
            writer,
            _writer_task: writer_task,
            windows: Vec::new(),
            clean_shutdown: false,
            session_saving: false,
            _quit_subscription: quit_subscription,
        });
    }

    /// Installs in-memory state when nothing else was, as in tests, so they
    /// never read or write a real settings folder.
    pub(crate) fn ensure(cx: &mut App) {
        if cx.try_global::<Self>().is_none() {
            Self::install(LoadedState::in_memory(), cx);
        }
    }

    pub(crate) fn get(cx: &App) -> Option<&Self> {
        cx.try_global::<Self>()
    }

    pub(crate) fn update<R>(cx: &mut App, f: impl FnOnce(&mut Self) -> R) -> Option<R> {
        cx.has_global::<Self>().then(|| f(cx.global_mut::<Self>()))
    }

    /// The folder holding the state files and pins, if saving is on.
    pub(crate) fn folder(cx: &App) -> Option<PathBuf> {
        Self::get(cx).and_then(|state| state.folder.clone())
    }

    // Notices

    /// Shows a message in every open window.
    pub(crate) fn report_problem(message: String, cx: &mut App) {
        if Self::update(cx, |state| state.notices.push(message)).is_some() {
            cx.refresh_windows();
        }
    }

    pub(crate) fn dismiss_notices(cx: &mut App) {
        if Self::update(cx, |state| state.notices.clear()).is_some() {
            cx.refresh_windows();
        }
    }

    // Settings

    pub(crate) fn save_settings(cx: &mut App) {
        if let Some(state) = cx.try_global::<Self>() {
            state
                .transfers
                .set_max_concurrent(state.settings.max_concurrent_transfers);
        }
        Self::mark_changed(StateFile::Settings, cx);
    }

    // Recent items

    pub(crate) fn record_recent(path: PathBuf, is_dir: bool, cx: &mut App) {
        if Self::update(cx, |state| state.recent.record(path, is_dir)).is_some() {
            Self::mark_changed(StateFile::Recent, cx);
        }
    }

    /// Clears the history and writes the empty file right away.
    pub(crate) fn clear_recent(cx: &mut App) {
        if Self::update(cx, |state| state.recent.clear()).is_some() {
            Self::save_now(StateFile::Recent, cx).detach();
        }
    }

    // Per-folder preferences

    /// The preferences to show for `path`, counting as a use of the folder.
    pub(crate) fn folder_preferences_for(path: &Path, cx: &mut App) -> FolderPreferences {
        Self::update(cx, |state| {
            state
                .folder_prefs
                .get_and_touch(path)
                .unwrap_or_else(|| state.settings.default_folder_preferences())
        })
        .unwrap_or_default()
    }

    pub(crate) fn save_folder_preferences(path: &Path, prefs: FolderPreferences, cx: &mut App) {
        if Self::update(cx, |state| state.folder_prefs.set(path, prefs)).is_some() {
            Self::mark_changed(StateFile::FolderPreferences, cx);
        }
    }

    // Saved searches and connections

    pub(crate) fn save_searches(cx: &mut App) {
        Self::mark_changed(StateFile::SavedSearches, cx);
    }

    pub(crate) fn save_connections(cx: &mut App) {
        Self::mark_changed(StateFile::Connections, cx);
    }

    // Journal

    pub(crate) fn dismiss_recovery(cx: &mut App) {
        let changed = Self::update(cx, |state| {
            state.crashed_previously = false;
            state.interrupted_batches.clear();
            state.journal.dismiss_interrupted();
        });
        if changed.is_some() {
            Self::save_now(StateFile::Journal, cx).detach();
        }
    }

    // Session

    /// Replaces the live state of a window. Called whenever its tabs, panes or
    /// their locations change.
    pub(crate) fn set_window_session(window_id: WindowId, session: WindowSession, cx: &mut App) {
        let changed = Self::update(cx, |state| {
            match state.windows.iter_mut().find(|(id, _)| *id == window_id) {
                Some((_, existing)) if *existing == session => return false,
                Some((_, existing)) => *existing = session,
                None => state.windows.push((window_id, session)),
            }
            state.clean_shutdown = false;
            true
        });
        if changed == Some(true) {
            Self::mark_session_changed(cx);
        }
    }

    /// A window closed. While other windows remain, only they are saved. The
    /// last window keeps its state so that quitting by closing it still
    /// restores it next time, instead of saving an empty session.
    pub(crate) fn window_closed(window_id: WindowId, other_windows_remain: bool, cx: &mut App) {
        if !other_windows_remain {
            return;
        }
        let removed = Self::update(cx, |state| {
            let before = state.windows.len();
            state.windows.retain(|(id, _)| *id != window_id);
            // Other windows remain, so the app is still running.
            state.clean_shutdown = false;
            state.windows.len() != before
        });
        if removed == Some(true) {
            Self::mark_session_changed(cx);
        }
    }

    /// Call once every window of a restored session is open. Until then no
    /// session is saved, so the first window to open cannot overwrite the
    /// tabs of windows that are not back yet.
    pub(crate) fn resume_session_saving(cx: &mut App) {
        let has_windows = Self::update(cx, |state| {
            state.session_saving = true;
            !state.windows.is_empty()
        });
        // The previous run said it ended cleanly. Say it is running again.
        if has_windows == Some(true) {
            Self::update(cx, |state| state.clean_shutdown = false);
            Self::mark_session_changed(cx);
        }
    }

    fn mark_session_changed(cx: &mut App) {
        if Self::get(cx).is_some_and(|state| state.session_saving) {
            Self::mark_changed(StateFile::Session, cx);
        }
    }

    /// The windows open right now, in the order they were opened.
    fn live_session(&self) -> SessionState {
        SessionState {
            clean_shutdown: self.clean_shutdown,
            windows: self
                .windows
                .iter()
                .map(|(_, window)| window.clone())
                .collect(),
        }
    }

    // Writing

    fn is_read_only(&self, file: StateFile) -> bool {
        self.folder.is_none() || self.read_only_files.contains(&file)
    }

    /// Notes that `file` changed and schedules its save after its debounce.
    fn mark_changed(file: StateFile, cx: &mut App) {
        let delay = Self::update(cx, |state| {
            if state.is_read_only(file) {
                return None;
            }
            state.unsaved.insert(file);
            Some(file.debounce())
        })
        .flatten();
        match delay {
            Some(delay) if delay.is_zero() => Self::save_now(file, cx).detach(),
            // The first change of a burst starts the timer. Later changes
            // are picked up when it fires, so a steady stream still saves.
            Some(delay) => Self::save_after(file, delay, false, cx),
            None => {}
        }
    }

    /// Schedules a save. `replace` restarts a timer that is already running.
    fn save_after(file: StateFile, delay: Duration, replace: bool, cx: &mut App) {
        let already_scheduled =
            Self::get(cx).is_some_and(|state| state.save_timers.contains_key(&file));
        if already_scheduled && !replace {
            return;
        }
        let timer = cx.spawn(async move |cx| {
            cx.background_executor().timer(delay).await;
            cx.update(|cx| Self::save_now(file, cx).detach());
        });
        Self::update(cx, |state| state.save_timers.insert(file, timer));
    }

    /// Hands the file to the writer without waiting for the debounce. The
    /// returned task finishes when the write was acknowledged.
    fn save_now(file: StateFile, cx: &mut App) -> Task<()> {
        let Some(acknowledgement) = Self::send_write(file, cx) else {
            return Task::ready(());
        };
        cx.spawn(async move |cx| {
            let outcome = acknowledgement
                .recv()
                .await
                .unwrap_or_else(|_| Err("Saving has stopped.".into()));
            cx.update(|cx| match outcome {
                Ok(()) => {
                    Self::update(cx, |state| state.failing.remove(&file));
                }
                Err(message) => Self::save_failed(file, message, cx),
            });
        })
    }

    /// Queues the file's current content with the writer. `None` when the
    /// file is not saved at all (in memory, or protected). If the writer is
    /// gone the request is dropped, which closes the returned channel and
    /// reads as "saving has stopped" to whoever waits on it.
    fn send_write(file: StateFile, cx: &mut App) -> Option<Receiver<Result<(), String>>> {
        let WritePlan::Send {
            writer,
            request,
            acknowledgement,
        } = Self::update(cx, |state| state.prepare_write(file))?
        else {
            return None;
        };
        let _ = writer.try_send(WriterMessage::Write(request));
        Some(acknowledgement)
    }

    /// Asks the writer to answer once every request queued before now is
    /// done, including the one it is working on.
    fn send_barrier(cx: &App) -> Option<Receiver<()>> {
        let writer = Self::get(cx)?.writer.clone()?;
        let (reply, caught_up) = async_channel::bounded(1);
        writer.try_send(WriterMessage::Barrier(reply)).ok()?;
        Some(caught_up)
    }

    fn prepare_write(&mut self, file: StateFile) -> WritePlan {
        // This save supersedes any timer waiting to make it.
        self.save_timers.remove(&file);
        if self.is_read_only(file) {
            return WritePlan::Skip;
        }
        let Some(writer) = self.writer.clone() else {
            return WritePlan::Skip;
        };
        // A clear or dismissal always writes, even if nothing else changed.
        self.unsaved.remove(&file);
        let (reply, acknowledgement) = async_channel::bounded(1);
        WritePlan::Send {
            writer,
            request: WriteRequest {
                file,
                encode: self.snapshot(file),
                reply,
            },
            acknowledgement,
        }
    }

    /// A copy of the file's current content that the writer serializes on its
    /// own thread. Copying is much cheaper than serializing, and keeps the
    /// UI thread free of JSON work.
    fn snapshot(&self, file: StateFile) -> EncodeDocument {
        match file {
            StateFile::Settings => {
                let settings = self.settings.clone();
                Box::new(move || store::encode_document(&settings))
            }
            StateFile::FolderPreferences => {
                let folder_prefs = self.folder_prefs.clone();
                Box::new(move || store::encode_document(&folder_prefs))
            }
            StateFile::Recent => {
                let recent = self.recent.clone();
                Box::new(move || store::encode_document(&recent))
            }
            StateFile::Journal => {
                let journal = self.journal.clone();
                Box::new(move || store::encode_document(&journal))
            }
            StateFile::SavedSearches => {
                let saved = self.saved_searches.clone();
                Box::new(move || store::encode_document(&saved))
            }
            StateFile::Connections => {
                let connections = self.connections.clone();
                Box::new(move || store::encode_document(&connections))
            }
            // Applies the size limits, so a huge session is trimmed instead
            // of being saved as a file that cannot be loaded again.
            StateFile::Session => {
                let session = self.live_session();
                Box::new(move || session.encode_within_limit())
            }
        }
    }

    /// Keeps the change pending and tries again later, telling the user once
    /// per outage.
    fn save_failed(file: StateFile, message: String, cx: &mut App) {
        let first_failure = Self::update(cx, |state| {
            state.unsaved.insert(file);
            state.failing.insert(file)
        });
        if first_failure == Some(true) {
            Self::report_problem(
                format!(
                    "Couldn’t save {}. Folio will keep trying. {message}",
                    file.description().to_lowercase()
                ),
                cx,
            );
        }
        Self::save_after(file, RETRY_DELAY, true, cx);
    }

    /// Marks the session as ended in order and writes everything. Called when
    /// the last window closes and when the user quits.
    pub(crate) fn prepare_to_quit(cx: &mut App) -> Task<()> {
        Self::mark_session_ended(cx);
        Self::flush(cx)
    }

    /// The quit observer. GPUI blocks the main thread while it polls this
    /// future, so the future must make progress without the main thread:
    /// everything that needs the [`App`] happens here, before it returns, and
    /// the future only waits on the writer's replies.
    fn flush_for_quit(cx: &mut App) -> impl Future<Output = ()> + Send + use<> {
        Self::mark_session_ended(cx);
        let pending: Vec<_> = Self::get(cx)
            .map(|state| state.unsaved.iter().copied().collect())
            .unwrap_or_default();
        let acknowledgements: Vec<_> = pending
            .into_iter()
            .filter_map(|file| Self::send_write(file, cx))
            .collect();
        let writer_caught_up = Self::send_barrier(cx);
        async move {
            // Nobody is left to tell about a failure at this point.
            for acknowledgement in acknowledgements {
                let _ = acknowledgement.recv().await;
            }
            if let Some(caught_up) = writer_caught_up {
                let _ = caught_up.recv().await;
            }
        }
    }

    /// The app keeps running after [`AppState::prepare_to_quit`]: the saved
    /// session says it is running again.
    pub(crate) fn cancel_quit(cx: &mut App) {
        let was_marked = Self::update(cx, |state| {
            std::mem::replace(&mut state.clean_shutdown, false)
        });
        if was_marked == Some(true) {
            Self::mark_session_changed(cx);
        }
    }

    /// Marks the session as ended in order, unless that was already done and
    /// written (closing the last window does it before the quit observer
    /// runs, so quitting does not write the session a second time).
    fn mark_session_ended(cx: &mut App) {
        Self::update(cx, |state| {
            let has_session = state.session_saving && !state.windows.is_empty();
            if has_session && !state.clean_shutdown {
                state.clean_shutdown = true;
                if !state.is_read_only(StateFile::Session) {
                    state.unsaved.insert(StateFile::Session);
                }
            }
        });
    }

    /// Writes everything that has not been saved, ignoring the debounce, and
    /// finishes when the writer has written it *and* every write that was
    /// already on its way.
    pub(crate) fn flush(cx: &mut App) -> Task<()> {
        let pending: Vec<_> = Self::get(cx)
            .map(|state| state.unsaved.iter().copied().collect())
            .unwrap_or_default();
        let writes: Vec<_> = pending
            .into_iter()
            .map(|file| Self::save_now(file, cx))
            .collect();
        // Writes sent earlier but not yet acknowledged (a clear, a debounced
        // save that just fired, the one the writer is busy with) are no
        // longer in `unsaved`. The writer answers this marker only after
        // everything queued before it.
        let writer_caught_up = Self::send_barrier(cx);
        cx.spawn(async move |_| {
            for write in writes {
                write.await;
            }
            if let Some(caught_up) = writer_caught_up {
                let _ = caught_up.recv().await;
            }
        })
    }
}
