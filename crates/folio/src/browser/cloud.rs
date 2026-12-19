//! Cloud-backed files (OneDrive, iCloud Drive and other providers that appear
//! as folders): what state each item is in, and the actions the user can
//! take on it.
//!
//! Folio never downloads a file on its own. Listing, previews, thumbnails,
//! search and indexing only read attributes. A file is downloaded when the
//! user asks: with Download, or by opening it (the provider does that).

use std::{
    fs, io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    time::Duration,
};

use folio_core::cloud::{Download, download};
use folio_platform::{CloudAvailability, CloudState};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Icon, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        tooltip::Tooltip,
    },
    *,
};

use super::{Browser, media::computer_name, projection::bytes};

/// How often the download banner refreshes its byte count.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// A download the user asked for, in progress.
pub(super) struct DownloadJob {
    label: String,
    files_total: Arc<AtomicUsize>,
    files_done: Arc<AtomicUsize>,
    bytes: Arc<AtomicU64>,
    cancelled: Arc<AtomicBool>,
    _task: Task<()>,
    _ticker: Task<()>,
}

impl Drop for DownloadJob {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

/// The icon and wording for an item's cloud state.
pub(super) fn badge(state: &CloudState) -> (IconName, String) {
    let text = folio_core::cloud::availability_label(state).to_owned();
    let icon = if state.error.is_some() {
        IconName::TriangleAlert
    } else if state.syncing {
        IconName::RefreshCw
    } else {
        match state.availability {
            CloudAvailability::OnlineOnly => IconName::Cloud,
            CloudAvailability::AlwaysKeep => IconName::Pin,
            CloudAvailability::Local => IconName::Check,
        }
    };
    (icon, text)
}

impl Browser {
    /// The small indicator shown at the end of a file's name.
    pub(super) fn cloud_indicator(&self, id: usize, name: &str, cx: &App) -> Option<AnyElement> {
        let state = self
            .media
            .details
            .get(&id)
            .and_then(|detail| detail.cloud.clone());
        let conflict = folio_core::cloud::conflict_original(name, computer_name().as_deref());
        if state.is_none() && conflict.is_none() {
            return None;
        }
        let theme = cx.theme();
        let mut indicator = h_flex().gap_1().flex_shrink_0();
        if let Some(state) = &state {
            let (icon, text) = badge(state);
            let color = if state.error.is_some() {
                theme.danger
            } else {
                theme.muted_foreground
            };
            indicator = indicator.child(
                div()
                    .id(SharedString::from(format!("cloud-{id}")))
                    .test_support()
                    .tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
                    .child(Icon::new(icon).xsmall().text_color(color)),
            );
        }
        if let Some(original) = conflict {
            indicator = indicator.child(
                div()
                    .id(SharedString::from(format!("conflict-{id}")))
                    .tooltip(move |window, cx| {
                        Tooltip::new(format!("Looks like a sync conflict copy of “{original}”"))
                            .build(window, cx)
                    })
                    .child(
                        Icon::new(IconName::TriangleAlert)
                            .xsmall()
                            .text_color(theme.warning),
                    ),
            );
        }
        Some(indicator.into_any_element())
    }

    /// Paths of the selected items (or the item under the cursor).
    fn cloud_targets(&self) -> Vec<PathBuf> {
        self.selected_files()
            .items()
            .map(|(path, _)| path)
            .collect()
    }

    /// Download the selected online-only files. Files that are already on
    /// this device are skipped.
    pub(super) fn download_selected(&mut self, cx: &mut Context<Self>) {
        let targets = self.cloud_targets();
        self.download_paths(targets, cx);
    }

    /// The only place Folio reads an online-only file on its own initiative
    /// is here, because the user chose Download.
    pub(super) fn download_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() || self.downloads.is_some() {
            return;
        }
        let label = match paths.as_slice() {
            [only] => only
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
            many => format!("{} items", many.len()),
        };
        let files_total = Arc::new(AtomicUsize::new(0));
        let files_done = Arc::new(AtomicUsize::new(0));
        let byte_count = Arc::new(AtomicU64::new(0));
        let cancelled = Arc::new(AtomicBool::new(false));
        let work = {
            let (files_total, files_done, byte_count, cancelled) = (
                files_total.clone(),
                files_done.clone(),
                byte_count.clone(),
                cancelled.clone(),
            );
            cx.background_spawn(async move {
                let mut failures = Vec::new();
                let online_only: Vec<PathBuf> = paths
                    .into_iter()
                    .filter(|path| {
                        fs::symlink_metadata(path)
                            .ok()
                            .and_then(|meta| folio_platform::cloud_state(path, &meta))
                            .is_some_and(|state| {
                                state.availability == CloudAvailability::OnlineOnly
                            })
                    })
                    .collect();
                files_total.store(online_only.len(), Ordering::Relaxed);
                for path in online_only {
                    if cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                    match download(&path, &cancelled, &byte_count) {
                        Ok(Download::Started | Download::Completed { .. }) => {}
                        Err(error) if error.kind() == io::ErrorKind::Interrupted => break,
                        Err(error) => failures.push(format!(
                            "{}: {}",
                            path.file_name().unwrap_or_default().to_string_lossy(),
                            folio_core::explain::explain(&error)
                        )),
                    }
                    files_done.fetch_add(1, Ordering::Relaxed);
                }
                failures
            })
        };
        let task = cx.spawn(async move |this, cx| {
            let failures = work.await;
            let _ = this.update(cx, |this, cx| {
                let was_cancelled = this
                    .downloads
                    .as_ref()
                    .is_some_and(|job| job.cancelled.load(Ordering::Relaxed));
                this.downloads = None;
                this.notice = Some(match (failures.first(), was_cancelled) {
                    (Some(first), _) => format!(
                        "{} download{} failed. {first}",
                        failures.len(),
                        if failures.len() == 1 { "" } else { "s" }
                    ),
                    (None, true) => "Download cancelled.".into(),
                    (None, false) => "Download finished.".into(),
                });
                this.refresh_cloud_details(cx);
            });
        });
        let ticker = {
            let shown = byte_count.clone();
            cx.spawn(async move |this, cx| {
                let mut last = u64::MAX;
                loop {
                    cx.background_executor().timer(PROGRESS_INTERVAL).await;
                    let now = shown.load(Ordering::Relaxed);
                    if now != last {
                        last = now;
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            return;
                        }
                    }
                }
            })
        };
        self.downloads = Some(DownloadJob {
            label,
            files_total,
            files_done,
            bytes: byte_count,
            cancelled,
            _task: task,
            _ticker: ticker,
        });
        cx.notify();
    }

    /// Always keep the selected items on this device (`keep == true`), or let
    /// the provider remove their local copy and keep them online only.
    pub(super) fn set_cloud_retention(&mut self, keep: bool, cx: &mut Context<Self>) {
        if self.is_busy() || self.commands.is_confirming() {
            return;
        }
        let targets = self.cloud_targets();
        if targets.is_empty() {
            return;
        }
        let work = cx.background_spawn(async move {
            let mut failures = Vec::new();
            let mut changed = 0usize;
            for path in targets {
                let result = if keep {
                    folio_platform::cloud_keep_on_device(&path)
                } else {
                    folio_platform::cloud_free_space(&path)
                };
                match result {
                    Ok(()) => changed += 1,
                    // Items no provider manages are left alone.
                    Err(error) if error.kind() == io::ErrorKind::Unsupported => {}
                    Err(error) => failures.push(format!(
                        "{}: {}",
                        path.file_name().unwrap_or_default().to_string_lossy(),
                        folio_core::explain::explain(&error)
                    )),
                }
            }
            (changed, failures)
        });
        cx.spawn(async move |this, cx| {
            let (changed, failures) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.notice = Some(if let Some(first) = failures.first() {
                    format!("Couldn’t change {} item(s). {first}", failures.len())
                } else if changed == 0 {
                    "None of the selected items is managed by a sync app.".into()
                } else if keep {
                    "The sync app will keep these items on this device.".into()
                } else {
                    "The sync app will free up the space used by these items.".into()
                });
                this.refresh_cloud_details(cx);
            });
        })
        .detach();
    }

    /// Read the cloud state of the visible rows again.
    fn refresh_cloud_details(&mut self, cx: &mut Context<Self>) {
        self.media
            .details
            .retain(|_, detail| detail.cloud.is_none());
        self.media.cancel_loading();
        self.update_preview(cx);
        cx.notify();
    }

    /// Progress of a download in progress, with a way to stop it.
    pub(super) fn download_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let job = self.downloads.as_ref()?;
        let total = job.files_total.load(Ordering::Relaxed);
        let done = job.files_done.load(Ordering::Relaxed);
        let text = format!(
            "Downloading {}… {} of {} · {}",
            job.label,
            (done + 1).min(total.max(1)),
            total.max(1),
            bytes(job.bytes.load(Ordering::Relaxed))
        );
        let theme = cx.theme();
        Some(
            h_flex()
                .id("download-banner")
                .w_full()
                .px_3()
                .py_1()
                .gap_2()
                .items_center()
                .bg(theme.muted)
                .border_b_1()
                .border_color(theme.border)
                .child(div().flex_1().min_w_0().text_xs().child(text))
                .child(
                    Button::new("cancel-download")
                        .ghost()
                        .xsmall()
                        .label("Cancel")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(job) = &this.downloads {
                                job.cancelled.store(true, Ordering::Relaxed);
                            }
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }
}
