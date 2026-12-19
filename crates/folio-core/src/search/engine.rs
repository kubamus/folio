//! Running a search: ranking, progressive results, and the choice between the
//! operating system's index, Folio's own index and a one-off folder scan.
//!
//! Where a query looks:
//! - **System index** (`Plan::native`): locations Windows Search or Spotlight
//!   covers. Folio asks the operating system and does not index them again.
//! - **Folio index** (`Plan::index`): configured locations the system does not
//!   cover.
//! - **Live scan** (`Plan::live`): a folder outside every configured location,
//!   and regular expressions or fuzzy matching in system-indexed locations
//!   (the system index cannot evaluate them). Read once for the search, kept
//!   only in memory, and bounded by [`LIVE_SCAN_ENTRIES`].
//!
//! Every hit is checked against the file system before it is shown, so a name
//! the current user can no longer list (permissions changed, volume gone) is
//! never displayed from a stale index. Hits from the system index follow the
//! same hidden-file and exclusion settings as Folio's own scans, and when the
//! system search fails the location is read directly instead.
//!
//! Content search reads files only through folders that are still plain
//! folders (not links, not online-only), because an index may be older than
//! the file system.

use std::{
    cmp::Ordering,
    collections::HashMap,
    fs, io,
    path::{Component, Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use folio_platform::NativeQuery;

use super::{
    content::{self, ContentMatcher, Snippet},
    index::{IndexStore, ScanOptions, Snapshot, entry_flags, modified_seconds},
    query::{EntryRef, MatchMode, ParsedQuery, QueryError, flags},
};

/// Most results kept and shown for one search.
pub const DEFAULT_LIMIT: usize = 500;
/// Entries read by a live scan before it gives up.
pub const LIVE_SCAN_ENTRIES: usize = 250_000;
/// The first results are shown at once; later ones are batched.
const FIRST_UPDATE_DELAY: Duration = Duration::from_millis(30);
const UPDATE_INTERVAL: Duration = Duration::from_millis(150);
/// How many extra candidates are verified so that dropped hits can be replaced.
const VERIFY_SLACK: usize = 2;
/// Entries examined between looks at the clock and the cancel flag.
const CHECK_EVERY: usize = 512;
/// A folder in the current folder's tree ranks higher.
const FAVORED_FOLDER_BONUS: i32 = 150;
/// Each folder level below the search root lowers the score a little.
const DEPTH_PENALTY: i32 = 3;
const MAX_DEPTH_PENALTY_LEVELS: usize = 30;
const CONTENT_BASE_SCORE: i32 = 100;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HitSource {
    FolioIndex,
    SystemIndex,
    LiveScan,
}

/// One search result.
#[derive(Clone, Debug)]
pub struct Hit {
    pub path: PathBuf,
    pub name: String,
    pub flags: u8,
    pub size: u64,
    /// Seconds since 1970-01-01 UTC.
    pub modified: i64,
    pub score: i32,
    /// Where the text was found, for content searches.
    pub snippet: Option<Snippet>,
    pub source: HitSource,
}

impl Hit {
    fn ranks_before(&self, other: &Self) -> Ordering {
        other
            .score
            .cmp(&self.score)
            .then_with(|| other.modified.cmp(&self.modified))
            .then_with(|| self.name.cmp(&other.name))
            .then_with(|| self.path.cmp(&other.path))
    }
}

/// A configured search location.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchLocation {
    pub path: PathBuf,
    /// The operating system's index covers this location.
    pub native: bool,
}

/// Where one search looks.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Plan {
    pub index: Vec<PathBuf>,
    pub native: Vec<PathBuf>,
    pub live: Vec<PathBuf>,
}

impl Plan {
    /// Decide where to look. `scope` restricts the search to one folder.
    /// `native_can_match` is false for queries the system index cannot
    /// evaluate (regular expressions, fuzzy matching).
    pub fn new(locations: &[SearchLocation], scope: Option<&Path>, native_can_match: bool) -> Self {
        let mut plan = Self::default();
        let mut place = |root: PathBuf, native: bool| {
            if native && native_can_match {
                plan.native.push(root);
            } else if native {
                plan.live.push(root);
            } else {
                plan.index.push(root);
            }
        };
        let Some(scope) = scope else {
            for location in locations {
                place(location.path.clone(), location.native);
            }
            return plan;
        };
        let inside = locations
            .iter()
            .find(|location| scope.starts_with(&location.path));
        if let Some(location) = inside {
            // An indexed location is searched through the index, restricted to
            // the folder by the caller; a native one by the system.
            place(scope.to_owned(), location.native);
            return plan;
        }
        let mut below_scope = false;
        for location in locations
            .iter()
            .filter(|location| location.path.starts_with(scope))
        {
            below_scope = true;
            place(location.path.clone(), location.native);
        }
        if !below_scope {
            plan.live.push(scope.to_owned());
        }
        plan
    }
}

/// What the user asked for.
#[derive(Clone, Debug)]
pub struct SearchRequest {
    pub text: String,
    pub mode: MatchMode,
    /// Also look inside files.
    pub content: bool,
    /// Rank results under this folder higher (the folder being browsed).
    pub favored: Option<PathBuf>,
    pub limit: usize,
    /// The current time in seconds since 1970, for relative dates.
    pub now: i64,
}

/// The results so far.
#[derive(Clone, Debug, Default)]
pub struct Update {
    pub hits: Vec<Hit>,
    /// What the search is doing now, for the status line.
    pub stage: String,
    pub finished: bool,
}

/// Things worth telling the user after a search.
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub notes: Vec<String>,
    pub examined: usize,
    pub content_files_read: usize,
}

#[derive(Debug)]
pub enum SearchError {
    Query(QueryError),
    Cancelled,
}

impl std::fmt::Display for SearchError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Query(error) => error.fmt(formatter),
            Self::Cancelled => formatter.write_str("The search was cancelled."),
        }
    }
}

impl std::error::Error for SearchError {}

/// Checks hits against the file system. Caches what it learns, because the
/// same folders and files come up in every update.
#[derive(Default)]
struct Verifier {
    folders: HashMap<PathBuf, bool>,
    items: HashMap<PathBuf, Option<ItemState>>,
    hidden_folders: HashMap<PathBuf, bool>,
    plain_folders: HashMap<PathBuf, bool>,
}

#[derive(Clone, Copy)]
struct ItemState {
    flags: u8,
    size: u64,
    modified: i64,
}

impl Verifier {
    /// The current state of `path`, or `None` when the current user cannot see
    /// it (it vanished, or its folder cannot be listed).
    fn check(&mut self, path: &Path) -> Option<ItemState> {
        if let Some(known) = self.items.get(path) {
            return *known;
        }
        let state = self.read(path);
        self.items.insert(path.to_owned(), state);
        state
    }

    /// Whether the folder at `path` is hidden by the platform's rules.
    fn is_hidden_folder(&mut self, path: &Path) -> bool {
        if let Some(&known) = self.hidden_folders.get(path) {
            return known;
        }
        let hidden = path.file_name().is_some_and(|name| {
            fs::symlink_metadata(path).is_ok_and(|metadata| {
                entry_flags(&name.to_string_lossy(), &metadata) & flags::HIDDEN != 0
            })
        });
        self.hidden_folders.insert(path.to_owned(), hidden);
        hidden
    }

    /// Whether `folder`, and every folder from the search root `roots` down to
    /// it, is a plain folder right now: not a link and not online-only. A
    /// listing may be older than the file system, so a folder that was
    /// replaced by a link since it was indexed must not be read through.
    fn is_plain_folder(&mut self, folder: &Path, roots: &[PathBuf]) -> bool {
        if let Some(&known) = self.plain_folders.get(folder) {
            return known;
        }
        let is_root = roots.iter().any(|root| root == folder);
        let plain = match fs::symlink_metadata(folder) {
            Ok(metadata) => {
                // A root may be a link the user chose; folders below it may not.
                (is_root || !folio_platform::is_redirect(&metadata))
                    && !folio_platform::is_placeholder(folder, &metadata)
                    && (is_root
                        || folder
                            .parent()
                            .is_some_and(|parent| self.is_plain_folder(parent, roots)))
            }
            Err(_) => false,
        };
        self.plain_folders.insert(folder.to_owned(), plain);
        plain
    }

    fn read(&mut self, path: &Path) -> Option<ItemState> {
        let parent = path.parent()?;
        let listable = *self
            .folders
            .entry(parent.to_owned())
            .or_insert_with(|| fs::read_dir(parent).is_ok());
        if !listable {
            return None;
        }
        let metadata = fs::symlink_metadata(path).ok()?;
        let name = path.file_name()?.to_string_lossy();
        Some(ItemState {
            flags: entry_flags(&name, &metadata),
            size: if metadata.is_dir() { 0 } else { metadata.len() },
            modified: modified_seconds(&metadata),
        })
    }
}

/// Matches found so far, merged across the places searched.
struct HitList {
    hits: Vec<Hit>,
    by_path: HashMap<String, usize>,
    limit: usize,
}

impl HitList {
    fn new(limit: usize) -> Self {
        Self {
            hits: Vec::new(),
            by_path: HashMap::new(),
            limit,
        }
    }

    fn key(path: &Path) -> String {
        path.to_string_lossy().to_lowercase()
    }

    /// Add a hit. A second hit for the same path keeps the better score and
    /// any content snippet.
    fn add(&mut self, hit: Hit) {
        let key = Self::key(&hit.path);
        match self.by_path.get(&key) {
            Some(&index) => {
                let existing = &mut self.hits[index];
                existing.score = existing.score.max(hit.score);
                if existing.snippet.is_none() {
                    existing.snippet = hit.snippet;
                }
            }
            None => {
                self.by_path.insert(key, self.hits.len());
                self.hits.push(hit);
            }
        }
        if self.hits.len() > self.limit * 4 {
            self.trim();
        }
    }

    fn trim(&mut self) {
        self.hits.sort_by(Hit::ranks_before);
        self.hits.truncate(self.limit * VERIFY_SLACK);
        self.by_path = self
            .hits
            .iter()
            .enumerate()
            .map(|(index, hit)| (Self::key(&hit.path), index))
            .collect();
    }

    /// The best hits that still exist, refreshed from the file system.
    fn verified_top(&mut self, verifier: &mut Verifier) -> Vec<Hit> {
        let mut ranked: Vec<&Hit> = self.hits.iter().collect();
        ranked.sort_by(|left, right| left.ranks_before(right));
        let mut verified = Vec::with_capacity(self.limit);
        for hit in ranked {
            if verified.len() == self.limit {
                break;
            }
            if let Some(state) = verifier.check(&hit.path) {
                let mut refreshed = hit.clone();
                refreshed.flags = state.flags;
                refreshed.size = state.size;
                refreshed.modified = state.modified;
                verified.push(refreshed);
            }
        }
        verified
    }
}

/// Throttles progressive updates: the first results at once, then batches.
struct Pace {
    started: Instant,
    last_update: Option<Instant>,
    sent_anything: bool,
}

impl Pace {
    fn new() -> Self {
        Self {
            started: Instant::now(),
            last_update: None,
            sent_anything: false,
        }
    }

    fn due(&self, have_hits: bool) -> bool {
        match self.last_update {
            None => have_hits && self.started.elapsed() >= FIRST_UPDATE_DELAY,
            Some(last) => last.elapsed() >= UPDATE_INTERVAL,
        }
    }

    fn sent(&mut self) {
        self.last_update = Some(Instant::now());
        self.sent_anything = true;
    }
}

/// Everything one search needs while it runs.
struct Run<'a> {
    request: &'a SearchRequest,
    /// The hidden-file and exclusion settings every location follows.
    options: &'a ScanOptions,
    query: ParsedQuery,
    cancelled: &'a (dyn Fn() -> bool + Sync),
    on_update: &'a mut dyn FnMut(Update),
    hits: HitList,
    verifier: Verifier,
    pace: Pace,
    outcome: Outcome,
    stage: String,
}

impl Run<'_> {
    fn check_cancelled(&self) -> Result<(), SearchError> {
        if (self.cancelled)() {
            Err(SearchError::Cancelled)
        } else {
            Ok(())
        }
    }

    fn set_stage(&mut self, stage: impl Into<String>) {
        self.stage = stage.into();
        self.send(false);
    }

    fn send(&mut self, finished: bool) {
        let hits = self.hits.verified_top(&mut self.verifier);
        (self.on_update)(Update {
            hits,
            stage: self.stage.clone(),
            finished,
        });
        self.pace.sent();
    }

    fn send_if_due(&mut self) {
        if self.pace.due(!self.hits.hits.is_empty()) {
            self.send(false);
        }
    }
}

/// Run `request` over `plan`. Results arrive through `on_update` as they are
/// found; the last update has `finished` set. Blocking: call it from a worker
/// thread.
pub fn run(
    request: &SearchRequest,
    plan: &Plan,
    store: &IndexStore,
    scan_options: &ScanOptions,
    cancelled: &(dyn Fn() -> bool + Sync),
    on_update: &mut dyn FnMut(Update),
) -> Result<Outcome, SearchError> {
    run_with_system_search(
        request,
        plan,
        store,
        scan_options,
        cancelled,
        on_update,
        &folio_platform::native_search,
    )
}

/// Asks the operating system's index about one folder. Replaced in tests.
type SystemSearch<'a> = &'a dyn Fn(&Path, &NativeQuery, &AtomicBool) -> io::Result<Vec<PathBuf>>;

fn run_with_system_search(
    request: &SearchRequest,
    plan: &Plan,
    store: &IndexStore,
    scan_options: &ScanOptions,
    cancelled: &(dyn Fn() -> bool + Sync),
    on_update: &mut dyn FnMut(Update),
    system_search: SystemSearch<'_>,
) -> Result<Outcome, SearchError> {
    let query =
        ParsedQuery::parse(&request.text, request.mode, request.now).map_err(SearchError::Query)?;
    let mut run = Run {
        request,
        options: scan_options,
        query,
        cancelled,
        on_update,
        hits: HitList::new(request.limit.max(1)),
        verifier: Verifier::default(),
        pace: Pace::new(),
        outcome: Outcome::default(),
        stage: String::new(),
    };
    if run.query.is_empty() {
        run.send(true);
        return Ok(run.outcome);
    }
    let needs_tags = !run.query.filters.tags.is_empty();
    if needs_tags && plan.native.is_empty() {
        run.outcome
            .notes
            .push("Tags are searched only in locations covered by the system search.".to_owned());
    }

    // A folder the index has not reached yet (first start, or just added) is
    // read directly instead of answering "nothing found".
    let plan = &plan_without_unindexed_roots(plan, store, &mut run.outcome.notes);
    if !needs_tags {
        search_folio_index(&mut run, plan, store)?;
    }
    let unanswered = search_system_index(&mut run, plan, system_search)?;
    if !needs_tags {
        // Locations the system search failed on are read directly.
        let mut live = plan.live.clone();
        live.extend(unanswered);
        search_live(&mut run, &live, scan_options)?;
    }
    run.check_cancelled()?;
    run.send(true);
    Ok(run.outcome)
}

/// `plan` with the index roots the store has no listing for moved to the
/// live-scan list.
fn plan_without_unindexed_roots(plan: &Plan, store: &IndexStore, notes: &mut Vec<String>) -> Plan {
    let mut adjusted = plan.clone();
    adjusted.index.clear();
    for root in &plan.index {
        let indexed = root.to_str().is_some_and(|path| store.get(path).is_some());
        if indexed {
            adjusted.index.push(root.clone());
        } else {
            notes.push(format!(
                "{} is not indexed yet, so it was read directly.",
                root.display()
            ));
            adjusted.live.push(root.clone());
        }
    }
    adjusted
}

/// Roots that apply to `listing_path`: the folder must lie below one of them.
fn within_roots(path: &str, roots: &[PathBuf]) -> bool {
    let path = Path::new(path);
    roots.iter().any(|root| path.starts_with(root))
}

/// Whether the settings exclude `folder`: its path is, or lies inside, an
/// excluded folder path, or a folder between its search root and it has an
/// excluded name. A listing may predate the current settings.
fn folder_is_excluded(folder: &str, roots: &[PathBuf], options: &ScanOptions) -> bool {
    if options.exclusions.excludes_folder(folder) {
        return true;
    }
    let path = Path::new(folder);
    roots
        .iter()
        .find_map(|root| path.strip_prefix(root).ok())
        .is_some_and(|below_root| {
            below_root.components().any(|part| {
                part.as_os_str()
                    .to_str()
                    .is_some_and(|name| options.exclusions.excludes_name(name))
            })
        })
}

fn search_folio_index(
    run: &mut Run<'_>,
    plan: &Plan,
    store: &IndexStore,
) -> Result<(), SearchError> {
    if plan.index.is_empty() {
        return Ok(());
    }
    run.set_stage("Searching the index…");
    let snapshot = store.snapshot();
    search_snapshot(run, &snapshot, &plan.index, HitSource::FolioIndex)
}

/// Match names (and, when asked, contents) in a snapshot of folder listings
/// restricted to `roots`.
fn search_snapshot(
    run: &mut Run<'_>,
    snapshot: &Snapshot,
    roots: &[PathBuf],
    source: HitSource,
) -> Result<(), SearchError> {
    let mut pool: Vec<Candidate> = Vec::new();
    let pool_limit = run.hits.limit * 4;
    let mut examined = 0usize;

    if run.query.has_text() || !run.query.filters.is_empty() {
        for (folder_index, folder) in snapshot.folders().iter().enumerate() {
            run.check_cancelled()?;
            if !within_roots(folder.path(), roots)
                || !run.query.folder_matches(folder.path())
                || folder_is_excluded(folder.path(), roots, run.options)
            {
                continue;
            }
            let bonus = folder_bonus(folder.path(), run.request.favored.as_deref(), roots);
            for (entry_index, entry) in folder.entries().iter().enumerate() {
                examined += 1;
                if examined.is_multiple_of(CHECK_EVERY) {
                    run.check_cancelled()?;
                    flush_pool(run, snapshot, &mut pool, source);
                    run.send_if_due();
                }
                let reference = EntryRef {
                    name: &entry.name,
                    flags: entry.flags,
                    size: entry.size,
                    modified: entry.modified,
                };
                if let Some(score) = run.query.score(&reference) {
                    // The listing may predate the current settings.
                    if !run.options.accepts_entry(&entry.name, entry.flags) {
                        continue;
                    }
                    pool.push(Candidate {
                        score: score + bonus,
                        modified: entry.modified,
                        folder: folder_index as u32,
                        entry: entry_index as u32,
                    });
                    if pool.len() > pool_limit {
                        trim_pool(&mut pool, run.hits.limit * VERIFY_SLACK);
                    }
                }
            }
        }
        flush_pool(run, snapshot, &mut pool, source);
        run.outcome.examined += examined;
        run.send_if_due();
    }

    if run.request.content {
        search_snapshot_content(run, snapshot, roots, source)?;
    }
    Ok(())
}

/// A matching entry in a snapshot, before its path is built.
struct Candidate {
    score: i32,
    modified: i64,
    folder: u32,
    entry: u32,
}

fn trim_pool(pool: &mut Vec<Candidate>, keep: usize) {
    if pool.len() > keep {
        pool.select_nth_unstable_by(keep, |left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| right.modified.cmp(&left.modified))
        });
        pool.truncate(keep);
    }
}

/// Turn the pool's candidates into hits and clear it.
fn flush_pool(
    run: &mut Run<'_>,
    snapshot: &Snapshot,
    pool: &mut Vec<Candidate>,
    source: HitSource,
) {
    trim_pool(pool, run.hits.limit * VERIFY_SLACK);
    for candidate in pool.drain(..) {
        let folder = &snapshot.folders()[candidate.folder as usize];
        let entry = &folder.entries()[candidate.entry as usize];
        run.hits.add(Hit {
            path: folder.path_of(entry),
            name: entry.name.to_string(),
            flags: entry.flags,
            size: entry.size,
            modified: entry.modified,
            score: candidate.score,
            snippet: None,
            source,
        });
    }
}

/// Rank results below the folder being browsed higher, and deeper ones lower.
fn folder_bonus(folder: &str, favored: Option<&Path>, roots: &[PathBuf]) -> i32 {
    let path = Path::new(folder);
    let mut bonus = 0;
    if favored.is_some_and(|favored| path.starts_with(favored)) {
        bonus += FAVORED_FOLDER_BONUS;
    }
    let depth = roots
        .iter()
        .filter(|root| path.starts_with(root))
        .map(|root| path.components().count() - root.components().count())
        .min()
        .unwrap_or(0);
    bonus - depth.min(MAX_DEPTH_PENALTY_LEVELS) as i32 * DEPTH_PENALTY
}

fn search_snapshot_content(
    run: &mut Run<'_>,
    snapshot: &Snapshot,
    roots: &[PathBuf],
    source: HitSource,
) -> Result<(), SearchError> {
    // Fuzzy matching has no meaning inside text: look for the words instead.
    let content_query = if run.query.mode() == MatchMode::Fuzzy {
        ParsedQuery::parse(&run.request.text, MatchMode::Contains, run.request.now)
            .map_err(SearchError::Query)?
    } else {
        run.query.clone()
    };
    let Some(matcher) = ContentMatcher::from_query(&content_query) else {
        return Ok(());
    };
    run.set_stage("Searching file contents…");
    let options = run.options;
    // The index may be older than the settings and the file system: skip what
    // the settings now exclude, and folders that are no longer plain folders.
    let candidates = content::candidates(
        snapshot,
        &content_query,
        &mut |folder| {
            within_roots(folder, roots)
                && !folder_is_excluded(folder, roots, options)
                && run.verifier.is_plain_folder(Path::new(folder), roots)
        },
        &|entry| options.accepts_entry(&entry.name, entry.flags),
    );
    let favored = run.request.favored.clone();
    let cancelled = run.cancelled;
    // Each hit is merged and shown as soon as its file has been read, so the
    // first results do not wait for the last file. The hit list stays bounded
    // by the result limit.
    let summary = content::search_content(&candidates, &matcher, &|| cancelled(), &mut |hit| {
        let Some(state) = run.verifier.check(&hit.path) else {
            return;
        };
        let favored_bonus = favored
            .as_deref()
            .filter(|favored| hit.path.starts_with(favored))
            .map_or(0, |_| FAVORED_FOLDER_BONUS);
        let occurrences = i32::try_from(hit.found.occurrences).unwrap_or(0);
        run.hits.add(Hit {
            name: file_name(&hit.path),
            flags: state.flags,
            size: state.size,
            modified: state.modified,
            score: CONTENT_BASE_SCORE + occurrences + favored_bonus,
            snippet: Some(hit.found.snippet),
            source,
            path: hit.path,
        });
        run.send_if_due();
    })
    .map_err(|_| SearchError::Cancelled)?;
    run.outcome.content_files_read += summary.files_read;
    if summary.unreadable > 0 {
        run.outcome.notes.push(format!(
            "Skipped {} that could not be read.",
            count_files(summary.unreadable)
        ));
    }
    if summary.online_only > 0 {
        run.outcome.notes.push(format!(
            "Skipped {} that are online-only: contents are never downloaded for searching.",
            count_files(summary.online_only)
        ));
    }
    run.send_if_due();
    Ok(())
}

fn count_files(count: usize) -> String {
    if count == 1 {
        "1 file".to_owned()
    } else {
        format!("{count} files")
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// Ask the system search about every native location. Returns the locations
/// it could not answer for, which the caller reads directly.
fn search_system_index(
    run: &mut Run<'_>,
    plan: &Plan,
    system_search: SystemSearch<'_>,
) -> Result<Vec<PathBuf>, SearchError> {
    let mut unanswered = Vec::new();
    for root in &plan.native {
        run.check_cancelled()?;
        // The native providers limit rows before Folio applies metadata
        // filters. With no search term, that would filter an arbitrary
        // prefix of the location and silently miss later matches.
        if run.query.content_terms().is_empty() && run.query.filters.tags.is_empty() {
            unanswered.push(root.clone());
            continue;
        }
        run.set_stage(format!(
            "Asking the system search about {}…",
            root.display()
        ));
        let stop = AtomicBool::new(false);
        let tag = run.query.filters.tags.first().cloned();
        let terms = run.query.content_terms().to_vec();
        let mut asks = vec![false];
        if run.request.content && !terms.is_empty() {
            asks.push(true);
        }
        for content_search in asks {
            let native_query = NativeQuery {
                terms: terms.clone(),
                content: content_search,
                tag: tag.clone(),
                limit: run.hits.limit * VERIFY_SLACK,
            };
            // The platform call blocks; poll the cancel flag from a helper so
            // a cancelled search does not wait for the system service.
            let paths = std::thread::scope(|scope| {
                let watcher = scope.spawn(|| {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        if (run.cancelled)() {
                            stop.store(true, std::sync::atomic::Ordering::Relaxed);
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                });
                let result = system_search(root, &native_query, &stop);
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                let _ = watcher.join();
                result
            });
            run.check_cancelled()?;
            match paths {
                Ok(paths) => add_native_hits(run, root, paths, content_search),
                Err(error) => {
                    // Names found so far stay; the rest is read directly.
                    if tag.is_some() {
                        run.outcome.notes.push(format!(
                            "The system search could not search {}: {error}. Tags are searched only by the system search, so this location was skipped.",
                            root.display()
                        ));
                    } else {
                        run.outcome.notes.push(format!(
                            "The system search could not search {}: {error}. It was read directly instead.",
                            root.display()
                        ));
                        unanswered.push(root.clone());
                    }
                    break;
                }
            }
            // Reset for the next ask.
            stop.store(false, std::sync::atomic::Ordering::Relaxed);
            run.send_if_due();
        }
    }
    Ok(unanswered)
}

/// Whether a path reported by the system search for `root` may be shown,
/// judged by its name alone: it lies below `root`, and neither it nor any
/// folder between `root` and it is excluded by name, and no excluded folder
/// path contains it (the folders above `root` count too).
fn native_path_allowed(root: &Path, path: &Path, options: &ScanOptions) -> bool {
    let Some(below_root) = components_below(root, path) else {
        return false;
    };
    if below_root.is_empty() {
        return false;
    }
    let inside_excluded_folder = path.parent().is_some_and(|parent| {
        options
            .exclusions
            .excludes_folder(&parent.to_string_lossy())
    });
    !inside_excluded_folder
        && below_root.iter().all(|component| match component {
            Component::Normal(name) => name
                .to_str()
                .is_some_and(|name| !options.exclusions.excludes_name(name)),
            // `..`, `.` or a drive in the middle of a path is never legitimate.
            _ => false,
        })
}

/// The components of `path` after `root`, or `None` when `path` is not below
/// `root`. File names compare without regard to case on Windows and macOS,
/// where the system search may report a different spelling of the same path.
fn components_below<'a>(root: &Path, path: &'a Path) -> Option<Vec<Component<'a>>> {
    let mut parts = path.components();
    for expected in root.components() {
        let actual = parts.next()?;
        let same = actual == expected
            || (cfg!(any(windows, target_os = "macos"))
                && actual.as_os_str().to_string_lossy().to_lowercase()
                    == expected.as_os_str().to_string_lossy().to_lowercase());
        if !same {
            return None;
        }
    }
    Some(parts.collect())
}

fn add_native_hits(run: &mut Run<'_>, root: &Path, paths: Vec<PathBuf>, content_search: bool) {
    run.outcome.examined += paths.len();
    for path in paths {
        // Boundaries first: nothing outside the search root or inside an
        // excluded folder is looked at on the file system.
        if !native_path_allowed(root, &path, run.options) {
            continue;
        }
        let Some(state) = run.verifier.check(&path) else {
            continue;
        };
        if !run.options.include_hidden && native_path_is_hidden(run, root, &path, state.flags) {
            continue;
        }
        if state.flags & flags::FOLDER != 0
            && run
                .options
                .exclusions
                .excludes_folder(&path.to_string_lossy())
        {
            continue;
        }
        let name = file_name(&path);
        let reference = EntryRef {
            name: &name,
            flags: state.flags,
            size: state.size,
            modified: state.modified,
        };
        if !run.query.filters.accepts(&reference)
            || !path
                .parent()
                .is_some_and(|parent| run.query.folder_matches(&parent.to_string_lossy()))
        {
            continue;
        }
        // A name search is checked again here: the system may match loosely.
        let score = if content_search {
            Some(CONTENT_BASE_SCORE)
        } else {
            run.query.name_score(&name)
        };
        let Some(score) = score else { continue };
        let favored_bonus = run
            .request
            .favored
            .as_deref()
            .filter(|favored| path.starts_with(favored))
            .map_or(0, |_| FAVORED_FOLDER_BONUS);
        run.hits.add(Hit {
            name,
            flags: state.flags,
            size: state.size,
            modified: state.modified,
            score: score + favored_bonus,
            snippet: None,
            source: HitSource::SystemIndex,
            path,
        });
    }
}

/// Whether the item, or a folder between `root` and it, is hidden.
fn native_path_is_hidden(run: &mut Run<'_>, root: &Path, path: &Path, item_flags: u8) -> bool {
    if item_flags & flags::HIDDEN != 0 {
        return true;
    }
    let Some(below_root) = components_below(root, path) else {
        return true;
    };
    // Rebuild each folder's path from `root`, so the case the user
    // configured is used on the file system.
    let mut folder = root.to_owned();
    for component in below_root.iter().take(below_root.len().saturating_sub(1)) {
        folder.push(component.as_os_str());
        if run.verifier.is_hidden_folder(&folder) {
            return true;
        }
    }
    false
}

fn search_live(
    run: &mut Run<'_>,
    roots: &[PathBuf],
    scan_options: &ScanOptions,
) -> Result<(), SearchError> {
    for root in roots {
        run.check_cancelled()?;
        run.set_stage(format!("Reading {} directly…", root.display()));
        let temporary = IndexStore::new();
        let mut options = scan_options.clone();
        options.max_entries = LIVE_SCAN_ENTRIES;
        let cancelled = run.cancelled;
        let summary =
            match temporary.scan_tree(root, &options, &|| cancelled(), &|| {}, &mut |_| {}) {
                Ok(summary) => summary,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    return Err(SearchError::Cancelled);
                }
                Err(error) => {
                    run.outcome
                        .notes
                        .push(format!("{} could not be read: {error}", root.display()));
                    continue;
                }
            };
        if summary.truncated {
            run.outcome.notes.push(format!(
                "{} is large: only the first {LIVE_SCAN_ENTRIES} items were searched. Add it to the search locations to index all of it.",
                root.display()
            ));
        }
        let snapshot = temporary.snapshot();
        search_snapshot(
            run,
            &snapshot,
            std::slice::from_ref(root),
            HitSource::LiveScan,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn request(text: &str) -> SearchRequest {
        SearchRequest {
            text: text.to_owned(),
            mode: MatchMode::Contains,
            content: false,
            favored: None,
            limit: 50,
            now: 1_800_000_000,
        }
    }

    fn search(
        request: &SearchRequest,
        plan: &Plan,
        store: &IndexStore,
    ) -> (Vec<Hit>, Outcome, Vec<Update>) {
        search_following(request, plan, store, &ScanOptions::default())
    }

    fn search_following(
        request: &SearchRequest,
        plan: &Plan,
        store: &IndexStore,
        options: &ScanOptions,
    ) -> (Vec<Hit>, Outcome, Vec<Update>) {
        let mut updates = Vec::new();
        let outcome = run(request, plan, store, options, &|| false, &mut |update| {
            updates.push(update)
        })
        .unwrap();
        let hits = updates.last().map(|update| update.hits.clone()).unwrap();
        (hits, outcome, updates)
    }

    fn indexed(root: &Path) -> (IndexStore, Plan) {
        indexed_with(root, &ScanOptions::default())
    }

    fn indexed_with(root: &Path, options: &ScanOptions) -> (IndexStore, Plan) {
        let store = IndexStore::new();
        store
            .scan_tree(root, options, &|| false, &|| {}, &mut |_| {})
            .unwrap();
        (
            store,
            Plan {
                index: vec![root.to_owned()],
                ..Plan::default()
            },
        )
    }

    fn names(hits: &[Hit]) -> Vec<&str> {
        hits.iter().map(|hit| hit.name.as_str()).collect()
    }

    #[test]
    fn name_results_are_ranked_and_the_last_update_is_finished() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("report.txt"), "x").unwrap();
        fs::write(root.path().join("annual report 2025.txt"), "x").unwrap();
        fs::create_dir(root.path().join("deep")).unwrap();
        fs::write(root.path().join("deep").join("report.md"), "x").unwrap();
        fs::write(root.path().join("other.txt"), "x").unwrap();
        let (store, plan) = indexed(root.path());
        let (hits, _, updates) = search(&request("report"), &plan, &store);
        assert_eq!(
            names(&hits),
            ["report.txt", "report.md", "annual report 2025.txt"]
        );
        assert!(updates.last().unwrap().finished);
        assert!(
            updates[..updates.len() - 1]
                .iter()
                .all(|update| !update.finished)
        );
    }

    #[test]
    fn a_location_the_index_has_not_reached_is_read_directly_and_says_so() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("report.txt"), "x").unwrap();
        let plan = Plan {
            index: vec![root.path().to_owned()],
            ..Plan::default()
        };
        let (hits, outcome, _) = search(&request("report"), &plan, &IndexStore::new());
        assert_eq!(names(&hits), ["report.txt"]);
        assert_eq!(hits[0].source, HitSource::LiveScan);
        assert!(
            outcome
                .notes
                .iter()
                .any(|note| note.contains("not indexed yet"))
        );
    }

    #[test]
    fn the_folder_being_browsed_ranks_its_matches_first() {
        let root = tempdir().unwrap();
        for folder in ["a", "b"] {
            fs::create_dir(root.path().join(folder)).unwrap();
            fs::write(root.path().join(folder).join("notes.txt"), "x").unwrap();
        }
        let (store, plan) = indexed(root.path());
        let mut ask = request("notes");
        ask.favored = Some(root.path().join("b"));
        let (hits, _, _) = search(&ask, &plan, &store);
        assert!(hits[0].path.starts_with(root.path().join("b")));
    }

    #[test]
    fn filters_alone_search_and_deleted_files_are_never_shown() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("big.bin"), vec![0u8; 5000]).unwrap();
        fs::write(root.path().join("small.bin"), b"x").unwrap();
        fs::write(root.path().join("gone.bin"), vec![0u8; 6000]).unwrap();
        let (store, plan) = indexed(root.path());
        fs::remove_file(root.path().join("gone.bin")).unwrap();
        let (hits, _, _) = search(&request("min:1kb"), &plan, &store);
        assert_eq!(names(&hits), ["big.bin"]);
    }

    #[test]
    fn hits_are_refreshed_from_the_file_system() {
        let root = tempdir().unwrap();
        let file = root.path().join("log.txt");
        fs::write(&file, "x").unwrap();
        let (store, plan) = indexed(root.path());
        fs::write(&file, vec![b'x'; 4096]).unwrap();
        let (hits, _, _) = search(&request("log"), &plan, &store);
        assert_eq!(hits[0].size, 4096);
    }

    #[test]
    fn mistakes_in_the_query_are_reported_not_searched() {
        let store = IndexStore::new();
        let mut ask = request("(unclosed");
        ask.mode = MatchMode::Regex;
        let error = run(
            &ask,
            &Plan::default(),
            &store,
            &ScanOptions::default(),
            &|| false,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(
            error,
            SearchError::Query(QueryError::InvalidRegex(_))
        ));
    }

    #[test]
    fn cancelling_stops_the_search() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("a.txt"), "x").unwrap();
        let (store, plan) = indexed(root.path());
        let error = run(
            &request("a"),
            &plan,
            &store,
            &ScanOptions::default(),
            &|| true,
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(error, SearchError::Cancelled));
    }

    #[test]
    fn content_search_finds_text_and_merges_with_name_matches() {
        let root = tempdir().unwrap();
        fs::write(
            root.path().join("minutes.txt"),
            "We discussed the zeppelin budget.",
        )
        .unwrap();
        fs::write(root.path().join("zeppelin.png"), "not text").unwrap();
        fs::write(root.path().join("unrelated.txt"), "nothing here").unwrap();
        let (store, plan) = indexed(root.path());
        let mut ask = request("zeppelin");
        ask.content = true;
        let (hits, outcome, _) = search(&ask, &plan, &store);
        let found = names(&hits);
        assert!(found.contains(&"minutes.txt") && found.contains(&"zeppelin.png"));
        assert!(!found.contains(&"unrelated.txt"));
        let minutes = hits.iter().find(|hit| hit.name == "minutes.txt").unwrap();
        assert!(minutes.snippet.as_ref().unwrap().text.contains("zeppelin"));
        assert!(outcome.content_files_read >= 2);
    }

    #[test]
    fn regular_expressions_and_fuzzy_matching_work_over_a_live_scan() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("invoice-2025-03.pdf"), "x").unwrap();
        fs::write(root.path().join("invoice-final.pdf"), "x").unwrap();
        let locations = [SearchLocation {
            path: root.path().to_owned(),
            native: true,
        }];
        let plan = Plan::new(&locations, None, false);
        assert_eq!(plan.live, [root.path().to_owned()]);
        let store = IndexStore::new();
        let mut ask = request(r"invoice-\d{4}-\d\d");
        ask.mode = MatchMode::Regex;
        let (hits, _, _) = search(&ask, &plan, &store);
        assert_eq!(names(&hits), ["invoice-2025-03.pdf"]);
        ask.text = "ivfnl".to_owned();
        ask.mode = MatchMode::Fuzzy;
        let (hits, _, _) = search(&ask, &plan, &store);
        assert_eq!(names(&hits), ["invoice-final.pdf"]);
        assert_eq!(store.entry_count(), 0, "a live scan is never kept");
    }

    #[test]
    fn the_plan_follows_where_each_location_is_covered() {
        let locations = [
            SearchLocation {
                path: PathBuf::from("/home/me"),
                native: true,
            },
            SearchLocation {
                path: PathBuf::from("/mnt/data"),
                native: false,
            },
        ];
        let everything = Plan::new(&locations, None, true);
        assert_eq!(everything.native, [PathBuf::from("/home/me")]);
        assert_eq!(everything.index, [PathBuf::from("/mnt/data")]);
        let inside = Plan::new(&locations, Some(Path::new("/mnt/data/photos")), true);
        assert_eq!(inside.index, [PathBuf::from("/mnt/data/photos")]);
        assert!(inside.native.is_empty() && inside.live.is_empty());
        let outside = Plan::new(&locations, Some(Path::new("/elsewhere")), true);
        assert_eq!(outside.live, [PathBuf::from("/elsewhere")]);
        let parent = Plan::new(&locations, Some(Path::new("/")), true);
        assert_eq!(parent.native.len() + parent.index.len(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_became_unreadable_leaks_no_names() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempdir().unwrap();
        let secret = root.path().join("secret");
        fs::create_dir(&secret).unwrap();
        fs::write(secret.join("passwords.txt"), "x").unwrap();
        let (store, plan) = indexed(root.path());
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
        let (hits, _, _) = search(&request("passwords"), &plan, &store);
        fs::set_permissions(&secret, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(hits.is_empty());
    }

    #[test]
    fn a_vanished_folder_leaks_no_names() {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("old")).unwrap();
        fs::write(root.path().join("old").join("secret-plan.txt"), "x").unwrap();
        let (store, plan) = indexed(root.path());
        fs::remove_dir_all(root.path().join("old")).unwrap();
        let (hits, _, _) = search(&request("secret-plan"), &plan, &store);
        assert!(hits.is_empty());
    }

    // --- System search results -------------------------------------------

    use crate::search::test_support::{hide, replace_folder_with_link};
    use std::sync::Mutex;

    fn search_with_system(
        request: &SearchRequest,
        plan: &Plan,
        options: &ScanOptions,
        system: SystemSearch<'_>,
    ) -> (Vec<Hit>, Outcome) {
        let mut updates = Vec::new();
        let outcome = run_with_system_search(
            request,
            plan,
            &IndexStore::new(),
            options,
            &|| false,
            &mut |update| updates.push(update),
            system,
        )
        .unwrap();
        (updates.pop().unwrap().hits, outcome)
    }

    fn native_plan(root: &Path) -> Plan {
        Plan {
            native: vec![root.to_owned()],
            ..Plan::default()
        }
    }

    #[test]
    fn system_results_outside_the_root_or_in_excluded_or_hidden_folders_are_dropped() {
        let root = tempdir().unwrap();
        let outside = tempdir().unwrap();
        for folder in ["node_modules", "ignored-by-path", ".private", "visible"] {
            fs::create_dir(root.path().join(folder)).unwrap();
            fs::write(root.path().join(folder).join("report.txt"), "x").unwrap();
        }
        hide(&root.path().join(".private"));
        fs::write(root.path().join("report.txt"), "x").unwrap();
        fs::write(outside.path().join("report.txt"), "x").unwrap();
        let reported = vec![
            root.path().join("report.txt"),
            root.path().join("visible").join("report.txt"),
            root.path().join("node_modules").join("report.txt"),
            root.path().join("ignored-by-path").join("report.txt"),
            root.path().join(".private").join("report.txt"),
            root.path().join("visible").join("..").join("report.txt"),
            outside.path().join("report.txt"),
        ];
        let system = |_: &Path, _: &NativeQuery, _: &AtomicBool| Ok(reported.clone());
        let mut options = ScanOptions {
            exclusions: crate::search::index::Exclusions::parse(&[
                "node_modules".into(),
                root.path()
                    .join("ignored-by-path")
                    .to_string_lossy()
                    .into_owned(),
            ]),
            ..ScanOptions::default()
        };
        let (hits, _) = search_with_system(
            &request("report"),
            &native_plan(root.path()),
            &options,
            &system,
        );
        let mut found: Vec<PathBuf> = hits.into_iter().map(|hit| hit.path).collect();
        found.sort();
        let mut expected = vec![
            root.path().join("report.txt"),
            root.path().join("visible").join("report.txt"),
        ];
        expected.sort();
        assert_eq!(found, expected);

        // Hidden folders are shown again when the setting says so.
        options.include_hidden = true;
        let (hits, _) = search_with_system(
            &request("report"),
            &native_plan(root.path()),
            &options,
            &system,
        );
        assert!(
            hits.iter()
                .any(|hit| hit.path.starts_with(root.path().join(".private")))
        );
    }

    #[test]
    fn a_search_inside_an_excluded_folder_finds_nothing_from_the_system() {
        let root = tempdir().unwrap();
        let excluded = root.path().join("archive");
        fs::create_dir(&excluded).unwrap();
        fs::write(excluded.join("report.txt"), "x").unwrap();
        let options = ScanOptions {
            exclusions: crate::search::index::Exclusions::parse(&[excluded
                .to_string_lossy()
                .into_owned()]),
            ..ScanOptions::default()
        };
        let reported = vec![excluded.join("report.txt")];
        let (hits, _) = search_with_system(
            &request("report"),
            &native_plan(&excluded),
            &options,
            &|_, _, _| Ok(reported.clone()),
        );
        assert!(hits.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn system_results_match_the_root_without_regard_to_case_on_windows() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("report.txt"), "x").unwrap();
        let shouting = PathBuf::from(root.path().to_string_lossy().to_uppercase());
        let reported = vec![shouting.join("REPORT.TXT")];
        let (hits, _) = search_with_system(
            &request("report"),
            &native_plan(root.path()),
            &ScanOptions::default(),
            &|_, _, _| Ok(reported.clone()),
        );
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn every_word_is_sent_to_the_system_search_separately() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("annual plan.txt"), "x").unwrap();
        fs::write(root.path().join("plan for the annual review.txt"), "x").unwrap();
        let asked = Mutex::new(Vec::new());
        let reported = vec![
            root.path().join("annual plan.txt"),
            root.path().join("plan for the annual review.txt"),
        ];
        let (hits, _) = search_with_system(
            &request("annual plan"),
            &native_plan(root.path()),
            &ScanOptions::default(),
            &|_, query, _| {
                asked.lock().unwrap().push(query.clone());
                Ok(reported.clone())
            },
        );
        assert_eq!(asked.lock().unwrap()[0].terms, ["annual", "plan"]);
        assert_eq!(hits.len(), 2, "both words may appear anywhere in the name");
    }

    #[test]
    fn metadata_only_queries_do_not_filter_a_truncated_native_listing() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("report.txt"), "x").unwrap();
        fs::write(root.path().join("photo.png"), "x").unwrap();
        let (hits, _) = search_with_system(
            &request("ext:txt"),
            &native_plan(root.path()),
            &ScanOptions::default(),
            &|_, _, _| panic!("the native query has no selective term"),
        );
        assert_eq!(names(&hits), ["report.txt"]);
    }

    #[test]
    fn a_failing_system_search_falls_back_to_reading_the_folder() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("report.txt"), "x").unwrap();
        let (hits, outcome) = search_with_system(
            &request("report"),
            &native_plan(root.path()),
            &ScanOptions::default(),
            &|_, _, _| Err(io::Error::other("The search service is off")),
        );
        assert_eq!(names(&hits), ["report.txt"]);
        assert_eq!(hits[0].source, HitSource::LiveScan);
        assert!(
            outcome
                .notes
                .iter()
                .any(|note| note.contains("could not search") && note.contains("read directly"))
        );
    }

    // --- Content search ----------------------------------------------------

    #[test]
    fn content_is_never_read_through_a_folder_that_became_a_link() {
        let root = tempdir().unwrap();
        let elsewhere = tempdir().unwrap();
        fs::create_dir(root.path().join("docs")).unwrap();
        fs::write(root.path().join("docs").join("a.txt"), "needle").unwrap();
        fs::write(root.path().join("kept.txt"), "needle").unwrap();
        fs::write(elsewhere.path().join("a.txt"), "needle").unwrap();
        let (store, plan) = indexed(root.path());
        replace_folder_with_link(&root.path().join("docs"), elsewhere.path());
        let mut ask = request("needle");
        ask.content = true;
        let (hits, _, _) = search(&ask, &plan, &store);
        assert_eq!(names(&hits), ["kept.txt"]);
    }

    #[cfg(windows)]
    #[test]
    fn content_is_never_read_in_a_folder_that_became_online_only() {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("cloud")).unwrap();
        fs::write(root.path().join("cloud").join("a.txt"), "needle").unwrap();
        let (store, plan) = indexed(root.path());
        crate::search::test_support::make_online_only(&root.path().join("cloud"));
        let mut ask = request("needle");
        ask.content = true;
        let (hits, _, _) = search(&ask, &plan, &store);
        assert!(hits.is_empty(), "{:?}", names(&hits));
    }

    #[test]
    fn content_results_stay_bounded_and_ranked_when_many_files_match() {
        let root = tempdir().unwrap();
        for index in 0..300 {
            let repeats = " needle".repeat(index % 7 + 1);
            fs::write(root.path().join(format!("f{index}.txt")), repeats).unwrap();
        }
        let (store, plan) = indexed(root.path());
        let mut ask = request("needle");
        ask.content = true;
        ask.limit = 20;
        let (hits, outcome, updates) = search(&ask, &plan, &store);
        assert_eq!(hits.len(), 20);
        assert_eq!(outcome.content_files_read, 300);
        assert!(hits.windows(2).all(|pair| pair[0].score >= pair[1].score));
        assert!(updates.iter().all(|update| update.hits.len() <= 20));
    }

    #[test]
    fn cancelling_during_the_content_phase_stops_the_search() {
        let root = tempdir().unwrap();
        for index in 0..400 {
            fs::write(root.path().join(format!("f{index}.txt")), "needle").unwrap();
        }
        let (store, plan) = indexed(root.path());
        let mut ask = request("needle");
        ask.content = true;
        let in_content_phase = std::sync::atomic::AtomicBool::new(false);
        let error = run(
            &ask,
            &plan,
            &store,
            &ScanOptions::default(),
            &|| in_content_phase.load(std::sync::atomic::Ordering::Relaxed),
            &mut |update| {
                if update.stage.contains("contents") {
                    in_content_phase.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            },
        )
        .unwrap_err();
        assert!(matches!(error, SearchError::Cancelled));
    }

    // --- Settings ----------------------------------------------------------

    #[test]
    fn an_index_older_than_the_settings_never_shows_hidden_or_excluded_names() {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("node_modules")).unwrap();
        fs::write(root.path().join("node_modules").join("report.js"), "x").unwrap();
        fs::write(root.path().join(".report-hidden"), "x").unwrap();
        hide(&root.path().join(".report-hidden"));
        fs::write(root.path().join("report.txt"), "x").unwrap();
        let (store, plan) = indexed_with(
            root.path(),
            &ScanOptions {
                include_hidden: true,
                ..ScanOptions::default()
            },
        );
        assert!(store.entry_count() >= 3);
        let current_settings = ScanOptions {
            exclusions: crate::search::index::Exclusions::parse(&["node_modules".into()]),
            include_hidden: false,
            max_entries: 0,
        };
        let (hits, _, _) = search_following(&request("report"), &plan, &store, &current_settings);
        assert_eq!(names(&hits), ["report.txt"]);
    }
}
