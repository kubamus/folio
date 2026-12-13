mod commands;
mod controls;
mod locations;
mod media;
mod phase2;
#[cfg(feature = "native-benchmark")]
pub(crate) mod probe;
mod projection;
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
use folio_core::{Directory, EntryKind, History, Scan, state::PaneSession};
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
    scroll: UniformListScrollHandle,
    directory: Arc<Directory>,
    rows: Arc<Vec<usize>>,
    cursor: Option<usize>,
    selection: selection::Selection,
    options: projection::ViewOptions,
    places: locations::Places,
    media: media::Media,
    commands: commands::Commands,
    archive_view: Option<phase2::ArchiveView>,
    folder_sizes: HashMap<PathBuf, String>,
    phase2: phase2::Phase2State,
    recursive: bool,
    sidebar: bool,
    address_open: bool,
    completion: Option<Task<()>>,
    suggestion: Option<PathBuf>,
    watch: Option<Task<()>>,
    filter_error: Option<String>,
    notice: Option<String>,
    columns: usize,
    generation: u64,
    reselect: Option<std::ffi::OsString>,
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
        PaneSession {
            history: self.history.paths().to_vec(),
            current: self.history.current_index(),
        }
    }
    pub(crate) fn is_busy(&self) -> bool {
        self.commands.busy()
    }
    pub(crate) fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.watch.is_none() {
            self.watch = Some(self.watch_folder(self.path().to_owned(), cx));
            self.load_places(cx);
            if !self.is_busy() && self.commands.editing.is_none() && !self.commands.is_confirming()
            {
                self.refresh(cx);
            }
        }
        self.focus.focus(window, cx);
        window.set_window_title(&format!("{} — Folio", self.history.path().display()));
        cx.notify();
    }

    pub(crate) fn deactivate(&mut self) {
        self.watch = None;
        if !self.is_busy() {
            self.scan = None;
            self.filtering = None;
        }
    }

    pub(crate) fn from_session(
        home: PathBuf,
        session: PaneSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial = session
            .active_path()
            .map(Path::to_owned)
            .unwrap_or_else(|| home.clone());
        let mut browser = Self::new(home, initial, window, cx);
        if let Some(restored) = History::from_parts(session.history, session.current) {
            browser.history = restored;
            browser.load(window, cx);
        }
        browser
    }

    pub(crate) fn new(
        home: PathBuf,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        AppState::ensure(cx);
        let initial_options = AppState::folder_preferences_for(&path, cx).into();
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("Folder path"));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter this folder"));
        let subscriptions = vec![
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
        let mut browser = Self {
            #[cfg(feature = "native-benchmark")]
            probe: probe::Probe::from_environment(),
            home,
            history: History::new(path),
            address,
            filter,
            show_hidden: false,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::default(),
            directory: Arc::default(),
            rows: Arc::default(),
            cursor: None,
            selection: Default::default(),
            options: initial_options,
            places: Default::default(),
            media: Default::default(),
            commands: Default::default(),
            archive_view: None,
            folder_sizes: phase2::folder_size_cache(),
            phase2: Default::default(),
            recursive: false,
            sidebar: true,
            address_open: false,
            completion: None,
            suggestion: None,
            watch: None,
            filter_error: None,
            notice: None,
            columns: 1,
            generation: 0,
            reselect: None,
            error: None,
            scan: None,
            filtering: None,
            _subscriptions: subscriptions,
        };
        browser.load(window, cx);
        browser.load_places(cx);
        browser.load_open_with_apps(cx);
        browser
    }

    fn visit(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.history.visit(path);
        self.load(window, cx);
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commands.dismiss_editor();
        self.archive_view = None;
        self.notice = None;
        self.address_open = false;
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
        let title = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        window.set_window_title(&format!("{title} — Folio"));
        self.address.update(cx, |input, cx| {
            input.set_value(path.display().to_string(), window, cx)
        });
        self.focus.focus(window, cx);
        self.watch = Some(self.watch_folder(path, cx));
        cx.emit(TabChanged);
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
                        if this
                            .update(cx, |this, cx| {
                                this.directory = directory;
                                this.filter_rows(cx);
                            })
                            .is_err()
                        {
                            return;
                        }
                        if next.is_none() {
                            return;
                        }
                        reader = next;
                    }
                    Err(error) => {
                        let _ = this.update(cx, |this, cx| {
                            this.error = Some(format!("Couldn’t read this folder. {error}"));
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
            EntryKind::Folder => self.visit(path, window, cx),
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
