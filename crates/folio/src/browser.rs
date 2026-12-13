#[cfg(test)]
mod tests;
mod view;

use std::{
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use folio_core::{Directory, EntryKind, History, Scan};
use gpui_kit::{
    component::{
        Theme,
        input::{InputEvent, InputState},
    },
    *,
};

pub(crate) use view::bind_keys;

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
    home: PathBuf,
    history: History,
    address: Entity<InputState>,
    filter: Entity<InputState>,
    show_hidden: bool,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    directory: Arc<Directory>,
    rows: Vec<usize>,
    cursor: Option<usize>,
    error: Option<String>,
    scan: Option<Job>,
    filtering: Option<Job>,
    _subscriptions: Vec<Subscription>,
}

impl Browser {
    pub(crate) fn new(
        home: PathBuf,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("Folder path"));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Filter this folder"));
        let subscriptions = vec![
            cx.observe_window_appearance(window, |_, window, cx| {
                Theme::sync_system_appearance(Some(window), cx);
            }),
            cx.subscribe_in(
                &address,
                window,
                |this, input, event: &InputEvent, window, cx| {
                    if let InputEvent::PressEnter { .. } = event {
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
            home,
            history: History::new(path),
            address,
            filter,
            show_hidden: false,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::default(),
            directory: Arc::default(),
            rows: Vec::new(),
            cursor: None,
            error: None,
            scan: None,
            filtering: None,
            _subscriptions: subscriptions,
        };
        browser.load(window, cx);
        browser
    }

    fn visit(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.history.visit(path);
        self.load(window, cx);
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

        let path = self.history.path().to_owned();
        let title = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy();
        window.set_window_title(&format!("{title} — Folio"));
        self.address.update(cx, |input, cx| {
            input.set_value(path.display().to_string(), window, cx)
        });
        self.filter
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.focus.focus(window, cx);

        self.start_scan(path, cx);
        cx.notify();
    }

    fn start_scan(&mut self, path: PathBuf, cx: &mut Context<Self>) {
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
        let cancelled = Arc::new(AtomicBool::new(false));
        let flag = cancelled.clone();
        let work = cx.background_spawn(async move {
            let rows = directory.rows(&query, show_hidden, || flag.load(Ordering::Relaxed))?;
            let cursor = selected.and_then(|id| rows.iter().position(|&entry| entry == id));
            io::Result::Ok((rows, cursor))
        });
        let task = cx.spawn(async move |this, cx| {
            let Ok((rows, cursor)) = work.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                // A pointer or key event may have changed the selection while
                // the worker was matching names. Never select a different file.
                if this.selected_id() != selected {
                    this.filter_rows(cx);
                    return;
                }
                this.rows = rows;
                this.cursor = cursor;
                if let Some(position) = cursor {
                    this.scroll
                        .scroll_to_item(position, ScrollStrategy::Nearest);
                }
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
            self.cursor = Some(position);
            self.scroll
                .scroll_to_item(position, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.selected_id() else { return };
        let entry = self.directory.entry(id);
        let path = self.history.path().join(entry.name());
        match entry.kind() {
            EntryKind::Folder => self.visit(path, window, cx),
            EntryKind::File | EntryKind::Link => cx.open_with_system(&path),
            EntryKind::Other => {}
        }
    }
}
