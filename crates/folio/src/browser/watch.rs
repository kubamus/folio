use super::Browser;
use gpui_kit::*;
use notify::{RecursiveMode, Watcher};
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// Polling interval for network folders, in 400 ms ticks (about 3 seconds).
const NETWORK_CHECK_TICKS: u32 = 8;

// A watcher can join a native thread on drop. Retire it on the worker pool.
struct Watch {
    handle: Option<notify::RecommendedWatcher>,
    executor: BackgroundExecutor,
}

impl Drop for Watch {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            self.executor.spawn(async move { drop(handle) }).detach();
        }
    }
}

impl Browser {
    pub(super) fn watch_folder(&self, path: PathBuf, cx: &mut Context<Self>) -> Task<()> {
        // A filesystem notification may arrive on an arbitrary OS thread,
        // including after window teardown. Only the GPUI task touches the view.
        let dirty = Arc::new(AtomicBool::new(false));
        let signal = dirty.clone();
        let executor = cx.background_executor().clone();
        let watched = path.clone();
        let work = cx.background_spawn(async move {
            let mut watcher =
                notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    if !matches!(
                        event,
                        Ok(notify::Event {
                            kind: notify::EventKind::Access(_),
                            ..
                        })
                    ) {
                        signal.store(true, Ordering::Relaxed);
                    }
                })?;
            watcher.watch(&watched, RecursiveMode::NonRecursive)?;
            notify::Result::Ok(Watch {
                handle: Some(watcher),
                executor,
            })
        });
        // Network file systems often deliver no change events for other
        // people's edits, so they are checked often instead of rarely.
        let watched_path = path.clone();
        let on_network =
            cx.background_spawn(async move { folio_platform::is_network_path(&watched_path) });
        cx.spawn(async move |this, cx| {
            let watch = work.await.ok();
            let check_interval = if on_network.await {
                NETWORK_CHECK_TICKS
            } else if watch.is_some() {
                75
            } else {
                10
            };
            let initial = path.clone();
            let mut last_change = cx
                .background_spawn(async move {
                    std::fs::metadata(initial)
                        .and_then(|info| info.modified())
                        .ok()
                })
                .await;
            let mut ticks = 0;
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                let mut changed = dirty.swap(false, Ordering::Relaxed);
                ticks += 1;
                // Reconcile missed events, including volumes without a native
                // watcher. Stat the directory, never the entire tree, at idle.
                if ticks >= check_interval || changed {
                    ticks = 0;
                    let location = path.clone();
                    let current = cx
                        .background_spawn(async move {
                            std::fs::metadata(location)
                                .and_then(|info| info.modified())
                                .ok()
                        })
                        .await;
                    changed |= last_change != current;
                    last_change = current;
                }
                if !changed {
                    continue;
                }
                if this
                    .update(cx, |this, cx| {
                        if this.commands.editing.is_some() || this.commands.is_confirming() {
                            dirty.store(true, Ordering::Relaxed);
                        } else if !this.is_busy() && !this.recursive {
                            this.refresh(cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
    }
}
