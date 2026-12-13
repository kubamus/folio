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
            watcher.watch(&path, RecursiveMode::NonRecursive)?;
            notify::Result::Ok(Watch {
                handle: Some(watcher),
                executor,
            })
        });
        cx.spawn(async move |this, cx| {
            let Ok(_watch) = work.await else {
                let _ = this.update(cx, |this, cx| {
                    this.notice =
                        Some("Live updates unavailable. Refresh to check for changes.".into());
                    cx.notify();
                });
                return;
            };
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(400))
                    .await;
                if !dirty.swap(false, Ordering::Relaxed) {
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
