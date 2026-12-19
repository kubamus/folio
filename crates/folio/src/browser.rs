mod cloud;
mod commands;
mod controls;
mod finder;
mod folder_contents;
mod locations;
mod media;
mod native;
mod network;
mod pane_fit;
mod phase2;
#[cfg(feature = "native-benchmark")]
pub(crate) mod probe;
mod projection;
mod search;
mod selection;
mod syntax;
#[cfg(test)]
mod tests;
mod view;
mod watch;

use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use crate::app_state::AppState;
use folio_core::{
    Directory, EntryKind, History, Scan,
    state::{FolderPreferences, PaneSession},
};
use gpui_kit::{
    component::input::{InputEvent, InputState},
    *,
};

pub(crate) use controls::set_menus;
pub(crate) use view::bind_keys;
pub(crate) struct TabChanged;
impl EventEmitter<TabChanged> for Browser {}

// Dropping the foreground task prevents stale delivery. The flag also stops
// synchronous work already running on the background executor.
struct Job {
    _task: Task<()>,
    cancelled: Arc<AtomicBool>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

pub(crate) struct Browser {
    #[cfg(feature = "native-benchmark")]
    probe: Option<probe::Probe>,
    home: PathBuf,
    history: History,
    address: Entity<InputState>,
    filter: Entity<InputState>,
    show_hidden: bool,
    focus: FocusHandle,
    sidebar_start: FocusHandle,
    scroll: UniformListScrollHandle,
    /// The listing, which is drawn as a view of its own. Created on first render.
    contents: Option<Entity<folder_contents::FolderContents>>,
    directory: Arc<Directory>,
    rows: Arc<Vec<usize>>,
    cursor: Option<usize>,
    selection: selection::Selection,
    options: projection::ViewOptions,
    places: locations::Places,
    media: media::Media,
    finder: finder::FinderState,
    commands: commands::Commands,
    archive_view: Option<phase2::ArchiveView>,
    network: network::LocationHealth,
    network_task: Option<Task<()>>,
    downloads: Option<cloud::DownloadJob>,
    search_inputs: search::SettingsInputs,
    search: Option<search::SearchPanel>,
    folder_sizes: HashMap<PathBuf, String>,
    phase2: phase2::Phase2State,
    recursive: bool,
    sidebar: bool,
    narrow_sidebar: bool,
    /// This pane's width after layout, `None` before the first one.
    pane_width: Option<Pixels>,
    /// What the command bar and the navigation row show at the pane's width.
    toolbar_fit: pane_fit::ToolbarFit,
    header_fit: pane_fit::HeaderFit,
    address_open: bool,
    completion: Option<Task<()>>,
    suggestion: Option<PathBuf>,
    watch: Option<Task<()>>,
    filter_error: Option<String>,
    notice: Option<String>,
    columns: usize,
    generation: u64,
    reselect: Option<std::ffi::OsString>,
    /// A tab restored from a saved session starts unverified: its folder is
    /// checked, and only then loaded, the first time the tab is shown.
    location_unverified: bool,
    location_check: Option<Task<()>>,
    error: Option<String>,
    scan: Option<Job>,
    filtering: Option<Job>,
    _subscriptions: Vec<Subscription>,
}

impl Browser {
    pub(crate) fn reveal(&mut self, name: std::ffi::OsString) {
        self.reselect = Some(name);
    }
    pub(crate) fn path(&self) -> &Path {
        self.history.path()
    }
    pub(crate) fn pane_session(&self) -> PaneSession {
        PaneSession::capture(self.history.paths(), self.history.current_index())
    }
    pub(crate) fn is_busy(&self) -> bool {
        self.commands.busy()
    }
    pub(crate) fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.location_unverified {
            self.verify_restored_location(true, window, cx);
        } else if self.watch.is_none() {
            self.watch = Some(self.watch_folder(self.path().to_owned(), cx));
            self.load_places(cx);
            if !self.is_busy() && self.commands.editing.is_none() && !self.commands.is_confirming()
            {
                self.refresh(cx);
            }
        }
        self.focus.focus(window, cx);
        self.set_window_title_to_current_folder(window);
        cx.notify();
    }

    /// Shows `message` in this pane's notice bar until it is dismissed.
    pub(crate) fn show_notice(&mut self, message: &str, cx: &mut Context<Self>) {
        self.notice = Some(message.to_owned());
        cx.notify();
    }

    pub(crate) fn deactivate(&mut self) {
        self.watch = None;
        // A restored tab that was hidden again before its check finished is
        // checked again the next time it is shown.
        self.location_check = None;
        if !self.is_busy() {
            self.scan = None;
            self.filtering = None;
        }
    }

    /// A tab from a saved session. It does no file system work until it is
    /// first shown: checking the location, scanning, watching and the sidebar
    /// places are deferred to [`Browser::activate`] (or
    /// [`Browser::load_if_restored`] for a pane that is visible but not
    /// focused), so a session with many tabs opens quickly.
    pub(crate) fn from_session(
        home: PathBuf,
        session: PaneSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let history = History::from_parts(session.history, session.current)
            .unwrap_or_else(|| History::new(home.clone()));
        let mut browser = Self::without_listing(home, history, window, cx);
        browser.location_unverified = true;
        browser
    }

    /// A new tab showing `path`. Starts scanning immediately.
    pub(crate) fn new(
        home: PathBuf,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut browser = Self::without_listing(home, History::new(path), window, cx);
        browser.load(window, cx);
        browser.load_places(cx);
        browser
    }

    /// Everything except the first scan. Starts from the default view;
    /// [`Browser::load`] applies the folder's own view.
    fn without_listing(
        home: PathBuf,
        history: History,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        AppState::ensure(cx);
        Self::probe_native_actions(cx);
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("Folder path"));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter folder"));
        let (search_inputs, search_subscriptions) = search::SettingsInputs::new(window, cx);
        let (finder, finder_subscription) = finder::FinderState::new(window, cx);
        let mut subscriptions = vec![
            cx.on_release(|this, cx| {
                this.media.release(cx);
                let directory = std::mem::take(&mut this.directory);
                let rows = std::mem::take(&mut this.rows);
                cx.background_spawn(async move { drop((directory, rows)) })
                    .detach();
            }),
            cx.observe_window_appearance(window, |_, window, cx| {
                if crate::appearance(cx) == crate::Appearance::System {
                    crate::apply_appearance(crate::Appearance::System, Some(window), cx);
                }
            }),
            cx.subscribe_in(
                &address,
                window,
                |this, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.autocomplete(cx);
                    } else if let InputEvent::PressEnter { .. } = event {
                        let value = input.read(cx).value();
                        if !value.is_empty() {
                            let path = match value.as_ref() {
                                "." => this.history.path().to_owned(),
                                ".." => this
                                    .history
                                    .path()
                                    .parent()
                                    .unwrap_or(this.history.path())
                                    .to_owned(),
                                value => this.history.path().join(value),
                            };
                            this.visit(path, window, cx);
                        }
                    }
                },
            ),
            cx.subscribe_in(
                &filter,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.filter_rows(cx),
                    InputEvent::PressEnter { .. } => this.focus.focus(window, cx),
                    _ => {}
                },
            ),
        ];
        subscriptions.extend(search_subscriptions);
        subscriptions.push(finder_subscription);
        Self {
            #[cfg(feature = "native-benchmark")]
            probe: probe::Probe::from_environment(),
            home,
            history,
            address,
            filter,
            show_hidden: false,
            focus: cx.focus_handle().tab_stop(true),
            sidebar_start: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::default(),
            contents: None,
            directory: Arc::default(),
            rows: Arc::default(),
            cursor: None,
            selection: Default::default(),
            options: FolderPreferences::default().into(),
            places: Default::default(),
            media: Default::default(),
            finder,
            commands: Default::default(),
            archive_view: None,
            network: Default::default(),
            network_task: None,
            downloads: None,
            search_inputs,
            search: None,
            folder_sizes: phase2::folder_size_cache(),
            phase2: Default::default(),
            recursive: false,
            sidebar: true,
            narrow_sidebar: false,
            pane_width: None,
            toolbar_fit: Default::default(),
            header_fit: Default::default(),
            address_open: false,
            completion: None,
            suggestion: None,
            watch: None,
            filter_error: None,
            notice: None,
            columns: 1,
            generation: 0,
            reselect: None,
            location_unverified: false,
            location_check: None,
            error: None,
            scan: None,
            filtering: None,
            _subscriptions: subscriptions,
        }
    }

    /// Loads a restored pane that is on screen without being the active one.
    /// Does nothing for a pane that is already showing a folder. It neither
    /// takes focus nor changes the window title.
    pub(crate) fn load_if_restored(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.location_unverified {
            self.verify_restored_location(false, window, cx);
        }
    }

    /// First display of a restored tab: find the nearest folder that still
    /// exists (on a background thread, since an offline share can stall),
    /// then load it. A vanished folder is replaced in the history entry
    /// itself so Back and Forward keep the rest of the saved trail.
    ///
    /// Focus is decided by [`Browser::activate`], before this check finishes,
    /// and is never claimed here: the user may have moved on to another pane
    /// or the address field in the meantime. `is_active_pane` only allows the
    /// window title to follow the folder that ends up shown.
    fn verify_restored_location(
        &mut self,
        is_active_pane: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.location_check.is_some() {
            return;
        }
        let saved_path = self.path().to_owned();
        let saved_position = self.history.current_index();
        let home = self.home.clone();
        let nearest = {
            let saved_path = saved_path.clone();
            cx.background_spawn(async move { nearest_existing_folder(&saved_path, &home) })
        };
        self.location_check = Some(cx.spawn_in(window, async move |this, cx| {
            let folder = nearest.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Navigating cancels this check by dropping the task, but the
                // answer is also compared with what was asked, so a late
                // result can never replace somewhere the user went on purpose.
                if this.history.current_index() != saved_position || this.path() != saved_path {
                    return;
                }
                let moved = folder != saved_path;
                if moved {
                    this.history.replace_current(folder);
                }
                this.show_location(false, window, cx);
                if is_active_pane && this.focus.contains_focused(window, cx) {
                    this.set_window_title_to_current_folder(window);
                }
                if moved {
                    this.notice = Some(format!(
                        "“{}” is no longer available. Showing the closest folder.",
                        saved_path.display()
                    ));
                }
            });
        }));
    }

    fn visit(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.history.visit(path);
        self.load(window, cx);
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_location(true, window, cx);
    }

    /// Shows the folder at the current history position. `claim_focus` is
    /// false when the folder appears on its own, without the user asking for
    /// it (a restored pane finishing its check): focus stays where it is, and
    /// an address edit in progress keeps its text and stays open.
    fn show_location(&mut self, claim_focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let keep_address_edit = !claim_focus && self.address_open;
        // Showing any folder answers the question a pending check of a
        // restored location was asking, and makes its answer obsolete. A tab
        // restored without its sidebar places gets them now.
        self.location_check = None;
        // Likewise for a pending question about whether a folder is a package.
        self.finder.cancel_folder_activation();
        if std::mem::take(&mut self.location_unverified) {
            self.load_places(cx);
        }
        self.commands.dismiss_editor();
        self.archive_view = None;
        self.notice = None;
        self.recursive = false;
        self.completion = None;
        self.suggestion = None;
        self.reselect = None;
        let path = self.history.path().to_owned();
        self.options = AppState::folder_preferences_for(&path, cx).into();
        AppState::record_recent(path.clone(), true, cx);
        self.filter
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.reload(cx);
        if self.options.layout == projection::Layout::Columns {
            self.refresh_column_view(cx);
        }
        if keep_address_edit {
            // The typed text is relative to the folder now shown.
            self.autocomplete(cx);
        } else {
            self.address_open = false;
            self.address.update(cx, |input, cx| {
                input.set_value(path.display().to_string(), window, cx)
            });
        }
        if claim_focus {
            self.set_window_title_to_current_folder(window);
            self.focus.focus(window, cx);
        }
        self.watch = Some(self.watch_folder(path, cx));
        cx.emit(TabChanged);
    }

    fn set_window_title_to_current_folder(&self, window: &mut Window) {
        let path = self.history.path();
        let title = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        window.set_window_title(&format!("{title} — Folio"));
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.reselect = self
            .selected_id()
            .map(|id| self.directory.entry(id).name().to_owned());
        self.reload(cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        self.media.reset(cx);
        self.selection = Default::default();
        self.filter_error = None;
        self.scan = None;
        self.filtering = None;
        self.error = None;
        self.cursor = None;
        self.scroll = UniformListScrollHandle::default();
        if !self.directory.is_empty() {
            let directory = std::mem::take(&mut self.directory);
            let rows = std::mem::take(&mut self.rows);
            // Releasing a large directory can free a million names.
            cx.background_spawn(async move { drop((directory, rows)) })
                .detach();
        } else {
            self.directory = Arc::default();
        }

        self.start_scan(self.history.path().to_owned(), cx);
        self.watch_scan_for_slowness(cx);
        cx.notify();
    }

    fn start_scan(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let recursive = self.recursive;
        let hidden = self.show_hidden;
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let task = cx.spawn(async move |this, cx| {
            let mut reader = None;
            let path = Arc::new(path);
            loop {
                // Only one batch is in flight. Yield to the foreground between
                // batches so navigation never waits for a complete listing.
                let flag = flag.clone();
                let path = path.clone();
                let batch = cx
                    .background_spawn(async move {
                        if flag.load(Ordering::Relaxed) {
                            return Err(io::ErrorKind::Interrupted.into());
                        }
                        let mut scan = match reader {
                            None if recursive => Scan::recursive(&path, hidden)?,
                            None => Scan::open(&path)?,
                            Some(reader) => reader,
                        };
                        let directory = scan.advance(|| flag.load(Ordering::Relaxed))?;
                        let next = (!directory.is_complete()).then_some(scan);
                        io::Result::Ok((Arc::new(directory), next))
                    })
                    .await;
                match batch {
                    Ok((directory, next)) => {
                        let finished = next.is_none();
                        if this
                            .update(cx, |this, cx| {
                                this.directory = directory;
                                if finished {
                                    this.scan_succeeded();
                                }
                                this.filter_rows(cx);
                            })
                            .is_err()
                        {
                            return;
                        }
                        if finished {
                            return;
                        }
                        reader = next;
                    }
                    Err(error) => {
                        let _ = this.update(cx, |this, cx| {
                            this.scan_failed(&error, cx);
                            cx.notify();
                        });
                        return;
                    }
                }
            }
        });
        self.scan = Some(Job {
            _task: task,
            cancelled,
        });
    }

    fn filter_rows(&mut self, cx: &mut Context<Self>) {
        self.filtering = None;
        let directory = self.directory.clone();
        let query = self.filter.read(cx).value();
        let show_hidden = self.show_hidden;
        let selected = self.selected_id();
        let multi = (self.selection.count() > 1).then(|| self.selected_files());
        let restore = self.reselect.clone();
        let root = self.history.path().to_owned();
        let options = self.options;
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let work = cx.background_spawn(async move {
            let rows =
                projection::project(&directory, &root, &query, show_hidden, options, || {
                    flag.load(Ordering::Relaxed)
                })?;
            let cursor = if let Some(name) = restore {
                rows.iter()
                    .position(|&id| directory.entry(id).name() == name)
            } else {
                selected.and_then(|id| rows.iter().position(|&entry| entry == id))
            };
            let positions = multi.map(|selection| selection.positions_in(&rows));
            io::Result::Ok((rows, cursor, positions))
        });
        let task = cx.spawn(async move |this, cx| {
            let (rows, cursor, positions) = match work.await {
                Ok(result) => result,
                Err(error) => {
                    let _ = this.update(cx, |this, cx| {
                        this.filter_error = Some(error.to_string());
                        this.rows = Arc::default();
                        this.cursor = None;
                        this.selection = Default::default();
                        cx.notify();
                    });
                    return;
                }
            };
            let _ = this.update(cx, |this, cx| {
                // A pointer or key event may have changed the selection while
                // the worker was matching names. Never select a different file.
                if this.selected_id() != selected {
                    this.filter_rows(cx);
                    return;
                }
                this.filter_error = None;
                if cursor.is_some() || this.directory.is_complete() {
                    this.reselect = None;
                }
                this.rows = Arc::new(rows);
                this.cursor = cursor;
                if let Some(position) = cursor {
                    this.scroll
                        .scroll_to_item(position / this.columns, ScrollStrategy::Nearest);
                }
                if let Some(positions) = positions {
                    this.selection.restore(positions, cursor);
                } else {
                    this.selection.reconcile(cursor);
                }
                this.update_preview(cx);
                cx.notify();
            });
        });
        self.filtering = Some(Job {
            _task: task,
            cancelled,
        });
    }

    fn selected_id(&self) -> Option<usize> {
        self.cursor.map(|position| self.rows[position])
    }

    fn select(&mut self, position: usize, cx: &mut Context<Self>) {
        if let Some(last) = self.rows.len().checked_sub(1) {
            let position = position.min(last);
            self.select_with(position, false, false, cx);
        }
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.finder.cancel_folder_activation();
        if let Some(archive) = &self.archive_view {
            if let Some(pos) = self.cursor
                && let Some(entry) = archive.visible.get(pos).cloned()
                && entry.is_dir
            {
                self.enter_archive_prefix(entry.full_path, cx);
            }
            return;
        }
        let Some(id) = self.selected_id() else { return };
        let entry = self.directory.entry(id);
        let path = self.history.path().join(entry.name());
        match entry.kind() {
            EntryKind::Folder => self.open_folder(path, window, cx),
            EntryKind::File if folio_core::archive::is_supported_archive(&path) => {
                self.open_archive(path, None, cx);
            }
            EntryKind::File | EntryKind::Link => {
                AppState::record_recent(path.clone(), false, cx);
                cx.open_with_system(&path);
            }
            EntryKind::Other => {}
        }
    }
}

/// The closest folder at or above `path` that exists and can be listed, or
/// `fallback` when none can. A folder that exists but is not readable is no
/// use as a place to show, so the search continues with its parent. Blocks on
/// file system calls, so run it on a background thread.
fn nearest_existing_folder(path: &Path, fallback: &Path) -> PathBuf {
    path.ancestors()
        .find(|ancestor| ancestor.is_dir() && std::fs::read_dir(ancestor).is_ok())
        .map_or_else(|| fallback.to_owned(), Path::to_owned)
}
