//! The filename index that keeps searching fast: one per application, shared
//! by every window.
//!
//! What it does, in order:
//! 1. Works out, for each configured location, whether the operating system's
//!    own search (Windows Search, Spotlight) covers it. Covered locations are
//!    left to the system, so nothing is indexed twice.
//! 2. Loads the index saved by the previous run so searching works at once.
//! 3. Reconciles it with the file system: only folders whose modification
//!    time changed are read again.
//! 4. Watches the indexed locations and updates the folders that change,
//!    reconciling again now and then to catch events the system missed.
//!
//! All file system work runs on background threads at low priority (it pauses
//! between folders). Without a state folder (tests, the benchmark) nothing is
//! scanned automatically, so a run never indexes the real home folder.
//!
//! Changing the settings or rebuilding starts a new run. The previous run
//! stops at its next folder, but a step it was already executing may still be
//! running. Every step that changes the index or its saved file therefore
//! takes the service's turn lock and looks at its run's cancel flag first, so
//! a stopped run can never write after the new run has started. Rebuilding
//! also swaps in a new, empty index at once, so a stale one is never searched.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use folio_core::search::{
    IndexStore, Plan, ScanOptions, SearchLocation,
    index::{Exclusions, reconcile},
};
use folio_platform::NativeCoverage;
use gpui_kit::*;
use notify::{RecursiveMode, Watcher};

use crate::app_state::AppState;

/// How often watched folders with pending changes are read again.
const CHANGE_INTERVAL: Duration = Duration::from_secs(2);
/// Folders re-read per interval. More are carried over to the next one.
const FOLDERS_PER_INTERVAL: usize = 200;
/// Beyond this many changed folders at once, reconcile everything instead.
const MAX_PENDING_FOLDERS: usize = 4096;
/// Catches events the system never delivered (volume unplugged, app closed,
/// watcher overflow).
const RECONCILE_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// The saved index is written at most this often while changes keep coming.
const SAVE_INTERVAL: Duration = Duration::from_secs(60);
const STATUS_INTERVAL: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Phase {
    /// Indexing is turned off in the settings.
    Off,
    /// No state folder, so nothing is scanned or saved (tests, benchmarks).
    MemoryOnly,
    Starting,
    Scanning,
    Ready,
    Paused,
}

#[derive(Clone, Debug)]
pub(crate) struct IndexStatus {
    pub phase: Phase,
    pub folders: usize,
    pub entries: usize,
    pub updated: Option<SystemTime>,
    /// Locations Folio indexes itself.
    pub indexed: Vec<PathBuf>,
    /// Locations covered by the operating system's search.
    pub system: Vec<PathBuf>,
    /// Things the user should know: a search service that is off, a location
    /// that could not be read, an index that reached its limit.
    pub notes: Vec<String>,
}

impl Default for IndexStatus {
    fn default() -> Self {
        Self {
            phase: Phase::MemoryOnly,
            folders: 0,
            entries: 0,
            updated: None,
            indexed: Vec::new(),
            system: Vec::new(),
            notes: Vec::new(),
        }
    }
}

impl IndexStatus {
    /// One line for the settings page and the search panel.
    pub(crate) fn summary(&self) -> String {
        match self.phase {
            Phase::Off => "Indexing is off.".into(),
            Phase::MemoryOnly => "Indexing needs a settings folder and is not running.".into(),
            Phase::Starting => "Preparing the index…".into(),
            Phase::Scanning => format!(
                "Indexing… {} folders, {} items so far.",
                self.folders, self.entries
            ),
            Phase::Ready => format!("{} items in {} folders.", self.entries, self.folders),
            Phase::Paused => format!(
                "Paused. {} items in {} folders.",
                self.entries, self.folders
            ),
        }
    }
}

/// What a search needs from the service.
#[derive(Clone)]
pub(crate) struct SearchContext {
    pub store: Arc<IndexStore>,
    pub locations: Vec<SearchLocation>,
    pub options: ScanOptions,
}

pub(crate) struct SearchService {
    store: Arc<IndexStore>,
    status: IndexStatus,
    paused: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    /// Held by each background step that changes the index or its saved file.
    turn: Arc<Mutex<()>>,
    task: Option<Task<()>>,
}

/// Wait for the previous run's last step to finish. Blocks: only call it on a
/// background thread.
fn take_turn(turn: &Mutex<()>) -> MutexGuard<'_, ()> {
    turn.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Everything one maintenance run works from, copied when it starts.
struct Maintenance {
    store: Arc<IndexStore>,
    folder: PathBuf,
    roots: Vec<PathBuf>,
    use_system: bool,
    options: ScanOptions,
    paused: Arc<AtomicBool>,
    cancelled: Arc<AtomicBool>,
    turn: Arc<Mutex<()>>,
    /// Delete the saved index and start from nothing.
    discard_saved: bool,
}

impl Global for SearchService {}

impl SearchService {
    fn ensure(cx: &mut App) {
        if !cx.has_global::<Self>() {
            cx.set_global(Self {
                store: Arc::new(IndexStore::new()),
                status: IndexStatus::default(),
                paused: Arc::new(AtomicBool::new(false)),
                cancelled: Arc::new(AtomicBool::new(false)),
                turn: Arc::new(Mutex::new(())),
                task: None,
            });
        }
    }

    pub(crate) fn status(cx: &App) -> IndexStatus {
        cx.try_global::<Self>()
            .map(|service| service.status.clone())
            .unwrap_or_default()
    }

    fn update_status(cx: &mut App, change: impl FnOnce(&mut IndexStatus)) {
        if cx.has_global::<Self>() {
            change(&mut cx.global_mut::<Self>().status);
            cx.refresh_windows();
        }
    }

    /// The index and locations for one search.
    pub(crate) fn context(cx: &App) -> SearchContext {
        let settings = AppState::get(cx)
            .map(|state| state.settings.search.clone())
            .unwrap_or_default();
        let home = dirs::home_dir();
        let service = cx.try_global::<Self>();
        let system = service.map(|service| service.status.system.clone());
        let locations = settings
            .effective_locations(home.as_deref())
            .into_iter()
            .map(|path| SearchLocation {
                native: settings.use_system_search
                    && system.as_ref().is_some_and(|roots| roots.contains(&path)),
                path,
            })
            .collect();
        SearchContext {
            store: service.map_or_else(|| Arc::new(IndexStore::new()), |s| s.store.clone()),
            locations,
            options: scan_options(&settings),
        }
    }

    /// Start (or restart) background maintenance from the current settings.
    /// Call after any change to the search settings and once at startup.
    pub(crate) fn configure(cx: &mut App) {
        Self::restart(false, cx);
    }

    fn restart(discard_saved: bool, cx: &mut App) {
        Self::ensure(cx);
        let settings = AppState::get(cx)
            .map(|state| state.settings.search.clone())
            .unwrap_or_default();
        let folder = AppState::folder(cx);
        let service = cx.global_mut::<Self>();
        // Stop the previous run, including a scan already in progress.
        service.cancelled.store(true, Ordering::Relaxed);
        service.task = None;
        service.cancelled = Arc::new(AtomicBool::new(false));
        let Some(folder) = folder else {
            service.status = IndexStatus::default();
            cx.refresh_windows();
            return;
        };
        if discard_saved || !settings.indexing {
            // Searches see an empty index at once. The old one is freed (and
            // possibly still being worked on by the stopped run) elsewhere.
            let old = std::mem::replace(&mut service.store, Arc::new(IndexStore::new()));
            cx.background_spawn(async move { drop(old) }).detach();
        }
        let service = cx.global_mut::<Self>();
        let mut next = IndexStatus {
            phase: Phase::Starting,
            ..IndexStatus::default()
        };
        if !settings.indexing {
            next.phase = Phase::Off;
            service.status = next;
            cx.refresh_windows();
            return;
        }
        service.status = next;
        let maintenance = Maintenance {
            store: service.store.clone(),
            folder,
            roots: settings.effective_locations(dirs::home_dir().as_deref()),
            use_system: settings.use_system_search,
            options: scan_options(&settings),
            paused: service.paused.clone(),
            cancelled: service.cancelled.clone(),
            turn: service.turn.clone(),
            discard_saved,
        };
        let task = cx.spawn(async move |cx| maintain(cx, maintenance).await);
        cx.global_mut::<Self>().task = Some(task);
        cx.refresh_windows();
    }

    pub(crate) fn set_paused(paused: bool, cx: &mut App) {
        if let Some(service) = cx.try_global::<Self>() {
            service.paused.store(paused, Ordering::Relaxed);
        }
        Self::update_status(cx, |status| {
            if paused && status.phase != Phase::Off && status.phase != Phase::MemoryOnly {
                status.phase = Phase::Paused;
            } else if !paused && status.phase == Phase::Paused {
                status.phase = Phase::Ready;
            }
        });
    }

    pub(crate) fn is_paused(cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_some_and(|service| service.paused.load(Ordering::Relaxed))
    }

    /// Forget everything and index again from scratch.
    pub(crate) fn rebuild(cx: &mut App) {
        Self::set_paused(false, cx);
        // The new run deletes the saved copy before anything is loaded, or the
        // next start would load it back.
        Self::restart(true, cx);
    }
}

fn scan_options(settings: &folio_core::search::SearchSettings) -> ScanOptions {
    ScanOptions {
        exclusions: Exclusions::parse(&settings.exclusions),
        include_hidden: settings.include_hidden,
        max_entries: 0,
    }
}

/// Keeps a file system watcher alive and collects the folders that changed.
struct Watching {
    changed: Arc<Mutex<HashSet<PathBuf>>>,
    overflow: Arc<AtomicBool>,
    _watchers: Vec<WatcherGuard>,
}

/// A watcher can join a native thread when dropped. Retire it on the pool.
struct WatcherGuard {
    handle: Option<notify::RecommendedWatcher>,
    executor: BackgroundExecutor,
}

impl Drop for WatcherGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            self.executor.spawn(async move { drop(handle) }).detach();
        }
    }
}

fn start_watching(
    roots: &[PathBuf],
    exclusions: &Exclusions,
    executor: &BackgroundExecutor,
) -> Watching {
    let changed = Arc::new(Mutex::new(HashSet::new()));
    let overflow = Arc::new(AtomicBool::new(false));
    let mut watchers = Vec::new();
    for root in roots {
        let sink = changed.clone();
        let overflowed = overflow.clone();
        let exclusions = exclusions.clone();
        let created = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else {
                overflowed.store(true, Ordering::Relaxed);
                return;
            };
            if matches!(event.kind, notify::EventKind::Access(_)) {
                return;
            }
            let Ok(mut pending) = sink.lock() else { return };
            for path in event.paths {
                // Changes inside folders the index skips are not its business.
                let skipped = path.components().any(|part| {
                    part.as_os_str()
                        .to_str()
                        .is_some_and(|name| exclusions.excludes_name(name))
                });
                if skipped {
                    continue;
                }
                if let Some(parent) = path.parent() {
                    pending.insert(parent.to_owned());
                }
                // A folder that was created, renamed or removed changes its
                // own listing too.
                if matches!(
                    event.kind,
                    notify::EventKind::Create(_) | notify::EventKind::Remove(_)
                ) {
                    pending.insert(path);
                }
            }
            if pending.len() > MAX_PENDING_FOLDERS {
                overflowed.store(true, Ordering::Relaxed);
                pending.clear();
            }
        });
        if let Ok(mut watcher) = created
            && watcher.watch(root, RecursiveMode::Recursive).is_ok()
        {
            watchers.push(WatcherGuard {
                handle: Some(watcher),
                executor: executor.clone(),
            });
        }
    }
    Watching {
        changed,
        overflow,
        _watchers: watchers,
    }
}

/// Slows a background scan down so it never competes with the user's work.
fn throttle() -> impl Fn() {
    let counter = AtomicUsize::new(0);
    move || {
        if counter.fetch_add(1, Ordering::Relaxed) % 32 == 31 {
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

async fn maintain(cx: &mut AsyncApp, job: Maintenance) {
    let Maintenance {
        store,
        folder,
        roots,
        use_system,
        options,
        paused,
        cancelled,
        turn,
        discard_saved,
    } = job;

    // 1. Which locations does the operating system already index?
    let probe = cx.background_spawn(async move {
        let mut indexed = Vec::new();
        let mut system = Vec::new();
        let mut notes = Vec::new();
        for root in roots {
            if !use_system {
                indexed.push(root);
                continue;
            }
            match folio_platform::native_coverage(&root) {
                NativeCoverage::Indexed => system.push(root),
                NativeCoverage::NotIndexed => indexed.push(root),
                NativeCoverage::Unavailable(reason) => {
                    notes.push(format!(
                        "{reason}. Folio indexes {} itself.",
                        root.display()
                    ));
                    indexed.push(root);
                }
            }
        }
        (indexed, system, notes)
    });
    let (indexed, system, notes) = probe.await;
    if cancelled.load(Ordering::Relaxed) {
        return;
    }
    {
        let (indexed, system) = (indexed.clone(), system.clone());
        cx.update(|cx| {
            SearchService::update_status(cx, |status| {
                status.indexed = indexed;
                status.system = system;
                status.notes = notes;
            })
        });
    }

    // 2. Start from the index in memory, or else from the one saved by the
    // previous run, and make it match the current settings. Reading the saved
    // file, pruning and registering the watchers all take time proportional
    // to the index, so none of it runs on the interface thread.
    let ready = {
        let (store, folder, indexed) = (store.clone(), folder.clone(), indexed.clone());
        let (options, turn, cancelled) = (options.clone(), turn.clone(), cancelled.clone());
        cx.background_spawn(async move {
            let _turn = take_turn(&turn);
            if cancelled.load(Ordering::Relaxed) {
                return false;
            }
            if discard_saved {
                let _ = std::fs::remove_file(folder.join(folio_core::search::INDEX_FILE_NAME));
            } else if store.folder_count() == 0
                && let Ok(saved) = IndexStore::load(&folder, &indexed)
            {
                // Only into an empty index: what is in memory is newer.
                store.replace_with(saved);
            }
            store.retain_roots(&indexed);
            store.conform_to(&options);
            true
        })
    };
    if !ready.await || cancelled.load(Ordering::Relaxed) {
        return;
    }
    publish_counts(cx, &store, Phase::Scanning, false);

    // 3. Catch up with what changed while Folio was not watching. Watching
    // starts first, so that nothing that changes during the catch-up is lost.
    let watching = {
        let (roots, exclusions) = (indexed.clone(), options.exclusions.clone());
        let executor = cx.background_executor().clone();
        cx.background_spawn(async move { start_watching(&roots, &exclusions, &executor) })
            .await
    };
    let mut next_reconcile = std::time::Instant::now();
    let mut last_save = std::time::Instant::now();
    let mut unsaved = true;
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return;
        }
        if paused.load(Ordering::Relaxed) {
            cx.background_executor().timer(CHANGE_INTERVAL).await;
            continue;
        }
        let full_pass = std::time::Instant::now() >= next_reconcile
            || watching.overflow.swap(false, Ordering::Relaxed);
        let batch: Vec<PathBuf> = if full_pass {
            Vec::new()
        } else {
            let Ok(mut pending) = watching.changed.lock() else {
                return;
            };
            let take: Vec<PathBuf> = pending.iter().take(FOLDERS_PER_INTERVAL).cloned().collect();
            for path in &take {
                pending.remove(path);
            }
            take
        };
        if full_pass || !batch.is_empty() {
            if full_pass {
                publish_counts(cx, &store, Phase::Scanning, false);
            }
            let ticker = full_pass.then(|| {
                let store = store.clone();
                cx.spawn(async move |cx| {
                    loop {
                        cx.background_executor().timer(STATUS_INTERVAL).await;
                        publish_counts(cx, &store, Phase::Scanning, false);
                    }
                })
            });
            let work = {
                let store = store.clone();
                let options = options.clone();
                let roots = indexed.clone();
                let cancelled = cancelled.clone();
                let turn = turn.clone();
                cx.background_spawn(async move {
                    let _turn = take_turn(&turn);
                    let stop = || cancelled.load(Ordering::Relaxed);
                    if stop() {
                        return Ok(false);
                    }
                    let pause = throttle();
                    if full_pass {
                        reconcile(&store, &roots, &options, &stop, &pause).map(|_| true)
                    } else {
                        let mut changed = false;
                        for folder in batch {
                            // Only folders already in the index are updated;
                            // a new folder is found through its parent.
                            if store.get(&folder.to_string_lossy()).is_some() {
                                changed |= store
                                    .update_directory(&folder, &options, &stop)
                                    .unwrap_or(false);
                            }
                        }
                        Ok(changed)
                    }
                })
            };
            let outcome = work.await;
            drop(ticker);
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            if full_pass {
                next_reconcile = std::time::Instant::now() + RECONCILE_INTERVAL;
            }
            unsaved |= outcome.unwrap_or(false);
            publish_counts(cx, &store, Phase::Ready, unsaved);
        }
        if unsaved && last_save.elapsed() >= SAVE_INTERVAL || (unsaved && full_pass) {
            let (store, folder, roots) = (store.clone(), folder.clone(), indexed.clone());
            let (turn, cancelled) = (turn.clone(), cancelled.clone());
            let saved = cx
                .background_spawn(async move {
                    let _turn = take_turn(&turn);
                    // A stopped run must not rewrite what the new run removed.
                    !cancelled.load(Ordering::Relaxed) && store.save(&folder, &roots).is_ok()
                })
                .await;
            unsaved = !saved;
            last_save = std::time::Instant::now();
        }
        cx.background_executor().timer(CHANGE_INTERVAL).await;
    }
}

fn publish_counts(cx: &mut AsyncApp, store: &Arc<IndexStore>, phase: Phase, _unsaved: bool) {
    let (folders, entries) = (store.folder_count(), store.entry_count());
    cx.update(|cx| {
        SearchService::update_status(cx, |status| {
            if status.phase != Phase::Paused {
                status.phase = phase;
            }
            status.folders = folders;
            status.entries = entries;
            if phase == Phase::Ready {
                status.updated = Some(SystemTime::now());
            }
        })
    });
}

/// Where a query should look, given the service's view of the locations.
pub(crate) fn plan_for(
    context: &SearchContext,
    scope: Option<&Path>,
    native_can_match: bool,
) -> Plan {
    Plan::new(&context.locations, scope, native_can_match)
}
