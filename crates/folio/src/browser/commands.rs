use std::{
    io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use super::{Browser, TabChanged, projection::bytes, selection::SelectedFiles};
use async_channel::Sender;
use folio_core::operations::{self, Conflict, Operation, Progress, Removal, Undo};
use gpui_kit::{
    component::{
        ActiveTheme, Disableable, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    *,
};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum EditKind {
    File,
    Folder,
    Rename,
}

pub(super) struct Editor {
    pub kind: EditKind,
    pub input: Entity<InputState>,
    original: PathBuf,
    _subscription: Subscription,
}

struct Deletion {
    items: Option<Vec<Removal>>,
    _preparation: Task<()>,
    permanent: bool,
    label: String,
    /// False when the user turned the trash prompt off. The deletion is
    /// still prepared and guarded, but no confirmation bar flashes up.
    prompt_visible: bool,
}

struct Collision {
    path: PathBuf,
    remaining: bool,
    reply: Sender<(Conflict, bool)>,
}

struct Transfer {
    progress: Arc<Progress>,
    completed: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
    _task: Task<()>,
    _timer: Task<()>,
}

#[derive(Default)]
pub(super) struct Commands {
    pub editing: Option<Editor>,
    deletion: Option<Deletion>,
    collision: Option<Collision>,
    transfer: Option<Transfer>,
    undo: Vec<Vec<Undo>>,
    redo: Vec<Vec<Undo>>,
}

impl Commands {
    pub(super) fn dismiss_editor(&mut self) {
        self.editing = None;
        self.deletion = None;
    }
    pub fn busy(&self) -> bool {
        self.transfer.is_some()
    }
    pub fn is_confirming(&self) -> bool {
        self.deletion.is_some() || self.collision.is_some()
    }
    pub fn has_undo(&self) -> bool {
        !self.undo.is_empty()
    }
    pub fn has_redo(&self) -> bool {
        !self.redo.is_empty()
    }
    pub fn restore_available(&self) -> bool {
        self.undo
            .last()
            .is_some_and(|group| group.iter().all(Undo::is_restore))
    }
    pub fn record_undo_group(&mut self, group: Vec<Undo>) {
        self.redo.clear();
        self.undo.push(group);
        if self.undo.len() > 32 {
            self.undo.remove(0);
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Direction {
    Forward,
    Undo,
    Redo,
}

pub(super) enum Request {
    Single(Operation),
    Duplicate(SelectedFiles),
    Paste(PathBuf),
    Drop(Vec<PathBuf>, PathBuf, bool),
    Remove(Vec<Removal>),
    History(Vec<Undo>),
}

enum Work {
    Forward(Operation),
    Reverse(Undo),
}

impl Request {
    fn prepare(self) -> io::Result<Vec<Work>> {
        match self {
            Self::History(history) => Ok(history.into_iter().rev().map(Work::Reverse).collect()),
            Self::Single(op) => Ok(vec![Work::Forward(op)]),
            Self::Duplicate(selection) => Ok(selection
                .items()
                .map(|(from, _)| {
                    Work::Forward(Operation::Copy {
                        to: from.clone(),
                        from,
                    })
                })
                .collect()),
            Self::Remove(items) => Ok(items
                .into_iter()
                .map(|item| Work::Forward(Operation::RemoveConfirmed(item)))
                .collect()),
            Self::Paste(folder) => {
                let (paths, cut) = folio_platform::read_files()?;
                if paths.is_empty() {
                    return Err(io::Error::other("No files on the clipboard"));
                }
                Self::Drop(paths, folder, cut).prepare()
            }
            Self::Drop(paths, folder, cut) => paths
                .into_iter()
                .map(|from| {
                    let name = from
                        .file_name()
                        .ok_or_else(|| io::Error::other("Cannot transfer a drive root"))?;
                    let to = operations::child(&folder, name)?;
                    if cut && from == to {
                        return Err(io::Error::other("Already in this folder"));
                    }
                    Ok(Work::Forward(if cut {
                        Operation::Move { from, to }
                    } else {
                        Operation::Copy { from, to }
                    }))
                })
                .collect(),
        }
    }
}

#[derive(Default)]
struct Report {
    inverses: Vec<Undo>,
    pending: Vec<Undo>,
    completed: usize,
    skipped: usize,
    failures: Vec<String>,
    warning: Option<String>,
    last_path: Option<PathBuf>,
}

impl Report {
    fn summary(&self, cancelled: bool) -> String {
        let mut text = format!("{} completed · {} skipped", self.completed, self.skipped);
        if cancelled {
            text.push_str(" · Cancelled");
        }
        if let Some(message) = self.failures.first() {
            text.push_str(&format!(" · {} failed · {message}", self.failures.len()));
        }
        if let Some(message) = &self.warning {
            text.push_str(" · ");
            text.push_str(message);
        }
        text
    }
}

// One worker per active batch. It suspends at a conflict without holding an
// open destination file or blocking the foreground dispatcher.
async fn execute(
    request: Request,
    progress: Arc<Progress>,
    completed: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
    conflicts: Sender<Collision>,
) -> Report {
    let mut report = Report::default();
    let mut policy = if matches!(request, Request::Duplicate(_)) {
        Conflict::KeepBoth
    } else {
        Conflict::Ask
    };
    let jobs = match request.prepare() {
        Ok(jobs) => jobs,
        Err(error) => {
            report.failures.push(error.to_string());
            return report;
        }
    };
    total.store(jobs.len(), Ordering::Relaxed);
    for job in jobs {
        if progress.is_cancelled() {
            if let Work::Reverse(undo) = job {
                report.pending.push(undo);
            }
            continue;
        }
        let mut choice = policy;
        let result = loop {
            match &job {
                Work::Reverse(undo) => break undo.apply(&progress).map(Some),
                Work::Forward(op) => match op.run(choice, &progress) {
                    Err(error)
                        if error.kind() == io::ErrorKind::AlreadyExists
                            && choice == Conflict::Ask
                            && matches!(op, Operation::Copy { .. } | Operation::Move { .. }) =>
                    {
                        let (reply, answer) = async_channel::bounded(1);
                        let prompt = Collision {
                            path: op.destination(),
                            remaining: false,
                            reply,
                        };
                        if conflicts.send(prompt).await.is_err() {
                            progress.cancel();
                            break Ok(None);
                        }
                        let Ok((resolution, all)) = answer.recv().await else {
                            progress.cancel();
                            break Ok(None);
                        };
                        choice = resolution;
                        if all {
                            policy = resolution;
                        }
                    }
                    result => break result,
                },
            }
        };
        match result {
            Ok(Some(outcome)) => {
                report.completed += 1;
                report.last_path = Some(outcome.path().to_owned());
                if let Some(message) = outcome.warning() {
                    report.warning = Some(message.to_owned())
                }
                if let Some(undo) = outcome.into_undo() {
                    report.inverses.push(undo);
                }
            }
            Ok(None) => report.skipped += 1,
            Err(error) => {
                let path = match job {
                    Work::Forward(op) => op.source(),
                    Work::Reverse(undo) => {
                        let path = undo.path();
                        report.pending.push(undo);
                        path
                    }
                };
                // A hint is added when the cause is a sync provider or a server.
                report.failures.push(format!(
                    "{} — {}",
                    path.display(),
                    folio_core::explain::explain(&error)
                ));
            }
        }
        completed.fetch_add(1, Ordering::Relaxed);
    }
    report
}

impl Browser {
    pub(super) fn edit(&mut self, kind: EditKind, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() || self.commands.is_confirming() {
            return;
        }
        let mut original = self.path().to_owned();
        let mut value = String::new();
        if kind == EditKind::Rename {
            let Some(id) = self.selected_id() else { return };
            if self.selection.count() != 1 {
                return;
            }
            let entry = self.directory.entry(id);
            original.push(entry.name());
            value = entry.file_name().to_string_lossy().into_owned();
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(value)
                .placeholder("Name")
        });
        let subscription =
            cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit_name(window, cx);
                }
            });
        input.update(cx, |field, cx| {
            field.focus(window, cx);
            field.select_all(window, cx);
        });
        self.commands.editing = Some(Editor {
            kind,
            input,
            original,
            _subscription: subscription,
        });
        self.notice = None;
        cx.notify();
    }

    fn submit_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = &self.commands.editing else {
            return;
        };
        let parent = if editor.kind == EditKind::Rename {
            editor.original.parent().unwrap_or(&editor.original)
        } else {
            &editor.original
        };
        let path = match operations::child(
            parent,
            std::ffi::OsStr::new(editor.input.read(cx).value().as_ref()),
        ) {
            Ok(path) => path,
            Err(error) => {
                self.notice = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let operation = match editor.kind {
            EditKind::File => Operation::CreateFile(path),
            EditKind::Folder => Operation::CreateFolder(path),
            EditKind::Rename if editor.original == path => {
                self.cancel_command(window, cx);
                return;
            }
            EditKind::Rename => Operation::Move {
                from: editor.original.clone(),
                to: path,
            },
        };
        self.commands.editing = None;
        self.focus.focus(window, cx);
        self.run(Request::Single(operation), cx);
    }

    pub(super) fn copy_selection(&mut self, cut: bool, cx: &mut Context<Self>) {
        if self.selection.count() == 0 {
            return;
        }
        let files = self.selected_files();
        let work = cx.background_spawn(async move {
            let paths: Vec<_> = files.items().map(|(path, _)| path).collect();
            folio_platform::write_files(&paths, cut)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.notice = Some(match result {
                    Ok(()) if cut => "Cut · Paste to move the selection".into(),
                    Ok(()) => "Copied to clipboard".into(),
                    Err(error) => error.to_string(),
                });
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn confirm_delete(&mut self, permanent: bool, cx: &mut Context<Self>) {
        if self.is_busy() || self.commands.editing.is_some() || self.commands.is_confirming() {
            return;
        }
        let count = self.selection.count();
        if count == 0 {
            return;
        }
        let selection = self.selected_files();
        let label = if count == 1 {
            let Some((path, _)) = selection.items().next() else {
                return;
            };
            format!("“{}”", path.display())
        } else {
            format!("{count} items in “{}”", self.path().display())
        };
        // Only moving to the trash, which can be undone, may skip the prompt.
        // Permanent deletion always asks, whatever an old settings file says.
        let skip_confirm = !permanent
            && crate::app_state::AppState::get(cx).is_some_and(|s| !s.settings.confirm_trash);
        let prepare = cx.background_spawn(async move {
            selection
                .items()
                .map(|(path, _)| Removal::prepare(path, permanent))
                .collect::<io::Result<Vec<_>>>()
        });
        let task = cx.spawn(async move |this, cx| {
            let result = prepare.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(items) => {
                        if skip_confirm {
                            this.commands.deletion = None;
                            this.run(Request::Remove(items), cx);
                        } else if let Some(prompt) = &mut this.commands.deletion {
                            prompt.items = Some(items);
                        }
                    }
                    Err(error) => {
                        this.commands.deletion = None;
                        this.notice = Some(format!("Could not verify the selection. {error}"));
                    }
                }
                cx.notify();
            });
        });
        self.commands.deletion = Some(Deletion {
            items: None,
            _preparation: task,
            permanent,
            label,
            prompt_visible: !skip_confirm,
        });
        cx.notify();
    }

    pub(super) fn cancel_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commands.deletion = None;
        self.commands.editing = None;
        self.commands.collision = None;
        if let Some(transfer) = &self.commands.transfer {
            transfer.progress.cancel();
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn history_command(&mut self, redo: bool, cx: &mut Context<Self>) {
        if self.is_busy() || self.commands.is_confirming() {
            return;
        }
        let stack = if redo {
            &mut self.commands.redo
        } else {
            &mut self.commands.undo
        };
        if let Some(group) = stack.pop() {
            self.start(
                Request::History(group),
                if redo {
                    Direction::Redo
                } else {
                    Direction::Undo
                },
                cx,
            );
        }
    }

    pub(super) fn run(&mut self, request: Request, cx: &mut Context<Self>) {
        if !self.is_busy() && !self.commands.is_confirming() {
            self.start(request, Direction::Forward, cx);
        }
    }

    fn start(&mut self, request: Request, direction: Direction, cx: &mut Context<Self>) {
        let label = match &request {
            Request::Single(_) => "File operation",
            Request::Duplicate(_) => "Duplicate items",
            Request::Paste(_) => "Paste items",
            Request::Drop(_, _, true) => "Move items",
            Request::Drop(_, _, false) => "Copy items",
            Request::Remove(_) => "Delete items",
            Request::History(_) => {
                if direction == Direction::Undo {
                    "Undo operation"
                } else {
                    "Redo operation"
                }
            }
        };
        let queue_entry = crate::app_state::AppState::get(cx).map(|s| {
            let queue = s.transfers.clone();
            let (id, _, progress, completed, total) = queue.enqueue(label, 0);
            (queue, id, progress, completed, total)
        });
        let (queue_handle, queue_id, progress, completed, total) = match queue_entry {
            Some((q, id, p, c, t)) => (Some(q), id, p, c, t),
            None => (
                None,
                0,
                Arc::new(Progress::default()),
                Arc::new(AtomicUsize::new(0)),
                Arc::new(AtomicUsize::new(0)),
            ),
        };
        let (sender, receiver) = async_channel::bounded(1);
        let work = cx.background_spawn(execute(
            request,
            progress.clone(),
            completed.clone(),
            total.clone(),
            sender,
        ));
        let flag = progress.clone();
        let task = cx.spawn(async move |this, cx| {
            while let Ok(collision) = receiver.recv().await {
                if flag.is_cancelled() {
                    break;
                }
                if this
                    .update(cx, |this, cx| {
                        this.commands.collision = Some(collision);
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
            let report = work.await;
            if let Some(queue) = queue_handle {
                let state = if flag.is_cancelled() {
                    folio_core::queue::TransferState::Cancelled
                } else if !report.failures.is_empty() {
                    folio_core::queue::TransferState::Failed
                } else {
                    folio_core::queue::TransferState::Completed
                };
                queue.finish(queue_id, state, report.failures.first().cloned());
            }
            let _ = this.update(cx, |this, cx| {
                this.notice = Some(report.summary(flag.is_cancelled()));
                let commands = &mut this.commands;
                commands.transfer = None;
                commands.collision = None;
                if direction == Direction::Forward && report.completed > 0 {
                    commands.redo.clear();
                }
                if !report.pending.is_empty() {
                    let stack = if direction == Direction::Undo {
                        &mut commands.undo
                    } else {
                        &mut commands.redo
                    };
                    stack.push(report.pending.into_iter().rev().collect());
                }
                if !report.inverses.is_empty() {
                    let stack = if direction == Direction::Undo {
                        &mut commands.redo
                    } else {
                        &mut commands.undo
                    };
                    stack.push(report.inverses);
                    if stack.len() > 32 {
                        stack.remove(0);
                    }
                }
                this.reselect = report.last_path.and_then(|path| {
                    path.strip_prefix(this.path())
                        .ok()
                        .map(|p| p.as_os_str().to_owned())
                });
                this.reload(cx);
                cx.emit(TabChanged);
            });
        });
        let timer = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        });
        self.notice = None;
        self.commands.transfer = Some(Transfer {
            progress,
            completed,
            total,
            _task: task,
            _timer: timer,
        });
        cx.emit(TabChanged);
        cx.notify();
    }

    /// Makes this pane busy, as a long copy would, until it is told to stop.
    #[cfg(test)]
    pub(crate) fn start_unfinishing_operation_for_test(&mut self, cx: &mut Context<Self>) {
        self.commands.transfer = Some(Transfer {
            progress: Arc::default(),
            completed: Arc::default(),
            total: Arc::default(),
            _task: cx.spawn(async |_, _| std::future::pending::<()>().await),
            _timer: Task::ready(()),
        });
    }

    pub(super) fn command_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let cancel = Button::new("cancel-command")
            .small()
            .label("Cancel")
            .on_click(cx.listener(|this, _, window, cx| this.cancel_command(window, cx)));
        let bar = h_flex()
            .flex_shrink_0()
            .gap_2()
            .px_3()
            .py_2()
            .text_sm()
            .bg(cx.theme().muted);
        if let Some(editor) = &self.commands.editing {
            let label = match editor.kind {
                EditKind::File => "New file",
                EditKind::Folder => "New folder",
                EditKind::Rename => "Rename",
            };
            let mut bar = bar.child(label);
            if editor.kind != EditKind::Rename
                || self.options.layout == super::projection::Layout::Grid
            {
                bar = bar.child(
                    div().flex_1().min_w_0().child(
                        Input::new(&editor.input)
                            .id("item-name")
                            .aria_label(label)
                            .small(),
                    ),
                );
            }
            return Some(
                bar.child(
                    Button::new("save-name")
                        .small()
                        .label(if editor.kind == EditKind::Rename {
                            "Rename"
                        } else {
                            "Create"
                        })
                        .on_click(cx.listener(|this, _, window, cx| this.submit_name(window, cx))),
                )
                .child(cancel)
                .into_any_element(),
            );
        }
        if let Some(deletion) = self
            .commands
            .deletion
            .as_ref()
            .filter(|deletion| deletion.prompt_visible)
        {
            let (prompt, verb) = if deletion.permanent {
                (
                    format!(
                        "Permanently delete {}? This cannot be undone.",
                        deletion.label
                    ),
                    "Delete permanently",
                )
            } else {
                (
                    format!("Move {} to the system trash?", deletion.label),
                    "Move to trash",
                )
            };
            return Some(
                bar.child(div().flex_1().min_w_0().child(prompt))
                    .child(cancel)
                    .child(
                        Button::new("confirm-delete")
                            .danger()
                            .disabled(deletion.items.is_none())
                            .small()
                            .label(verb)
                            .on_click(cx.listener(|this, _, window, cx| {
                                if let Some(items) = this
                                    .commands
                                    .deletion
                                    .take()
                                    .and_then(|deletion| deletion.items)
                                {
                                    this.focus.focus(window, cx);
                                    this.run(Request::Remove(items), cx);
                                }
                            })),
                    )
                    .into_any_element(),
            );
        }
        if let Some(collision) = &self.commands.collision {
            let mut choices = bar.child(
                gpui_kit::component::checkbox::Checkbox::new("remaining")
                    .label("Apply to remaining")
                    .small()
                    .checked(collision.remaining)
                    .on_change(cx.listener(|this, value, _, cx| {
                        if let Some(prompt) = &mut this.commands.collision {
                            prompt.remaining = *value;
                            cx.notify();
                        }
                    })),
            );
            for (id, label, choice) in [
                ("skip", "Skip", Conflict::Skip),
                ("both", "Keep both", Conflict::KeepBoth),
                ("replace", "Replace", Conflict::Replace),
            ] {
                choices = choices.child(Button::new(id).small().label(label).on_click(
                    cx.listener(move |this, _, _, cx| {
                        if let Some(prompt) = this.commands.collision.take() {
                            let _ = prompt.reply.try_send((choice, prompt.remaining));
                            cx.notify();
                        }
                    }),
                ));
            }
            let message = format!(
                "{} already exists. Replace moves the old file to trash and cannot be undone automatically.",
                collision.path.display()
            );
            return Some(
                v_flex()
                    .child(div().px_3().text_sm().child(message))
                    .child(choices.child(cancel))
                    .into_any_element(),
            );
        }
        if let Some(transfer) = &self.commands.transfer {
            let done = transfer.completed.load(Ordering::Relaxed);
            let total = transfer.total.load(Ordering::Relaxed);
            let amount = bytes(transfer.progress.bytes());
            let paused = transfer.progress.is_paused();
            return Some(
                bar.child(format!(
                    "{} {done} of {total} · {amount} copied",
                    if paused { "Paused" } else { "Processing" }
                ))
                .child(
                    Button::new("pause-resume-command")
                        .outline()
                        .small()
                        .label(if paused { "Resume" } else { "Pause" })
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(tx) = &this.commands.transfer {
                                if tx.progress.is_paused() {
                                    tx.progress.resume();
                                } else {
                                    tx.progress.pause();
                                }
                                cx.notify();
                            }
                        })),
                )
                .child(cancel)
                .into_any_element(),
            );
        }
        None
    }
}
