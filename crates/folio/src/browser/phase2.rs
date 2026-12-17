//! Phase 2 browser workflows: archive virtual folder browsing, column and
//! gallery views, on-demand folder size calculation, bulk rename, link
//! management, Open With / reveal actions, transfer queue panel, command
//! palette, settings, and crash recovery.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use folio_core::{
    archive::{self, ArchiveEntry, ArchiveLimits, VirtualEntry},
    bulk_rename::{self, BulkRenameRule, CaseMode, RenamePreview, RenameStatus},
    operations::Progress,
    queue::TransferState,
    size::{FolderSizeProgress, FolderSizeSnapshot, calculate_folder_size},
    state::{LayoutMode, SortField, StartupBehavior, ToolbarItem},
};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Disableable, Icon, Selectable, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement,
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};

use crate::app_state::AppState;

use super::{
    Browser,
    projection::{Layout, bytes},
};

pub(super) struct ArchiveView {
    pub archive_path: PathBuf,
    pub entries: Vec<ArchiveEntry>,
    pub prefix: String,
    pub visible: Vec<VirtualEntry>,
    pub password: Option<String>,
}

pub(super) struct FolderSizeJob {
    pub target: PathBuf,
    pub progress: Arc<FolderSizeProgress>,
    pub latest: FolderSizeSnapshot,
    pub _task: Task<()>,
    pub _timer: Task<()>,
}

pub(super) struct BulkRenameModal {
    pub items: Vec<(PathBuf, bool)>,
    pub find_input: Entity<InputState>,
    pub replace_input: Entity<InputState>,
    pub prefix_input: Entity<InputState>,
    pub suffix_input: Entity<InputState>,
    pub number_start: Option<u32>,
    pub case_mode: CaseMode,
    pub preserve_extension: bool,
    pub previews: Vec<RenamePreview>,
    pub _subscriptions: Vec<Subscription>,
}

pub(super) struct ArchivePasswordModal {
    pub archive_path: PathBuf,
    pub for_create: bool,
    pub sources: Vec<PathBuf>,
    pub input: Entity<InputState>,
    pub _subscription: Subscription,
}

pub(super) struct CommandPaletteModal {
    pub input: Entity<InputState>,
    pub query: String,
    pub _subscription: Subscription,
}

pub(super) struct ColumnEntry {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

#[derive(Default)]
pub(super) struct ColumnViewState {
    pub parent_path: Option<PathBuf>,
    pub parent_items: Vec<ColumnEntry>,
    pub child_path: Option<PathBuf>,
    pub child_items: Vec<ColumnEntry>,
    pub _task: Option<Task<()>>,
}

#[derive(Default)]
pub(super) struct Phase2State {
    pub bulk_rename: Option<BulkRenameModal>,
    pub archive_password: Option<ArchivePasswordModal>,
    pub command_palette: Option<CommandPaletteModal>,
    pub settings_open: bool,
    pub transfers_open: bool,
    pub open_with_apps: Vec<folio_platform::OpenWithApp>,
    pub columns_state: ColumnViewState,
    pub size_job: Option<FolderSizeJob>,
    pub shortcut_draft_action: Option<String>,
    pub shortcut_draft_input: Option<Entity<InputState>>,
}

impl Browser {
    pub(super) fn is_compact(&self, cx: &App) -> bool {
        AppState::get(cx).is_some_and(|s| s.settings.compact_mode)
    }

    pub(super) fn toolbar_shows(&self, item: ToolbarItem, cx: &App) -> bool {
        AppState::get(cx).is_none_or(|s| s.settings.toolbar_items.contains(&item))
    }

    // --- Archive virtual folder browsing & operations ---

    pub(super) fn open_archive(
        &mut self,
        archive_path: PathBuf,
        password: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let pw = password.clone();
        let path_for_worker = archive_path.clone();
        let work = cx.background_spawn(async move {
            archive::list_entries(&path_for_worker, pw.as_deref(), &ArchiveLimits::default())
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(entries) => {
                        let visible = archive::list_virtual_folder(&entries, "");
                        let has_encrypted = entries.iter().any(|e| e.encrypted);
                        this.archive_view = Some(ArchiveView {
                            archive_path: archive_path.clone(),
                            entries,
                            prefix: String::new(),
                            visible,
                            password,
                        });
                        this.cursor = None;
                        this.selection = Default::default();
                        if has_encrypted && this.archive_view.as_ref().is_some_and(|a| a.password.is_none()) {
                            this.notice = Some(
                                "This archive contains encrypted entries. Click “Unlock” to enter a password."
                                    .into(),
                            );
                        }
                    }
                    Err(err) => {
                        this.notice = Some(format!("Could not open archive: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn exit_archive(&mut self, cx: &mut Context<Self>) {
        self.archive_view = None;
        self.cursor = None;
        self.selection = Default::default();
        self.media.preview = None;
        cx.notify();
    }

    pub(super) fn enter_archive_prefix(&mut self, prefix: String, cx: &mut Context<Self>) {
        if let Some(archive) = &mut self.archive_view {
            archive.visible = archive::list_virtual_folder(&archive.entries, &prefix);
            archive.prefix = prefix;
            self.cursor = None;
            self.selection = Default::default();
            cx.notify();
        }
    }

    pub(super) fn archive_up(&mut self, cx: &mut Context<Self>) {
        let next = self.archive_view.as_ref().map(|a| {
            if a.prefix.is_empty() {
                None
            } else {
                Some(
                    a.prefix
                        .rsplit_once('/')
                        .map_or(String::new(), |(parent, _)| parent.to_owned()),
                )
            }
        });
        match next {
            Some(Some(parent)) => self.enter_archive_prefix(parent, cx),
            Some(None) => self.exit_archive(cx),
            None => {}
        }
    }

    pub(super) fn extract_selected_archive(&mut self, cx: &mut Context<Self>) {
        let (archive_path, password, dest_dir) = if let Some(archive) = &self.archive_view {
            let parent = archive
                .archive_path
                .parent()
                .unwrap_or(self.path())
                .to_owned();
            let stem = archive
                .archive_path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy();
            (
                archive.archive_path.clone(),
                archive.password.clone(),
                parent.join(format!("{stem}-extracted")),
            )
        } else if let Some(id) = self.selected_id() {
            let selected = self.path().join(self.directory.entry(id).name());
            if !archive::is_supported_archive(&selected) {
                self.notice = Some(
                    "Select a supported archive (.zip, .7z, .tar, .tar.gz, .gz, .rar).".into(),
                );
                cx.notify();
                return;
            }
            let stem = selected
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let dest = self.path().join(format!("{stem}-extracted"));
            (selected, None, dest)
        } else {
            return;
        };

        let cancelled = Arc::new(AtomicBool::new(false));
        let dest_for_worker = dest_dir.clone();
        let work = cx.background_spawn(async move {
            archive::extract_all(
                &archive_path,
                &dest_for_worker,
                password.as_deref(),
                &ArchiveLimits::default(),
                &cancelled,
            )
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(summary) => {
                        this.notice = Some(format!(
                            "Extracted {} files ({}) to {}",
                            summary.files,
                            bytes(summary.bytes),
                            dest_dir.display()
                        ));
                        this.refresh(cx);
                    }
                    Err(err) => {
                        this.notice = Some(format!("Extraction failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn extract_single_archive_entry(
        &mut self,
        entry_path: String,
        cx: &mut Context<Self>,
    ) {
        let Some(archive) = &self.archive_view else {
            return;
        };
        let archive_path = archive.archive_path.clone();
        let password = archive.password.clone();
        let dest_dir = self.path().to_owned();
        let work = cx.background_spawn(async move {
            archive::extract_entry(
                &archive_path,
                &entry_path,
                &dest_dir,
                password.as_deref(),
                &ArchiveLimits::default(),
            )
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(out) => {
                        this.notice = Some(format!("Extracted {}", out.display()));
                        this.refresh(cx);
                    }
                    Err(err) => {
                        this.notice = Some(format!("Could not extract entry: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn compress_selected_to_zip(
        &mut self,
        password: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let items: Vec<PathBuf> = self
            .selected_files()
            .items()
            .map(|(path, _)| path)
            .collect();
        if items.is_empty() {
            self.notice = Some("Select one or more items to compress.".into());
            cx.notify();
            return;
        }
        let base = if items.len() == 1 {
            items[0]
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        } else {
            "Archive".into()
        };
        let mut dest = self.path().join(format!("{base}.zip"));
        let mut suffix = 2u32;
        while dest.exists() {
            dest = self.path().join(format!("{base} ({suffix}).zip"));
            suffix += 1;
        }
        let dest_for_worker = dest.clone();
        let cancelled = Arc::new(AtomicBool::new(false));
        let work = cx.background_spawn(async move {
            archive::create_zip(&items, &dest_for_worker, password.as_deref(), &cancelled)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(count) => {
                        this.notice = Some(format!(
                            "Created {} ({count} entries)",
                            dest.file_name().unwrap_or_default().to_string_lossy()
                        ));
                        this.refresh(cx);
                    }
                    Err(err) => {
                        this.notice = Some(format!("Could not create archive: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn prompt_archive_password(
        &mut self,
        for_create: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (archive_path, sources) = if for_create {
            let items: Vec<PathBuf> = self
                .selected_files()
                .items()
                .map(|(path, _)| path)
                .collect();
            if items.is_empty() {
                self.notice = Some("Select items to create an encrypted ZIP.".into());
                cx.notify();
                return;
            }
            (self.path().to_owned(), items)
        } else if let Some(archive) = &self.archive_view {
            (archive.archive_path.clone(), Vec::new())
        } else {
            return;
        };

        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Archive password")
                .masked(true)
        });
        let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.confirm_archive_password(cx);
            }
        });
        input.update(cx, |i, cx| i.focus(window, cx));
        self.phase2.archive_password = Some(ArchivePasswordModal {
            archive_path,
            for_create,
            sources,
            input,
            _subscription: sub,
        });
        cx.notify();
    }

    fn confirm_archive_password(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.phase2.archive_password.take() else {
            return;
        };
        let password = modal.input.read(cx).value().to_string();
        let pw = (!password.is_empty()).then_some(password);
        if modal.for_create {
            let _ = modal.sources;
            self.compress_selected_to_zip(pw, cx);
        } else {
            self.open_archive(modal.archive_path, pw, cx);
        }
    }

    // --- On-demand folder size calculation ---

    pub(super) fn calculate_folder_size_for(&mut self, target: PathBuf, cx: &mut Context<Self>) {
        if let Some(prev) = self.phase2.size_job.take() {
            prev.progress.cancel();
        }
        let progress = Arc::new(FolderSizeProgress::default());
        let worker_progress = progress.clone();
        let path = target.clone();
        let work =
            cx.background_spawn(async move { calculate_folder_size(&path, &worker_progress) });
        let poll_progress = progress.clone();
        let timer = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(120))
                    .await;
                let snap = poll_progress.snapshot();
                let updated = this.update(cx, |this, cx| {
                    if let Some(job) = &mut this.phase2.size_job {
                        job.latest = snap;
                        cx.notify();
                    }
                });
                if updated.is_err() {
                    break;
                }
            }
        });
        let target_for_task = target.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.phase2.size_job = None;
                match result {
                    Ok(snap) => {
                        let formatted = format!(
                            "{} ({} files, {} folders)",
                            bytes(snap.bytes),
                            snap.files,
                            snap.folders
                        );
                        this.folder_sizes
                            .insert(target_for_task.clone(), bytes(snap.bytes));
                        this.notice = Some(format!(
                            "{}: {formatted}",
                            target_for_task
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                        ));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {
                        this.notice = Some("Folder size calculation cancelled.".into());
                    }
                    Err(err) => {
                        this.notice = Some(format!("Folder size failed: {err}"));
                    }
                }
                cx.notify();
            });
        });
        self.phase2.size_job = Some(FolderSizeJob {
            target,
            progress,
            latest: FolderSizeSnapshot::default(),
            _task: task,
            _timer: timer,
        });
        cx.notify();
    }

    pub(super) fn calculate_selected_folder_size(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected_id() {
            let target = self.path().join(self.directory.entry(id).name());
            self.calculate_folder_size_for(target, cx);
        } else {
            self.calculate_folder_size_for(self.path().to_owned(), cx);
        }
    }

    pub(super) fn cancel_folder_size(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self.phase2.size_job.take() {
            job.progress.cancel();
            self.notice = Some("Folder size calculation cancelled.".into());
            cx.notify();
        }
    }

    // --- Bulk rename ---

    pub(super) fn open_bulk_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let items: Vec<(PathBuf, bool)> = self.selected_files().items().collect();
        if items.is_empty() {
            self.notice = Some("Select one or more items to bulk rename.".into());
            cx.notify();
            return;
        }
        let find_input = cx.new(|cx| InputState::new(window, cx).placeholder("Find text"));
        let replace_input = cx.new(|cx| InputState::new(window, cx).placeholder("Replace with"));
        let prefix_input = cx.new(|cx| InputState::new(window, cx).placeholder("Prefix"));
        let suffix_input = cx.new(|cx| InputState::new(window, cx).placeholder("Suffix"));

        let mut subs = Vec::new();
        for field in [&find_input, &replace_input, &prefix_input, &suffix_input] {
            subs.push(
                cx.subscribe_in(field, window, |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.refresh_bulk_rename_preview(cx);
                    }
                }),
            );
        }
        find_input.update(cx, |i, cx| i.focus(window, cx));
        let rule = BulkRenameRule {
            preserve_extension: true,
            ..Default::default()
        };
        let previews = bulk_rename::preview(&items, &rule);
        self.phase2.bulk_rename = Some(BulkRenameModal {
            items,
            find_input,
            replace_input,
            prefix_input,
            suffix_input,
            number_start: None,
            case_mode: CaseMode::Keep,
            preserve_extension: true,
            previews,
            _subscriptions: subs,
        });
        cx.notify();
    }

    fn refresh_bulk_rename_preview(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = &mut self.phase2.bulk_rename else {
            return;
        };
        let rule = BulkRenameRule {
            find: modal.find_input.read(cx).value().to_string(),
            replace: modal.replace_input.read(cx).value().to_string(),
            prefix: modal.prefix_input.read(cx).value().to_string(),
            suffix: modal.suffix_input.read(cx).value().to_string(),
            number_start: modal.number_start,
            number_pad: 3,
            case_mode: modal.case_mode,
            preserve_extension: modal.preserve_extension,
        };
        modal.previews = bulk_rename::preview(&modal.items, &rule);
        cx.notify();
    }

    fn apply_bulk_rename(&mut self, cx: &mut Context<Self>) {
        let Some(modal) = self.phase2.bulk_rename.take() else {
            return;
        };
        let plan = modal.previews;
        let work = cx.background_spawn(async move {
            let progress = Progress::default();
            bulk_rename::apply(&plan, &progress)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(undos) => {
                        let count = undos.len();
                        if !undos.is_empty() {
                            this.commands.record_undo_group(undos);
                        }
                        this.notice = Some(format!("Renamed {count} items."));
                        this.refresh(cx);
                    }
                    Err(err) => {
                        this.notice = Some(format!("Bulk rename failed: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    // --- Links, attributes, Open With, Reveal ---

    pub(super) fn create_link_for_selected(
        &mut self,
        platform_native: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(id) = self.selected_id() else {
            self.notice = Some("Select an item to create a link.".into());
            cx.notify();
            return;
        };
        let target = self.path().join(self.directory.entry(id).name());
        let base_name = target
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let ext = if platform_native && cfg!(windows) {
            ".lnk"
        } else if platform_native && cfg!(target_os = "macos") {
            " alias"
        } else {
            " link"
        };
        let mut dest = self.path().join(format!("{base_name}{ext}"));
        let mut n = 2u32;
        while dest.exists() {
            dest = self.path().join(format!("{base_name}{ext} ({n})"));
            n += 1;
        }
        let link_path = dest.clone();
        let work = cx.background_spawn(async move {
            if platform_native {
                folio_platform::create_platform_link(&target, &link_path)
            } else {
                folio_platform::create_symlink(&target, &link_path)
            }
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.notice = Some(format!(
                            "Created {}",
                            dest.file_name().unwrap_or_default().to_string_lossy()
                        ));
                        this.refresh(cx);
                    }
                    Err(err) => {
                        this.notice = Some(format!("Could not create link: {err}"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn toggle_readonly_attribute(
        &mut self,
        path: PathBuf,
        readonly: bool,
        cx: &mut Context<Self>,
    ) {
        let work =
            cx.background_spawn(async move { folio_platform::set_readonly(&path, readonly) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(err) = result {
                    this.notice = Some(format!("Could not update read-only flag: {err}"));
                } else {
                    this.update_preview(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn set_unix_mode_attribute(
        &mut self,
        path: PathBuf,
        mode: u32,
        cx: &mut Context<Self>,
    ) {
        let work = cx.background_spawn(async move { folio_platform::set_unix_mode(&path, mode) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                if let Err(err) = result {
                    this.notice = Some(format!("Could not update permissions: {err}"));
                } else {
                    this.update_preview(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn open_default_app(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        AppState::record_recent(path.clone(), false, cx);
        let work = cx.background_spawn(async move { folio_platform::open_default(&path) });
        cx.spawn(async move |this, cx| {
            if let Err(err) = work.await {
                let _ = this.update(cx, |this, cx| {
                    this.notice = Some(format!("Could not open item: {err}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn open_with_selected(&mut self, app: PathBuf, cx: &mut Context<Self>) {
        let Some(id) = self.selected_id() else { return };
        let path = self.path().join(self.directory.entry(id).name());
        AppState::record_recent(path.clone(), false, cx);
        let work = cx.background_spawn(async move { folio_platform::open_with(&path, &app) });
        cx.spawn(async move |this, cx| {
            if let Err(err) = work.await {
                let _ = this.update(cx, |this, cx| {
                    this.notice = Some(format!("Could not open with app: {err}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn reveal_selected_in_system(&mut self, cx: &mut Context<Self>) {
        let target = self
            .selected_id()
            .map(|id| self.path().join(self.directory.entry(id).name()))
            .unwrap_or_else(|| self.path().to_owned());
        let work = cx.background_spawn(async move { folio_platform::reveal_in_system(&target) });
        cx.spawn(async move |this, cx| {
            if let Err(err) = work.await {
                let _ = this.update(cx, |this, cx| {
                    this.notice = Some(format!("Could not reveal location: {err}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub(super) fn load_open_with_apps(&mut self, cx: &mut Context<Self>) {
        let path = self.path().to_owned();
        let work = cx.background_spawn(async move { folio_platform::list_open_with_apps(&path) });
        cx.spawn(async move |this, cx| {
            let apps = work.await;
            let _ = this.update(cx, |this, cx| {
                this.phase2.open_with_apps = apps;
                cx.notify();
            });
        })
        .detach();
    }

    // --- Column view data loader ---

    pub(super) fn refresh_column_view(&mut self, cx: &mut Context<Self>) {
        if self.options.layout != Layout::Columns {
            return;
        }
        let parent = self.path().parent().map(Path::to_owned);
        let selected_dir = self.selected_id().and_then(|id| {
            let entry = self.directory.entry(id);
            (entry.kind() == folio_core::EntryKind::Folder).then(|| self.path().join(entry.name()))
        });
        let show_hidden = self.show_hidden;
        let work = cx.background_spawn(async move {
            let read_col = |dir: &Path| -> Vec<ColumnEntry> {
                let Ok(rd) = fs::read_dir(dir) else {
                    return Vec::new();
                };
                let mut items: Vec<ColumnEntry> = rd
                    .flatten()
                    .filter_map(|e| {
                        let name = e.file_name().to_string_lossy().into_owned();
                        if !show_hidden && name.starts_with('.') {
                            return None;
                        }
                        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
                        Some(ColumnEntry {
                            name,
                            path: e.path(),
                            is_dir,
                        })
                    })
                    .collect();
                items.sort_by(|a, b| {
                    (!a.is_dir, a.name.to_lowercase()).cmp(&(!b.is_dir, b.name.to_lowercase()))
                });
                items.truncate(500);
                items
            };
            let parent_items = parent.as_deref().map(read_col).unwrap_or_default();
            let child_items = selected_dir.as_deref().map(read_col).unwrap_or_default();
            (parent, parent_items, selected_dir, child_items)
        });
        self.phase2.columns_state._task = Some(cx.spawn(async move |this, cx| {
            let (parent_path, parent_items, child_path, child_items) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.phase2.columns_state.parent_path = parent_path;
                this.phase2.columns_state.parent_items = parent_items;
                this.phase2.columns_state.child_path = child_path;
                this.phase2.columns_state.child_items = child_items;
                cx.notify();
            });
        }));
    }

    // --- Command Palette ---

    pub(super) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.phase2.command_palette.is_some() {
            self.phase2.command_palette = None;
            self.focus.focus(window, cx);
            cx.notify();
            return;
        }
        let input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Type a command or folder…"));
        let sub = cx.subscribe_in(
            &input,
            window,
            |this, field, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    if let Some(palette) = &mut this.phase2.command_palette {
                        palette.query = field.read(cx).value().to_string();
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { .. } => {
                    this.run_first_palette_command(window, cx);
                }
                _ => {}
            },
        );
        input.update(cx, |i, cx| i.focus(window, cx));
        self.phase2.command_palette = Some(CommandPaletteModal {
            input,
            query: String::new(),
            _subscription: sub,
        });
        cx.notify();
    }

    fn palette_commands(&self, query: &str) -> Vec<(&'static str, &'static str)> {
        let all = [
            ("list_view", "View: Switch to List view"),
            ("details_view", "View: Switch to Details view"),
            ("grid_view", "View: Switch to Grid view"),
            ("column_view", "View: Switch to Column view"),
            ("gallery_view", "View: Switch to Gallery view"),
            ("quick_look", "Preview: Toggle Quick Look (Space)"),
            ("toggle_preview", "Preview: Toggle Preview sidebar"),
            ("toggle_sidebar", "Navigation: Toggle Sidebar"),
            ("bulk_rename", "File: Bulk rename selected items…"),
            ("compress_zip", "Archive: Compress selection to ZIP"),
            (
                "compress_zip_pw",
                "Archive: Compress selection to encrypted ZIP…",
            ),
            ("extract_archive", "Archive: Extract selected archive"),
            ("create_symlink", "Link: Create symbolic link for selection"),
            (
                "create_native_link",
                "Link: Create alias / shortcut for selection",
            ),
            ("folder_size", "Info: Calculate folder size"),
            ("reveal_system", "System: Reveal in Finder / Explorer"),
            ("toggle_transfers", "Transfers: Toggle Transfer Queue"),
            ("toggle_compact", "Appearance: Toggle Compact display mode"),
            ("settings", "Preferences: Open Settings…"),
            ("home", "Go: Home folder"),
        ];
        let q = query.trim().to_ascii_lowercase();
        all.into_iter()
            .filter(|(_, label)| q.is_empty() || label.to_ascii_lowercase().contains(&q))
            .collect()
    }

    fn execute_palette_command(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.phase2.command_palette = None;
        match id {
            "list_view" => self.set_layout_and_save(Layout::List, cx),
            "details_view" => self.set_layout_and_save(Layout::Details, cx),
            "grid_view" => self.set_layout_and_save(Layout::Grid, cx),
            "column_view" => self.set_layout_and_save(Layout::Columns, cx),
            "gallery_view" => self.set_layout_and_save(Layout::Gallery, cx),
            "quick_look" => self.toggle_quick_look(cx),
            "toggle_preview" => {
                self.media.open = !self.media.open;
                self.media.properties = false;
                self.update_preview(cx);
            }
            "toggle_sidebar" => self.sidebar = !self.sidebar,
            "bulk_rename" => self.open_bulk_rename(window, cx),
            "compress_zip" => self.compress_selected_to_zip(None, cx),
            "compress_zip_pw" => self.prompt_archive_password(true, window, cx),
            "extract_archive" => self.extract_selected_archive(cx),
            "create_symlink" => self.create_link_for_selected(false, cx),
            "create_native_link" => self.create_link_for_selected(true, cx),
            "folder_size" => self.calculate_selected_folder_size(cx),
            "reveal_system" => self.reveal_selected_in_system(cx),
            "toggle_transfers" => self.phase2.transfers_open = !self.phase2.transfers_open,
            "toggle_compact" => {
                AppState::update(cx, |state| {
                    state.settings.compact_mode = !state.settings.compact_mode;
                });
                AppState::save_settings(cx);
            }
            "settings" => self.phase2.settings_open = true,
            "home" => self.visit(self.home.clone(), window, cx),
            _ => {}
        }
        cx.notify();
    }

    fn run_first_palette_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self
            .phase2
            .command_palette
            .as_ref()
            .map(|p| p.query.clone())
            .unwrap_or_default();
        if let Some((id, _)) = self.palette_commands(&query).first().copied() {
            self.execute_palette_command(id, window, cx);
        }
    }

    // --- Renderers for Phase 2 views & overlays ---

    pub(super) fn archive_virtual_list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let archive = self.archive_view.as_ref()?;
        let theme = cx.theme();
        let archive_name = archive
            .archive_path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let header_path = if archive.prefix.is_empty() {
            archive_name
        } else {
            format!("{archive_name}/{}", archive.prefix)
        };
        let mut list = v_flex()
            .id("archive-entries")
            .flex_1()
            .min_h_0()
            .w_full()
            .gap_1()
            .p_2();
        for (idx, entry) in archive.visible.iter().enumerate() {
            let selected = self.cursor == Some(idx);
            let is_dir = entry.is_dir;
            let full = entry.full_path.clone();
            let extract_path = entry.full_path.clone();
            let size_text = if is_dir {
                "Folder".into()
            } else {
                bytes(entry.size)
            };
            list = list.child(
                h_flex()
                    .id(("archive-entry", idx))
                    .w_full()
                    .h_8()
                    .px_3()
                    .gap_2()
                    .rounded_sm()
                    .text_sm()
                    .items_center()
                    .when(selected, |r| {
                        r.bg(theme.primary).text_color(theme.primary_foreground)
                    })
                    .when(!selected, |r| r.hover(|r| r.bg(theme.muted)))
                    .on_click(cx.listener(move |this, click: &ClickEvent, _, cx| {
                        this.cursor = Some(idx);
                        this.update_preview(cx);
                        if click.click_count() == 2 && is_dir {
                            this.enter_archive_prefix(full.clone(), cx);
                        }
                        cx.notify();
                    }))
                    .child(
                        Icon::new(if is_dir {
                            IconName::Folder
                        } else {
                            IconName::File
                        })
                        .small(),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(entry.name.clone()),
                    )
                    .when(entry.encrypted, |r| {
                        r.child(div().text_xs().child("Encrypted"))
                    })
                    .child(div().w_20().text_right().text_xs().child(size_text))
                    .when(!is_dir, |r| {
                        r.child(
                            Button::new(("extract-entry", idx))
                                .ghost()
                                .xsmall()
                                .label("Extract")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.extract_single_archive_entry(extract_path.clone(), cx);
                                })),
                        )
                    }),
            );
        }
        Some(
            v_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    h_flex()
                        .px_3()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .bg(theme.muted)
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            Button::new("archive-up")
                                .outline()
                                .xsmall()
                                .label("Up")
                                .on_click(cx.listener(|this, _, _, cx| this.archive_up(cx))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .child(format!("Archive: {header_path}")),
                        )
                        .child(
                            Button::new("archive-unlock")
                                .outline()
                                .xsmall()
                                .label("Unlock")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.prompt_archive_password(false, window, cx)
                                })),
                        )
                        .child(
                            Button::new("archive-extract-all")
                                .primary()
                                .xsmall()
                                .label("Extract all")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.extract_selected_archive(cx)),
                                ),
                        )
                        .child(
                            Button::new("archive-exit")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Close))
                                .accessibility_label("Close archive")
                                .on_click(cx.listener(|this, _, _, cx| this.exit_archive(cx))),
                        ),
                )
                .child(list.overflow_y_scrollbar())
                .into_any_element(),
        )
    }

    pub(super) fn column_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let current_path = self.path().to_owned();
        let mut parent_col = v_flex()
            .id("col-parent")
            .w(rems(13.))
            .h_full()
            .border_r_1()
            .border_color(theme.border)
            .p_1()
            .gap_0p5()
            .text_sm();
        for (i, item) in self.phase2.columns_state.parent_items.iter().enumerate() {
            let active = item.path == current_path;
            let dest = item.path.clone();
            let is_dir = item.is_dir;
            parent_col = parent_col.child(
                Button::new(("col-p", i))
                    .ghost()
                    .small()
                    .w_full()
                    .justify_start()
                    .selected(active)
                    .child(
                        h_flex()
                            .gap_1p5()
                            .w_full()
                            .child(
                                Icon::new(if is_dir {
                                    IconName::Folder
                                } else {
                                    IconName::File
                                })
                                .small(),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(item.name.clone())),
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if is_dir {
                            this.visit(dest.clone(), window, cx);
                        }
                    })),
            );
        }

        let mut child_col = v_flex()
            .id("col-child")
            .w(rems(14.))
            .h_full()
            .border_l_1()
            .border_color(theme.border)
            .p_1()
            .gap_0p5()
            .text_sm();
        if self.phase2.columns_state.child_path.is_some() {
            for (i, item) in self.phase2.columns_state.child_items.iter().enumerate() {
                let dest = item.path.clone();
                let is_dir = item.is_dir;
                child_col = child_col.child(
                    Button::new(("col-c", i))
                        .ghost()
                        .small()
                        .w_full()
                        .justify_start()
                        .child(
                            h_flex()
                                .gap_1p5()
                                .w_full()
                                .child(
                                    Icon::new(if is_dir {
                                        IconName::Folder
                                    } else {
                                        IconName::File
                                    })
                                    .small(),
                                )
                                .child(
                                    div().flex_1().min_w_0().truncate().child(item.name.clone()),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if is_dir {
                                this.visit(dest.clone(), window, cx);
                            } else {
                                this.open_default_app(dest.clone(), cx);
                            }
                        })),
                );
            }
        } else {
            child_col = child_col.child(
                div()
                    .p_3()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("Select a folder to inspect its contents."),
            );
        }

        h_flex()
            .id("column-view")
            .flex_1()
            .min_h_0()
            .w_full()
            .when(self.phase2.columns_state.parent_path.is_some(), |row| {
                row.child(parent_col.overflow_y_scrollbar())
            })
            .child(div().flex_1().min_w_0().h_full().child(self.file_list(cx)))
            .child(child_col.overflow_y_scrollbar())
            .into_any_element()
    }

    pub(super) fn gallery_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let stage = if let Some(preview) = &self.media.preview {
            let title = preview.title.clone();
            let body = self.render_preview_content(preview, true, cx);
            v_flex()
                .id("gallery-stage")
                .flex_1()
                .min_h_0()
                .w_full()
                .p_4()
                .gap_2()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                .child(body)
                .overflow_y_scrollbar()
                .into_any_element()
        } else {
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .justify_center()
                .items_center()
                .text_color(cx.theme().muted_foreground)
                .child("Select an item to preview in Gallery view")
                .into_any_element()
        };
        let theme = cx.theme();

        let mut strip = h_flex()
            .id("gallery-strip")
            .h(rems(8.5))
            .w_full()
            .flex_shrink_0()
            .border_t_1()
            .border_color(theme.border)
            .p_2()
            .gap_2();
        for (pos, &id) in self.rows.iter().take(200).enumerate() {
            let entry = self.directory.entry(id);
            let selected = self.selection.contains(pos);
            let name = entry.file_name().to_string_lossy().into_owned();
            let icon = if let Some(image) = self.media.image(id, true) {
                img(image)
                    .object_fit(ObjectFit::Contain)
                    .size(rems(4.))
                    .into_any_element()
            } else {
                Icon::new(if entry.kind() == folio_core::EntryKind::Folder {
                    IconName::Folder
                } else {
                    IconName::File
                })
                .size(rems(3.))
                .into_any_element()
            };
            strip = strip.child(
                v_flex()
                    .id(("gallery-item", id))
                    .w(rems(6.5))
                    .h_full()
                    .flex_shrink_0()
                    .p_1()
                    .gap_1()
                    .rounded_md()
                    .items_center()
                    .justify_center()
                    .when(selected, |card| {
                        card.bg(theme.primary).text_color(theme.primary_foreground)
                    })
                    .when(!selected, |card| card.hover(|c| c.bg(theme.muted)))
                    .on_click(cx.listener(move |this, click: &ClickEvent, window, cx| {
                        this.select(pos, cx);
                        if click.click_count() == 2 {
                            this.open_selected(window, cx);
                        }
                    }))
                    .child(icon)
                    .child(
                        div()
                            .w_full()
                            .truncate()
                            .text_xs()
                            .text_center()
                            .child(name),
                    ),
            );
        }

        v_flex()
            .id("gallery-view")
            .key_context("FileList")
            .track_focus(&self.focus)
            .flex_1()
            .min_h_0()
            .w_full()
            .child(stage)
            .child(strip.overflow_x_scrollbar())
            .into_any_element()
    }

    pub(super) fn recovery_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = AppState::get(cx)?;
        if !state.crashed_previously && state.interrupted_batches.is_empty() {
            return None;
        }
        let interrupted_count = state.interrupted_batches.len();
        let detail = if interrupted_count > 0 {
            format!(
                "Folio recovered from an unexpected shutdown. {interrupted_count} file operation(s) were interrupted; completed items were preserved."
            )
        } else {
            "Folio restored your workspace after an unexpected shutdown.".into()
        };
        let theme = cx.theme();
        Some(
            h_flex()
                .id("recovery-banner")
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .bg(theme.warning.opacity(0.15))
                .border_b_1()
                .border_color(theme.border)
                .child(div().flex_1().min_w_0().text_xs().child(detail))
                .child(
                    Button::new("dismiss-recovery")
                        .outline()
                        .xsmall()
                        .label("Dismiss")
                        .on_click(cx.listener(|_, _, _, cx| {
                            AppState::dismiss_recovery(cx);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    /// Problems with the saved state: a damaged or newer file that was set
    /// aside or left untouched, or a save that keeps failing. Shown in every
    /// window until dismissed.
    pub(super) fn state_notices_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let notices = AppState::get(cx)?.notices.clone();
        if notices.is_empty() {
            return None;
        }
        let theme = cx.theme();
        Some(
            h_flex()
                .id("state-notices")
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .bg(theme.warning.opacity(0.15))
                .border_b_1()
                .border_color(theme.border)
                .child(
                    v_flex().flex_1().min_w_0().gap_0p5().children(
                        notices
                            .into_iter()
                            .map(|notice| div().text_xs().child(notice)),
                    ),
                )
                .child(
                    Button::new("dismiss-state-notices")
                        .outline()
                        .xsmall()
                        .label("Dismiss")
                        .on_click(cx.listener(|_, _, _, cx| AppState::dismiss_notices(cx))),
                )
                .into_any_element(),
        )
    }

    pub(super) fn folder_size_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let job = self.phase2.size_job.as_ref()?;
        let name = job
            .target
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let snap = job.latest;
        Some(
            h_flex()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .bg(cx.theme().muted)
                .border_b_1()
                .border_color(cx.theme().border)
                .child(div().flex_1().text_xs().child(format!(
                    "Calculating size of {name}… {} ({} files, {} folders)",
                    bytes(snap.bytes),
                    snap.files,
                    snap.folders
                )))
                .child(
                    Button::new("cancel-folder-size")
                        .ghost()
                        .xsmall()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_folder_size(cx))),
                )
                .into_any_element(),
        )
    }

    pub(super) fn transfers_panel(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.phase2.transfers_open {
            return None;
        }
        let queue = AppState::get(cx)?.transfers.clone();
        let snapshots = queue.snapshots();
        let limit = queue.max_concurrent();
        let theme = cx.theme();
        let mut panel = v_flex()
            .id("transfers-panel")
            .w_full()
            .max_h(rems(12.))
            .p_2()
            .gap_1p5()
            .bg(theme.muted)
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Transfer queue (max {limit} concurrent)")),
                    )
                    .child(
                        Button::new("clear-transfers")
                            .ghost()
                            .xsmall()
                            .label("Clear finished")
                            .on_click(cx.listener(|_, _, _, cx| {
                                if let Some(s) = AppState::get(cx) {
                                    s.transfers.clear_finished();
                                }
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("close-transfers")
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Close))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.phase2.transfers_open = false;
                                cx.notify();
                            })),
                    ),
            );
        if snapshots.is_empty() {
            panel = panel.child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("No active or recent transfers."),
            );
        } else {
            for snap in snapshots {
                let id = snap.id;
                let state_label = match snap.state {
                    TransferState::Queued => "Queued",
                    TransferState::Running => "Running",
                    TransferState::Paused => "Paused",
                    TransferState::Completed => "Done",
                    TransferState::Cancelled => "Cancelled",
                    TransferState::Failed => "Failed",
                };
                panel = panel.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .text_xs()
                        .child(div().flex_1().truncate().child(format!(
                            "{} · {state_label} ({}/{} · {})",
                            snap.label,
                            snap.completed_items,
                            snap.total_items,
                            bytes(snap.bytes)
                        )))
                        .when(snap.state == TransferState::Running, |r| {
                            r.child(
                                Button::new(("pause-tx", id))
                                    .outline()
                                    .xsmall()
                                    .label("Pause")
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        if let Some(s) = AppState::get(cx) {
                                            s.transfers.pause(id);
                                        }
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(snap.state == TransferState::Paused, |r| {
                            r.child(
                                Button::new(("resume-tx", id))
                                    .primary()
                                    .xsmall()
                                    .label("Resume")
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        if let Some(s) = AppState::get(cx) {
                                            s.transfers.resume(id);
                                        }
                                        cx.notify();
                                    })),
                            )
                        })
                        .when(
                            matches!(
                                snap.state,
                                TransferState::Queued
                                    | TransferState::Running
                                    | TransferState::Paused
                            ),
                            |r| {
                                r.child(
                                    Button::new(("cancel-tx", id))
                                        .ghost()
                                        .xsmall()
                                        .label("Cancel")
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            if let Some(s) = AppState::get(cx) {
                                                s.transfers.cancel(id);
                                            }
                                            cx.notify();
                                        })),
                                )
                            },
                        ),
                );
            }
        }
        Some(panel.overflow_y_scrollbar().into_any_element())
    }

    pub(super) fn phase2_overlays(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut overlays = Vec::new();
        if let Some(ql) = self.quick_look_overlay(cx) {
            overlays.push(ql);
        }
        if let Some(br) = self.bulk_rename_overlay(cx) {
            overlays.push(br);
        }
        if let Some(pw) = self.archive_password_overlay(cx) {
            overlays.push(pw);
        }
        if let Some(cp) = self.command_palette_overlay(cx) {
            overlays.push(cp);
        }
        if let Some(st) = self.settings_overlay(cx) {
            overlays.push(st);
        }
        overlays
    }

    fn bulk_rename_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let modal = self.phase2.bulk_rename.as_ref()?;
        let theme = cx.theme();
        let has_blocked = modal.previews.iter().any(RenamePreview::is_blocked);
        let ready_count = modal
            .previews
            .iter()
            .filter(|p| p.status == RenameStatus::Ready)
            .count();

        let mut table = v_flex().id("bulk-preview-list").gap_1().flex_1().min_h_0();
        for (i, item) in modal.previews.iter().enumerate() {
            let (badge, color) = match &item.status {
                RenameStatus::Unchanged => ("Unchanged".into(), theme.muted_foreground),
                RenameStatus::Ready => ("Ready".into(), theme.success),
                RenameStatus::Conflict(msg) => (format!("Conflict: {msg}"), theme.danger),
                RenameStatus::Invalid(msg) => (format!("Invalid: {msg}"), theme.danger),
            };
            table = table.child(
                h_flex()
                    .id(("br-row", i))
                    .gap_2()
                    .text_xs()
                    .py_0p5()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().flex_1().truncate().child(item.old_name.clone()))
                    .child(div().text_color(theme.muted_foreground).child("→"))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(item.new_name.clone()),
                    )
                    .child(
                        div()
                            .w(rems(9.))
                            .truncate()
                            .text_right()
                            .text_color(color)
                            .child(badge),
                    ),
            );
        }

        Some(
            div()
                .id("bulk-rename-backdrop")
                .absolute()
                .inset_0()
                .bg(theme.background.opacity(0.8))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .child(
                    v_flex()
                        .w(rems(42.))
                        .max_h(rems(34.))
                        .bg(theme.popover)
                        .border_1()
                        .border_color(theme.border)
                        .rounded_lg()
                        .p_4()
                        .gap_3()
                        .child(
                            h_flex()
                                .items_center()
                                .child(
                                    div().flex_1().font_weight(FontWeight::SEMIBOLD).child(
                                        format!("Bulk rename ({} items)", modal.items.len()),
                                    ),
                                )
                                .child(
                                    Button::new("br-close")
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(IconName::Close))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.phase2.bulk_rename = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .child(Input::new(&modal.find_input).id("br-find").small()),
                                )
                                .child(div().flex_1().child(
                                    Input::new(&modal.replace_input).id("br-replace").small(),
                                )),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div().flex_1().child(
                                        Input::new(&modal.prefix_input).id("br-prefix").small(),
                                    ),
                                )
                                .child(div().flex_1().child(
                                    Input::new(&modal.suffix_input).id("br-suffix").small(),
                                )),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    Checkbox::new("br-number")
                                        .small()
                                        .label("Append sequence (001…)")
                                        .checked(modal.number_start.is_some())
                                        .on_change(cx.listener(|this, _, _, cx| {
                                            if let Some(m) = &mut this.phase2.bulk_rename {
                                                m.number_start = if m.number_start.is_some() {
                                                    None
                                                } else {
                                                    Some(1)
                                                };
                                            }
                                            this.refresh_bulk_rename_preview(cx);
                                        })),
                                )
                                .child(
                                    Checkbox::new("br-ext")
                                        .small()
                                        .label("Preserve extension")
                                        .checked(modal.preserve_extension)
                                        .on_change(cx.listener(|this, _, _, cx| {
                                            if let Some(m) = &mut this.phase2.bulk_rename {
                                                m.preserve_extension = !m.preserve_extension;
                                            }
                                            this.refresh_bulk_rename_preview(cx);
                                        })),
                                )
                                .child(
                                    Button::new("br-case")
                                        .outline()
                                        .xsmall()
                                        .label(format!("Case: {:?}", modal.case_mode))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(m) = &mut this.phase2.bulk_rename {
                                                m.case_mode = match m.case_mode {
                                                    CaseMode::Keep => CaseMode::Lower,
                                                    CaseMode::Lower => CaseMode::Upper,
                                                    CaseMode::Upper => CaseMode::Title,
                                                    CaseMode::Title => CaseMode::Keep,
                                                };
                                            }
                                            this.refresh_bulk_rename_preview(cx);
                                        })),
                                ),
                        )
                        .child(table.overflow_y_scrollbar())
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("br-cancel")
                                        .ghost()
                                        .small()
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.phase2.bulk_rename = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("br-apply")
                                        .primary()
                                        .small()
                                        .disabled(has_blocked || ready_count == 0)
                                        .label(format!("Rename {ready_count} items"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.apply_bulk_rename(cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn archive_password_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let modal = self.phase2.archive_password.as_ref()?;
        let theme = cx.theme();
        let title = if modal.for_create {
            "Create password-protected ZIP"
        } else {
            "Unlock encrypted archive"
        };
        Some(
            div()
                .id("archive-pw-backdrop")
                .absolute()
                .inset_0()
                .bg(theme.background.opacity(0.8))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    v_flex()
                        .w(rems(24.))
                        .bg(theme.popover)
                        .border_1()
                        .border_color(theme.border)
                        .rounded_lg()
                        .p_4()
                        .gap_3()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                        .child(Input::new(&modal.input).id("archive-pw-input").small())
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    Button::new("archive-pw-cancel")
                                        .ghost()
                                        .small()
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.phase2.archive_password = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("archive-pw-ok")
                                        .primary()
                                        .small()
                                        .label("Continue")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.confirm_archive_password(cx);
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn command_palette_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let palette = self.phase2.command_palette.as_ref()?;
        let theme = cx.theme();
        let commands = self.palette_commands(&palette.query);
        let mut list = v_flex().id("palette-items").gap_0p5().max_h(rems(20.));
        for (id, label) in commands {
            list = list.child(
                Button::new(SharedString::from(format!("palette-{id}")))
                    .ghost()
                    .small()
                    .w_full()
                    .justify_start()
                    .label(label)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.execute_palette_command(id, window, cx);
                    })),
            );
        }
        Some(
            div()
                .id("palette-backdrop")
                .absolute()
                .inset_0()
                .bg(theme.background.opacity(0.75))
                .flex()
                .items_start()
                .justify_center()
                .pt_12()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.phase2.command_palette = None;
                    cx.notify();
                }))
                .child(
                    v_flex()
                        .id("palette-modal")
                        .w(rems(32.))
                        .bg(theme.popover)
                        .border_1()
                        .border_color(theme.border)
                        .rounded_lg()
                        .p_3()
                        .gap_2()
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            Input::new(&palette.input)
                                .id("palette-search")
                                .small()
                                .prefix(Icon::new(IconName::Search).small()),
                        )
                        .child(list.overflow_y_scrollbar()),
                )
                .into_any_element(),
        )
    }

    fn settings_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.phase2.settings_open {
            return None;
        }
        let state = AppState::get(cx)?;
        let settings = state.settings.clone();
        let conflicts = settings.shortcut_conflicts();
        let theme = cx.theme();

        let mut toolbar_section = v_flex().gap_1();
        for &item in ToolbarItem::ALL {
            let visible = settings.toolbar_items.contains(&item);
            toolbar_section = toolbar_section.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        Checkbox::new(("tb-vis", item as usize))
                            .small()
                            .label(item.label())
                            .checked(visible)
                            .on_change(cx.listener(move |_, _, _, cx| {
                                AppState::update(cx, |s| {
                                    s.settings.toggle_toolbar_item(item);
                                });
                                AppState::save_settings(cx);
                                cx.notify();
                            })),
                    )
                    .when(visible, |row| {
                        row.child(
                            Button::new(("tb-up", item as usize))
                                .ghost()
                                .xsmall()
                                .label("↑")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    AppState::update(cx, |s| {
                                        s.settings.move_toolbar_item(item, -1);
                                    });
                                    AppState::save_settings(cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new(("tb-dn", item as usize))
                                .ghost()
                                .xsmall()
                                .label("↓")
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    AppState::update(cx, |s| {
                                        s.settings.move_toolbar_item(item, 1);
                                    });
                                    AppState::save_settings(cx);
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }

        let mut shortcuts_section = v_flex().gap_1();
        if !conflicts.is_empty() {
            for conflict in &conflicts {
                shortcuts_section = shortcuts_section.child(
                    div().text_xs().text_color(theme.danger).child(format!(
                        "Conflict on “{}”: {}",
                        conflict.shortcut,
                        conflict.actions.join(", ")
                    )),
                );
            }
        }
        for (action, key) in &settings.shortcuts {
            let action_name = action.clone();
            let editing = self.phase2.shortcut_draft_action.as_deref() == Some(action.as_str());
            shortcuts_section = shortcuts_section.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .child(div().flex_1().child(action.replace('_', " ")))
                    .when(editing, |row| {
                        if let Some(input) = &self.phase2.shortcut_draft_input {
                            row.child(
                                div()
                                    .w_32()
                                    .child(Input::new(input).id("shortcut-edit").xsmall()),
                            )
                            .child(
                                Button::new("shortcut-save")
                                    .primary()
                                    .xsmall()
                                    .label("Save")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let (Some(act), Some(inp)) = (
                                            this.phase2.shortcut_draft_action.take(),
                                            this.phase2.shortcut_draft_input.take(),
                                        ) {
                                            let val = inp.read(cx).value().to_string();
                                            AppState::update(cx, |s| {
                                                s.settings.shortcuts.insert(act, val);
                                            });
                                            AppState::save_settings(cx);
                                        }
                                        cx.notify();
                                    })),
                            )
                        } else {
                            row
                        }
                    })
                    .when(!editing, |row| {
                        let key_clone = key.clone();
                        row.child(
                            Button::new(SharedString::from(format!("sc-{action_name}")))
                                .outline()
                                .xsmall()
                                .label(key.clone())
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let inp = cx.new(|cx| InputState::new(window, cx));
                                    inp.update(cx, |i, cx| {
                                        i.set_value(key_clone.clone(), window, cx);
                                        i.focus(window, cx);
                                    });
                                    this.phase2.shortcut_draft_action = Some(action_name.clone());
                                    this.phase2.shortcut_draft_input = Some(inp);
                                    cx.notify();
                                })),
                        )
                    }),
            );
        }

        Some(
            div()
                .id("settings-backdrop")
                .absolute()
                .inset_0()
                .bg(theme.background.opacity(0.8))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .child(
                    v_flex()
                        .w(rems(38.))
                        .max_h(rems(36.))
                        .bg(theme.popover)
                        .border_1()
                        .border_color(theme.border)
                        .rounded_lg()
                        .p_4()
                        .gap_3()
                        .child(
                            h_flex()
                                .items_center()
                                .border_b_1()
                                .border_color(theme.border)
                                .pb_2()
                                .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child("Settings"))
                                .child(
                                    Button::new("settings-close")
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(IconName::Close))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.phase2.settings_open = false;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            v_flex()
                                .id("settings-body")
                                .flex_1()
                                .min_h_0()
                                .gap_3()
                                .child(
                                    v_flex()
                                        .gap_1p5()
                                        .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child("General & startup"))
                                        .child(
                                            Checkbox::new("set-compact")
                                                .small()
                                                .label("Compact display mode")
                                                .checked(settings.compact_mode)
                                                .on_change(cx.listener(|_, _, _, cx| {
                                                    AppState::update(cx, |s| {
                                                        s.settings.compact_mode = !s.settings.compact_mode;
                                                    });
                                                    AppState::save_settings(cx);
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            Checkbox::new("set-confirm-trash")
                                                .small()
                                                .label("Confirm before moving items to Trash")
                                                .checked(settings.confirm_trash)
                                                .on_change(cx.listener(|_, _, _, cx| {
                                                    AppState::update(cx, |s| {
                                                        s.settings.confirm_trash = !s.settings.confirm_trash;
                                                    });
                                                    AppState::save_settings(cx);
                                                    cx.notify();
                                                })),
                                        )
                                        .child(
                                            div()
                                                .id("set-permanent-delete-note")
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child("Permanent deletion always asks for confirmation."),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(div().text_xs().child("Startup:"))
                                                .child(
                                                    Button::new("set-startup")
                                                        .outline()
                                                        .xsmall()
                                                        .label(match settings.startup_behavior {
                                                            StartupBehavior::RestoreSession => "Restore previous session",
                                                            StartupBehavior::HomeFolder => "Open Home folder",
                                                        })
                                                        .on_click(cx.listener(|_, _, _, cx| {
                                                            AppState::update(cx, |s| {
                                                                s.settings.startup_behavior = match s.settings.startup_behavior {
                                                                    StartupBehavior::RestoreSession => StartupBehavior::HomeFolder,
                                                                    StartupBehavior::HomeFolder => StartupBehavior::RestoreSession,
                                                                };
                                                            });
                                                            AppState::save_settings(cx);
                                                            cx.notify();
                                                        })),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(div().text_xs().child("Default view:"))
                                                .child(
                                                    Button::new("set-def-layout")
                                                        .outline()
                                                        .xsmall()
                                                        .label(format!("{:?}", settings.default_layout))
                                                        .on_click(cx.listener(|_, _, _, cx| {
                                                            AppState::update(cx, |s| {
                                                                s.settings.default_layout = match s.settings.default_layout {
                                                                    LayoutMode::List => LayoutMode::Details,
                                                                    LayoutMode::Details => LayoutMode::Grid,
                                                                    LayoutMode::Grid => LayoutMode::Columns,
                                                                    LayoutMode::Columns => LayoutMode::Gallery,
                                                                    LayoutMode::Gallery => LayoutMode::List,
                                                                };
                                                            });
                                                            AppState::save_settings(cx);
                                                            cx.notify();
                                                        })),
                                                )
                                                .child(div().text_xs().child("Default sort:"))
                                                .child(
                                                    Button::new("set-def-sort")
                                                        .outline()
                                                        .xsmall()
                                                        .label(format!("{:?}", settings.default_sort))
                                                        .on_click(cx.listener(|_, _, _, cx| {
                                                            AppState::update(cx, |s| {
                                                                s.settings.default_sort = match s.settings.default_sort {
                                                                    SortField::Name => SortField::Type,
                                                                    SortField::Type => SortField::Size,
                                                                    SortField::Size => SortField::Modified,
                                                                    SortField::Modified => SortField::Name,
                                                                };
                                                            });
                                                            AppState::save_settings(cx);
                                                            cx.notify();
                                                        })),
                                                ),
                                        )
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(div().text_xs().child(format!(
                                                    "Concurrent transfers: {}",
                                                    settings.max_concurrent_transfers
                                                )))
                                                .child(
                                                    Button::new("set-tx-dec")
                                                        .outline()
                                                        .xsmall()
                                                        .label("-")
                                                        .on_click(cx.listener(|_, _, _, cx| {
                                                            AppState::update(cx, |s| {
                                                                s.settings.max_concurrent_transfers =
                                                                    s.settings.max_concurrent_transfers.saturating_sub(1).max(1);
                                                            });
                                                            AppState::save_settings(cx);
                                                            cx.notify();
                                                        })),
                                                )
                                                .child(
                                                    Button::new("set-tx-inc")
                                                        .outline()
                                                        .xsmall()
                                                        .label("+")
                                                        .on_click(cx.listener(|_, _, _, cx| {
                                                            AppState::update(cx, |s| {
                                                                s.settings.max_concurrent_transfers =
                                                                    (s.settings.max_concurrent_transfers + 1).min(8);
                                                            });
                                                            AppState::save_settings(cx);
                                                            cx.notify();
                                                        })),
                                                ),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .pt_2()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child("Customize toolbar"))
                                        .child(toolbar_section),
                                )
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .pt_2()
                                        .border_t_1()
                                        .border_color(theme.border)
                                        .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child("Keyboard shortcuts"))
                                        .child(shortcuts_section),
                                )
                                .overflow_y_scrollbar(),
                        ),
                )
                .into_any_element(),
        )
    }

    pub(super) fn set_layout_and_save(&mut self, layout: Layout, cx: &mut Context<Self>) {
        self.options.layout = layout;
        self.media.cancel_loading();
        self.update_preview(cx);
        self.scroll = UniformListScrollHandle::default();
        self.save_current_folder_prefs(cx);
        if layout == Layout::Columns {
            self.refresh_column_view(cx);
        }
        cx.notify();
    }

    pub(super) fn save_current_folder_prefs(&self, cx: &mut App) {
        AppState::save_folder_preferences(self.path(), self.options.into(), cx);
    }
}

pub(super) fn folder_size_cache() -> HashMap<PathBuf, String> {
    HashMap::new()
}
