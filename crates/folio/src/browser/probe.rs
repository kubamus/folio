//! Opt-in release instrumentation. Advance only after a real file viewport has
//! been laid out and GPUI calls back on the next frame. This measures a frame
//! boundary, not the instant the monitor presented it.
use super::{
    Browser,
    projection::{Layout, Sort},
};
use gpui_kit::*;
use std::{
    collections::BTreeMap,
    ops::Range,
    sync::OnceLock,
    time::{Duration, Instant},
};

static LAUNCH: OnceLock<Instant> = OnceLock::new();

fn dispatch_key(key: &'static str, window: &mut Window, cx: &mut App) {
    // Release the view borrow before dispatching through the real keymap.
    window.defer(cx, move |window, cx| {
        window.dispatch_keystroke(Keystroke::parse(key).expect("known navigation key"), cx);
    });
}
pub(crate) fn mark_launch() {
    let _ = LAUNCH.set(Instant::now());
}

enum Stage {
    Startup,
    Child,
    Back,
    Filter,
    Clear,
    Sort,
    Scroll(usize),
    Input(usize),
    Thumbnail,
    Preview,
}

pub(super) struct Probe {
    stage: Stage,
    start: Instant,
    metrics: BTreeMap<&'static str, Vec<u64>>,
    entries: usize,
    queued: bool,
}

impl Probe {
    pub(super) fn from_environment() -> Option<Self> {
        let entries = std::env::var("FOLIO_DESKTOP_BENCH_ENTRIES")
            .ok()?
            .parse()
            .ok()?;
        Some(Self {
            stage: Stage::Startup,
            start: *LAUNCH.get()?,
            metrics: BTreeMap::new(),
            entries,
            queued: false,
        })
    }

    fn record(&mut self, metric: &'static str) {
        self.metrics
            .entry(metric)
            .or_default()
            .push(self.start.elapsed().as_nanos() as u64);
        self.start = Instant::now();
    }

    fn advance(
        &mut self,
        view: &mut Browser,
        window: &mut Window,
        cx: &mut Context<Browser>,
    ) -> bool {
        match self.stage {
            Stage::Startup => {
                self.record("startup.main_to_list_ns");
                cx.background_spawn(async {
                    use std::io::Write;
                    println!("FOLIO_READY");
                    let _ = std::io::stdout().flush();
                })
                .detach();
                self.stage = Stage::Child;
                view.select(0, cx);
                view.open_selected(window, cx);
            }
            Stage::Child => {
                self.record("navigation.first_visit_ns");
                self.stage = Stage::Back;
                view.history.back();
                view.load(window, cx);
            }
            Stage::Back => {
                self.record("navigation.revisit_ns");
                self.stage = Stage::Filter;
                view.filter
                    .update(cx, |field, cx| field.set_value("match-", window, cx));
                view.filter_rows(cx);
            }
            Stage::Filter => {
                self.record("view.filter_ns");
                self.stage = Stage::Clear;
                view.filter
                    .update(cx, |field, cx| field.set_value("", window, cx));
                view.filter_rows(cx);
            }
            Stage::Clear => {
                self.record("view.clear_filter_ns");
                self.stage = Stage::Sort;
                view.options.sort = Sort::Name;
                view.options.descending = true;
                view.filter_rows(cx);
            }
            Stage::Sort => {
                self.record("view.sort_ns");
                self.stage = Stage::Scroll(0);
                view.select(view.rows.len() - 1, cx);
            }
            Stage::Scroll(step) => {
                self.record("view.scroll_ns");
                if step < 31 {
                    self.stage = Stage::Scroll(step + 1);
                    view.select(
                        if step % 2 == 0 {
                            0
                        } else {
                            view.rows.len() - 1
                        },
                        cx,
                    );
                } else {
                    self.stage = Stage::Input(0);
                    dispatch_key("down", window, cx);
                }
            }
            Stage::Input(step) => {
                self.record("input.selection_ns");
                if step < 31 {
                    self.stage = Stage::Input(step + 1);
                    dispatch_key(if step % 2 == 0 { "up" } else { "down" }, window, cx);
                } else {
                    self.stage = Stage::Thumbnail;
                    view.options.layout = Layout::Grid;
                    view.media.reset(cx);
                    view.select(0, cx);
                }
            }
            Stage::Thumbnail => {
                self.record("thumbnails.load_ns");
                self.stage = Stage::Preview;
                view.media.open = true;
                view.update_preview(cx);
                cx.notify();
            }
            Stage::Preview => {
                self.record("preview.open_ns");
                let results = std::mem::take(&mut self.metrics);
                // Keep the real window idle long enough for external sampling.
                cx.spawn(async move |_, cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs(10))
                        .await;
                    cx.background_spawn(async move {
                        println!(
                            "FOLIO_RESULTS {}",
                            serde_json::to_string(&results).expect("numeric samples")
                        );
                    })
                    .await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
                return true;
            }
        }
        false
    }
}

impl Browser {
    pub(super) fn measure_frame(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(probe) = &self.probe else { return };
        if probe.queued || range.len() < 2 || !self.directory.is_complete() || self.error.is_some()
        {
            return;
        }
        let first = self
            .rows
            .first()
            .map(|&id| self.directory.entry(id).file_name().to_string_lossy())
            .unwrap_or_default();
        let ready = match probe.stage {
            Stage::Startup | Stage::Back | Stage::Clear => {
                self.rows.len() == probe.entries && first == "folder"
            }
            Stage::Child => self.rows.len() == 32 && first == "child-00",
            Stage::Filter => self.rows.len() == 20 && first == "match-00.txt",
            Stage::Sort => first == "z-image.png",
            Stage::Input(step) => self.cursor == Some(if step % 2 == 0 { 1 } else { 0 }),
            Stage::Scroll(_) => self.cursor.is_some_and(|row| range.contains(&row)),
            Stage::Thumbnail => self.media.has_thumbnail(self.rows[0]),
            Stage::Preview => self.media.has_image_preview(),
        };
        if !ready {
            return;
        }
        self.probe.as_mut().unwrap().queued = true;
        let view = cx.weak_entity();
        window.on_next_frame(move |window, cx| {
            let _ = view.update(cx, |view, cx| {
                let Some(mut probe) = view.probe.take() else {
                    return;
                };
                probe.queued = false;
                if !probe.advance(view, window, cx) {
                    view.probe = Some(probe);
                }
            });
        });
    }
}
