//! The filename index for locations the operating system's own search does
//! not cover.
//!
//! The index is a cache of directory listings, one record per folder. It only
//! ever stores what the current user could list when the folder was read:
//! names, kind, size and modification time. It never opens a file, so
//! building it cannot download an online-only item. Below a location it never
//! enters a link or an online-only folder, even one that replaced a real
//! folder after it was indexed. A folder that cannot be listed any more is
//! removed.
//!
//! The listings remember the hidden-file and exclusion settings they were
//! built with (a [`ScanStamp`]). [`IndexStore::conform_to`] makes them match
//! the current settings: tighter settings prune the listings, looser ones
//! discard them so that the next scan reads everything again, even when no
//! folder's modification time changed.
//!
//! Keeping it current:
//! - [`IndexStore::update_directory`] re-reads one folder (a change event);
//! - [`reconcile`] compares each folder's modification time with the stored
//!   one and re-reads only those that differ, which catches events the
//!   operating system missed (the app was closed, the volume was
//!   disconnected, the watcher overflowed).
//!
//! Records are shared immutably (`Arc`), so a search works on a snapshot
//! while a scan replaces folders.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};

use super::query::flags;

/// The most entries kept. Scanning stops beyond this and reports it.
pub const MAX_INDEXED_ENTRIES: usize = 2_000_000;
/// File name of the saved index inside the settings folder.
pub const INDEX_FILE_NAME: &str = "search-index.txt";
const INDEX_HEADER: &str = "FOLIO-INDEX\t1";
/// A saved index larger than this is ignored and rebuilt.
const MAX_INDEX_FILE_BYTES: u64 = 768 * 1024 * 1024;
/// Longest line accepted when loading, so a damaged file cannot allocate
/// without limit.
const MAX_LINE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IndexedEntry {
    pub name: Box<str>,
    pub flags: u8,
    pub size: u64,
    /// Seconds since 1970-01-01 UTC.
    pub modified: i64,
}

impl IndexedEntry {
    /// Whether the folder should be entered when scanning below it.
    fn is_traversable(&self) -> bool {
        self.flags & flags::FOLDER != 0 && self.flags & (flags::LINK | flags::ONLINE_ONLY) == 0
    }
}

/// The contents of one folder at the time it was read.
#[derive(Debug, Eq, PartialEq)]
pub struct DirListing {
    path: Box<str>,
    /// The folder's own modification time in milliseconds since 1970.
    modified_ms: i64,
    entries: Box<[IndexedEntry]>,
    /// Items left out because their names are not valid Unicode.
    skipped_names: u32,
}

impl DirListing {
    pub fn path(&self) -> &str {
        &self.path
    }

    pub fn entries(&self) -> &[IndexedEntry] {
        &self.entries
    }

    pub fn modified_ms(&self) -> i64 {
        self.modified_ms
    }

    pub fn skipped_names(&self) -> u32 {
        self.skipped_names
    }

    /// The full path of `entry` in this folder.
    pub fn path_of(&self, entry: &IndexedEntry) -> PathBuf {
        Path::new(&*self.path).join(&*entry.name)
    }

    fn subfolders(&self) -> impl Iterator<Item = String> + '_ {
        self.entries
            .iter()
            .filter(|entry| entry.is_traversable())
            .map(|entry| self.path_of(entry).to_string_lossy().into_owned())
    }
}

/// Name patterns and folders left out of the index.
#[derive(Clone, Debug, Default)]
pub struct Exclusions {
    names: Vec<NamePattern>,
    folders: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum NamePattern {
    Exact(String),
    Prefix(String),
    Suffix(String),
}

/// Folder names that are never useful search results.
pub const DEFAULT_EXCLUSIONS: &[&str] = &[
    "$RECYCLE.BIN",
    "System Volume Information",
    ".Trash",
    ".Trashes",
    ".Spotlight-V100",
    ".fseventsd",
    "node_modules",
    ".git",
];

impl Exclusions {
    /// Each entry is a file or folder name (`node_modules`), a name pattern
    /// with one `*` at the start or the end (`*.tmp`, `cache*`), or an
    /// absolute folder path. Names are compared without regard to case.
    pub fn parse(entries: &[String]) -> Self {
        let mut result = Self::default();
        for entry in entries {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            if entry.contains(['/', '\\']) {
                result.folders.push(normalize_folder(entry));
            } else if let Some(suffix) = entry.strip_prefix('*') {
                result
                    .names
                    .push(NamePattern::Suffix(suffix.to_lowercase()));
            } else if let Some(prefix) = entry.strip_suffix('*') {
                result
                    .names
                    .push(NamePattern::Prefix(prefix.to_lowercase()));
            } else {
                result.names.push(NamePattern::Exact(entry.to_lowercase()));
            }
        }
        result
    }

    pub fn excludes_name(&self, name: &str) -> bool {
        if self.names.is_empty() {
            return false;
        }
        if name.is_ascii() {
            // The common case, without allocating a lowercase copy. The
            // patterns are already lowercase.
            let name = name.as_bytes();
            return self.names.iter().any(|pattern| match pattern {
                NamePattern::Exact(text) => name.eq_ignore_ascii_case(text.as_bytes()),
                NamePattern::Prefix(text) => {
                    name.len() >= text.len()
                        && name[..text.len()].eq_ignore_ascii_case(text.as_bytes())
                }
                NamePattern::Suffix(text) => {
                    name.len() >= text.len()
                        && name[name.len() - text.len()..].eq_ignore_ascii_case(text.as_bytes())
                }
            });
        }
        let lower = name.to_lowercase();
        self.names.iter().any(|pattern| match pattern {
            NamePattern::Exact(text) => lower == *text,
            NamePattern::Prefix(text) => lower.starts_with(text.as_str()),
            NamePattern::Suffix(text) => lower.ends_with(text.as_str()),
        })
    }

    pub fn excludes_folder(&self, path: &str) -> bool {
        if self.folders.is_empty() {
            return false;
        }
        let normalized = normalize_folder(path);
        self.folders.iter().any(|folder| {
            normalized == *folder
                || normalized
                    .strip_prefix(folder.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }
}

fn normalize_folder(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

/// How to read folders.
#[derive(Clone, Debug, Default)]
pub struct ScanOptions {
    pub exclusions: Exclusions,
    pub include_hidden: bool,
    /// Stop after this many entries; 0 means [`MAX_INDEXED_ENTRIES`].
    pub max_entries: usize,
}

impl ScanOptions {
    fn entry_limit(&self) -> usize {
        if self.max_entries == 0 {
            MAX_INDEXED_ENTRIES
        } else {
            self.max_entries.min(MAX_INDEXED_ENTRIES)
        }
    }

    /// Whether an item with this name and [`flags`] belongs in a listing.
    /// Folder paths are checked separately by [`Exclusions::excludes_folder`].
    pub fn accepts_entry(&self, name: &str, item_flags: u8) -> bool {
        (item_flags & flags::HIDDEN == 0 || self.include_hidden)
            && !self.exclusions.excludes_name(name)
    }

    /// The settings that shape what a listing contains.
    pub fn stamp(&self) -> ScanStamp {
        let mut exclusions: Vec<String> = self
            .exclusions
            .names
            .iter()
            .map(|pattern| match pattern {
                NamePattern::Exact(text) => text.clone(),
                NamePattern::Prefix(text) => format!("{text}*"),
                NamePattern::Suffix(text) => format!("*{text}"),
            })
            // A folder path always contains a separator, a name never does.
            .chain(self.exclusions.folders.iter().cloned())
            .collect();
        exclusions.sort();
        exclusions.dedup();
        ScanStamp {
            include_hidden: self.include_hidden,
            exclusions,
        }
    }
}

/// The hidden-file and exclusion settings a set of listings was built with.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ScanStamp {
    include_hidden: bool,
    /// Canonical exclusion entries, sorted.
    exclusions: Vec<String>,
}

impl ScanStamp {
    /// Whether listings built with `older` may lack items that this stamp
    /// shows. Such listings cannot be repaired by pruning: they must be read
    /// again.
    fn shows_more_than(&self, older: &Self) -> bool {
        (self.include_hidden && !older.include_hidden)
            || older
                .exclusions
                .iter()
                .any(|entry| !self.exclusions.contains(entry))
    }
}

fn millis(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

/// The [`flags`] describing an item. Reads no file content: a placeholder is
/// recognized from its attributes alone.
pub fn entry_flags(name: &str, metadata: &fs::Metadata) -> u8 {
    let mut result = 0u8;
    if metadata.is_dir() {
        result |= flags::FOLDER;
    }
    if folio_platform::is_redirect(metadata) {
        result |= flags::LINK;
    }
    if hidden(name, metadata) {
        result |= flags::HIDDEN;
    }
    if metadata.permissions().readonly() {
        result |= flags::READONLY;
    }
    if folio_platform::is_placeholder(Path::new(name), metadata) {
        result |= flags::ONLINE_ONLY;
    }
    result
}

/// Modification time in seconds since 1970, as stored in entries.
pub fn modified_seconds(metadata: &fs::Metadata) -> i64 {
    metadata.modified().map_or(0, |time| millis(time) / 1000)
}

/// Read one folder into a listing. Opens no file. `path` is the top of a
/// scan, so it may itself be a link the user chose; it must not be
/// online-only.
pub fn scan_directory(path: &Path, options: &ScanOptions) -> io::Result<DirListing> {
    scan_folder(path, options, true)
}

/// Look at `path` without opening anything and refuse to enter it unless it
/// is a plain folder. A link is refused unless `allow_link` (the top of a
/// scan, chosen by the user); an online-only folder is always refused.
/// Returns the folder's own metadata.
fn check_enterable(path: &Path, allow_link: bool) -> io::Result<fs::Metadata> {
    let mut metadata = fs::symlink_metadata(path)?;
    if folio_platform::is_redirect(&metadata) {
        if !allow_link {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "The folder is now a link and is not entered",
            ));
        }
        metadata = fs::metadata(path)?;
    }
    if folio_platform::is_placeholder(path, &metadata) {
        return Err(io::Error::other(crate::cloud::OnlineOnlyError::for_path(
            path,
        )));
    }
    if !metadata.is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Not a folder"));
    }
    Ok(metadata)
}

fn scan_folder(path: &Path, options: &ScanOptions, allow_link: bool) -> io::Result<DirListing> {
    let own_time = check_enterable(path, allow_link)?
        .modified()
        .map_or(0, millis);
    let mut entries = Vec::new();
    let mut skipped_names = 0u32;
    for record in fs::read_dir(path)? {
        let Ok(record) = record else { continue };
        let Ok(name) = record.file_name().into_string() else {
            skipped_names = skipped_names.saturating_add(1);
            continue;
        };
        let Ok(metadata) = record.metadata() else {
            continue;
        };
        let item_flags = entry_flags(&name, &metadata);
        if !options.accepts_entry(&name, item_flags) {
            continue;
        }
        if item_flags & flags::FOLDER != 0
            && options
                .exclusions
                .excludes_folder(&path.join(&name).to_string_lossy())
        {
            continue;
        }
        entries.push(IndexedEntry {
            name: name.into_boxed_str(),
            flags: item_flags,
            size: if metadata.is_dir() { 0 } else { metadata.len() },
            modified: modified_seconds(&metadata),
        });
    }
    Ok(DirListing {
        path: path.to_string_lossy().into_owned().into_boxed_str(),
        modified_ms: own_time,
        entries: entries.into_boxed_slice(),
        skipped_names,
    })
}

#[cfg(windows)]
fn hidden(_name: &str, metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    metadata.file_attributes() & (HIDDEN | SYSTEM) != 0
}

#[cfg(target_os = "macos")]
fn hidden(name: &str, metadata: &fs::Metadata) -> bool {
    folio_platform::is_hidden_item(Path::new(name), metadata)
}

#[cfg(not(any(windows, target_os = "macos")))]
fn hidden(name: &str, _metadata: &fs::Metadata) -> bool {
    name.starts_with('.')
}

/// Counts reported by scans.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ScanSummary {
    pub folders: usize,
    pub entries: usize,
    /// Folders that could not be read (permissions, disconnected volumes).
    pub unreadable: usize,
    /// Folders re-read because they changed, during a reconcile.
    pub changed: usize,
    /// Scanning stopped at [`MAX_INDEXED_ENTRIES`].
    pub truncated: bool,
}

/// The folder listings.
#[derive(Default)]
pub struct IndexStore {
    inner: RwLock<Inner>,
}

#[derive(Default)]
struct Inner {
    folders: HashMap<Box<str>, Arc<DirListing>>,
    entries: usize,
    /// The settings the listings were built with, once known.
    stamp: Option<ScanStamp>,
}

/// An immutable view of the index for one search.
#[derive(Clone, Default)]
pub struct Snapshot {
    folders: Vec<Arc<DirListing>>,
}

impl Snapshot {
    pub fn folders(&self) -> &[Arc<DirListing>] {
        &self.folders
    }

    pub fn entry_count(&self) -> usize {
        self.folders.iter().map(|folder| folder.entries.len()).sum()
    }
}

impl DirListing {
    /// Build a listing by hand, for tests and benchmarks.
    pub fn from_entries(path: &str, entries: Vec<IndexedEntry>) -> Self {
        Self {
            path: path.into(),
            modified_ms: 0,
            entries: entries.into_boxed_slice(),
            skipped_names: 0,
        }
    }
}

impl IndexStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Inner> {
        self.inner
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Inner> {
        self.inner
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn entry_count(&self) -> usize {
        self.read().entries
    }

    pub fn folder_count(&self) -> usize {
        self.read().folders.len()
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            folders: self.read().folders.values().cloned().collect(),
        }
    }

    pub fn get(&self, folder: &str) -> Option<Arc<DirListing>> {
        self.read().folders.get(folder).cloned()
    }

    /// Store `listing`, replacing the previous record of the same folder.
    pub fn insert(&self, listing: DirListing) {
        let mut inner = self.write();
        inner.entries += listing.entries.len();
        if let Some(previous) = inner
            .folders
            .insert(listing.path.clone(), Arc::new(listing))
        {
            inner.entries -= previous.entries.len();
        }
    }

    /// Remove `folder` and everything below it.
    pub fn remove_tree(&self, folder: &str) {
        Self::remove_tree_in(&mut self.write(), folder);
    }

    fn remove_tree_in(inner: &mut Inner, folder: &str) {
        let mut pending = vec![folder.to_owned()];
        while let Some(next) = pending.pop() {
            if let Some(removed) = inner.folders.remove(next.as_str()) {
                inner.entries -= removed.entries.len();
                pending.extend(removed.subfolders());
            }
        }
    }

    /// Drop every folder that is not at or below one of `roots`.
    pub fn retain_roots(&self, roots: &[PathBuf]) {
        let mut inner = self.write();
        let mut removed = 0usize;
        inner.folders.retain(|path, listing| {
            let keep = roots
                .iter()
                .any(|root| Path::new(&**path).starts_with(root));
            if !keep {
                removed += listing.entries.len();
            }
            keep
        });
        inner.entries -= removed;
    }

    /// Make the listings match `options`, which are the settings every
    /// following scan uses:
    /// - the same settings as the listings were built with: nothing to do;
    /// - settings that hide more (an exclusion added, hidden files turned
    ///   off): the listings are pruned;
    /// - settings that show more (an exclusion removed, hidden files turned
    ///   on) or an unknown origin: the listings are discarded, because the
    ///   items they never recorded cannot be found by comparing folder times.
    ///   The next scan reads every location again.
    pub fn conform_to(&self, options: &ScanOptions) {
        let wanted = options.stamp();
        let built_with = self.read().stamp.clone();
        match built_with {
            Some(built) if built == wanted => return,
            Some(built) if !wanted.shows_more_than(&built) => self.apply_options(options),
            None if self.entry_count() == 0 && self.folder_count() == 0 => {}
            _ => self.clear(),
        }
        self.write().stamp = Some(wanted);
    }

    /// Remove what `options` hide: hidden items (unless included), excluded
    /// names and folders, and every folder listing below a removed folder.
    /// The new listings are prepared without holding the lock, so searches
    /// and status reads are not blocked while a large index is pruned.
    pub fn apply_options(&self, options: &ScanOptions) {
        let snapshot = self.snapshot();
        let mut dropped_folders: Vec<String> = Vec::new();
        let mut rewritten: Vec<(Arc<DirListing>, Arc<DirListing>)> = Vec::new();
        for listing in snapshot.folders() {
            if options.exclusions.excludes_folder(&listing.path) {
                dropped_folders.push(listing.path.to_string());
                continue;
            }
            let keeps = |entry: &IndexedEntry| {
                options.accepts_entry(&entry.name, entry.flags)
                    && (entry.flags & flags::FOLDER == 0
                        || !options
                            .exclusions
                            .excludes_folder(&listing.path_of(entry).to_string_lossy()))
            };
            if listing.entries.iter().all(keeps) {
                continue;
            }
            let mut kept = Vec::with_capacity(listing.entries.len());
            for entry in listing.entries.iter() {
                if keeps(entry) {
                    kept.push(entry.clone());
                } else if entry.flags & flags::FOLDER != 0 {
                    dropped_folders.push(listing.path_of(entry).to_string_lossy().into_owned());
                }
            }
            let replacement = DirListing {
                path: listing.path.clone(),
                modified_ms: listing.modified_ms,
                entries: kept.into_boxed_slice(),
                skipped_names: listing.skipped_names,
            };
            rewritten.push((listing.clone(), Arc::new(replacement)));
        }
        let mut inner = self.write();
        for (old, new) in rewritten {
            // A listing replaced since the snapshot is newer than this one.
            let unchanged = inner
                .folders
                .get(&old.path)
                .is_some_and(|current| Arc::ptr_eq(current, &old));
            if unchanged {
                inner.folders.insert(new.path.clone(), new);
            }
        }
        for folder in dropped_folders {
            Self::remove_tree_in(&mut inner, &folder);
        }
        inner.entries = inner
            .folders
            .values()
            .map(|listing| listing.entries.len())
            .sum();
    }

    /// Take over everything `other` holds, leaving `other` empty. Used to
    /// publish a freshly loaded index without replacing the shared handle.
    pub fn replace_with(&self, other: Self) {
        let loaded = std::mem::take(&mut *other.write());
        *self.write() = loaded;
    }

    pub fn clear(&self) {
        *self.write() = Inner::default();
    }

    /// Read `root` and everything below it, replacing what the index held.
    /// `cancelled` is checked between folders. `pause` is called between
    /// folders so the caller can slow the scan. `progress` receives the
    /// running totals now and then. `root` may be a link the user chose;
    /// links and online-only folders below it are never entered.
    pub fn scan_tree(
        &self,
        root: &Path,
        options: &ScanOptions,
        cancelled: &dyn Fn() -> bool,
        pause: &dyn Fn(),
        progress: &mut dyn FnMut(&ScanSummary),
    ) -> io::Result<ScanSummary> {
        self.scan_tree_from(root, true, options, cancelled, pause, progress)
    }

    /// [`Self::scan_tree`], where `root` is a link only if `root_may_be_link`.
    fn scan_tree_from(
        &self,
        root: &Path,
        root_may_be_link: bool,
        options: &ScanOptions,
        cancelled: &dyn Fn() -> bool,
        pause: &dyn Fn(),
        progress: &mut dyn FnMut(&ScanSummary),
    ) -> io::Result<ScanSummary> {
        let mut summary = ScanSummary::default();
        let mut pending = vec![root.to_owned()];
        while let Some(folder) = pending.pop() {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if self.entry_count() >= options.entry_limit() {
                summary.truncated = true;
                break;
            }
            match scan_folder(&folder, options, root_may_be_link && folder == root) {
                Ok(listing) => {
                    summary.folders += 1;
                    summary.entries += listing.entries.len();
                    pending.extend(listing.subfolders().map(PathBuf::from));
                    self.insert(listing);
                }
                Err(error) => {
                    // Never keep a name the user can no longer list.
                    self.remove_tree(&folder.to_string_lossy());
                    if folder == root && error.kind() == io::ErrorKind::NotFound {
                        return Err(error);
                    }
                    summary.unreadable += 1;
                }
            }
            if summary.folders % 64 == 0 {
                progress(&summary);
            }
            pause();
        }
        progress(&summary);
        Ok(summary)
    }

    /// Whether `folder` is the top of a scan: its parent is not indexed, so
    /// the user chose it, rather than finding it while reading its parent.
    fn is_scan_top(&self, folder: &Path) -> bool {
        folder
            .parent()
            .is_none_or(|parent| self.get(&parent.to_string_lossy()).is_none())
    }

    /// Read `folder` again after a change. Folders that appeared are scanned,
    /// folders that vanished are dropped, and a folder that cannot be listed
    /// any more (or became a link or an online-only folder) is removed from
    /// the index. Returns whether anything changed.
    pub fn update_directory(
        &self,
        folder: &Path,
        options: &ScanOptions,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<bool> {
        self.update_directory_from(folder, self.is_scan_top(folder), options, cancelled)
    }

    fn update_directory_from(
        &self,
        folder: &Path,
        may_be_link: bool,
        options: &ScanOptions,
        cancelled: &dyn Fn() -> bool,
    ) -> io::Result<bool> {
        let key = folder.to_string_lossy().into_owned();
        let previous = self.get(&key);
        let listing = match scan_folder(folder, options, may_be_link) {
            Ok(listing) => listing,
            Err(_) => {
                self.remove_tree(&key);
                return Ok(previous.is_some());
            }
        };
        let old_subfolders: HashSet<String> = previous
            .as_ref()
            .map(|old| old.subfolders().collect())
            .unwrap_or_default();
        let new_subfolders: HashSet<String> = listing.subfolders().collect();
        let changed = previous
            .as_ref()
            .is_none_or(|old| old.entries != listing.entries);
        self.insert(listing);
        for gone in old_subfolders.difference(&new_subfolders) {
            self.remove_tree(gone);
        }
        for added in new_subfolders.difference(&old_subfolders) {
            // Found in the listing just read, so not a user's choice: a link
            // that replaced it since is refused.
            self.scan_tree_from(
                Path::new(added),
                false,
                options,
                cancelled,
                &|| {},
                &mut |_| {},
            )?;
        }
        Ok(changed)
    }

    /// Save the index so the next start can search at once.
    pub fn save(&self, folder: &Path, roots: &[PathBuf]) -> io::Result<()> {
        let snapshot = self.snapshot();
        let stamp = self.read().stamp.clone();
        crate::store::write_atomic_with(folder, INDEX_FILE_NAME, |file| {
            writeln!(file, "{INDEX_HEADER}")?;
            if let Some(stamp) = &stamp {
                writeln!(file, "O\t{}", u8::from(stamp.include_hidden))?;
                for entry in &stamp.exclusions {
                    writeln!(file, "X\t{}", escape(entry))?;
                }
            }
            for root in roots {
                writeln!(file, "R\t{}", escape(&root.to_string_lossy()))?;
            }
            for listing in &snapshot.folders {
                writeln!(
                    file,
                    "D\t{}\t{}",
                    listing.modified_ms,
                    escape(&listing.path)
                )?;
                for entry in listing.entries.iter() {
                    writeln!(
                        file,
                        "F\t{}\t{}\t{}\t{}",
                        entry.flags,
                        entry.size,
                        entry.modified,
                        escape(&entry.name)
                    )?;
                }
            }
            Ok(())
        })
    }

    /// Load a saved index. Folders outside `roots` are dropped. Any problem
    /// (a missing, oversized or damaged file, a folder path that is not
    /// absolute or climbs with `..`, an entry name that is not one plain
    /// name) is an error: the index is only a cache, so the caller scans
    /// again.
    pub fn load(folder: &Path, roots: &[PathBuf]) -> io::Result<Self> {
        let path = folder.join(INDEX_FILE_NAME);
        let file = fs::File::open(&path)?;
        if file.metadata()?.len() > MAX_INDEX_FILE_BYTES {
            return Err(invalid("The saved index is too large"));
        }
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        if !read_bounded_line(&mut reader, &mut line)? || line.trim_end() != INDEX_HEADER {
            return Err(invalid("The saved index has an unknown format"));
        }
        let store = Self::new();
        let mut stamp: Option<ScanStamp> = None;
        let mut current: Option<PendingListing> = None;
        let mut total = 0usize;
        while read_bounded_line(&mut reader, &mut line)? {
            let fields: Vec<&str> = line.trim_end_matches(['\n', '\r']).split('\t').collect();
            match fields.as_slice() {
                ["R", _] => {}
                ["O", hidden] => {
                    stamp = Some(ScanStamp {
                        include_hidden: *hidden == "1",
                        exclusions: Vec::new(),
                    });
                }
                ["X", exclusion] => {
                    stamp
                        .as_mut()
                        .ok_or_else(|| invalid("An exclusion came before the settings"))?
                        .exclusions
                        .push(unescape(exclusion).ok_or_else(|| invalid("Bad exclusion"))?);
                }
                ["D", modified, path] => {
                    if let Some(finished) = current.take() {
                        store.insert(finished.into_listing());
                    }
                    let path = unescape(path).ok_or_else(|| invalid("Bad folder name"))?;
                    if !is_safe_folder_path(&path) {
                        return Err(invalid("A folder path in the saved index is not safe"));
                    }
                    current = Some(PendingListing {
                        path: path.into_boxed_str(),
                        modified_ms: modified.parse().map_err(|_| invalid("Bad folder time"))?,
                        entries: Vec::new(),
                    });
                }
                ["F", entry_flags, size, modified, name] => {
                    let pending = current
                        .as_mut()
                        .ok_or_else(|| invalid("An entry came before its folder"))?;
                    total += 1;
                    if total > MAX_INDEXED_ENTRIES {
                        return Err(invalid("The saved index has too many entries"));
                    }
                    let name = unescape(name).ok_or_else(|| invalid("Bad name"))?;
                    if !is_plain_name(&name) {
                        return Err(invalid("An entry name in the saved index is not safe"));
                    }
                    pending.entries.push(IndexedEntry {
                        name: name.into_boxed_str(),
                        flags: entry_flags.parse().map_err(|_| invalid("Bad flags"))?,
                        size: size.parse().map_err(|_| invalid("Bad size"))?,
                        modified: modified.parse().map_err(|_| invalid("Bad time"))?,
                    });
                }
                _ => return Err(invalid("Unrecognized line in the saved index")),
            }
        }
        if let Some(finished) = current.take() {
            store.insert(finished.into_listing());
        }
        store.retain_roots(roots);
        store.write().stamp = stamp;
        Ok(store)
    }
}

/// An absolute path made only of a root and plain names, so that a damaged or
/// tampered file cannot put a listing (and the paths built from it) outside
/// the locations it claims to belong to.
fn is_safe_folder_path(path: &str) -> bool {
    let path = Path::new(path);
    path.is_absolute()
        && path.components().all(|part| {
            matches!(
                part,
                Component::Prefix(_) | Component::RootDir | Component::Normal(_)
            )
        })
}

/// Whether `name` is exactly one file name: not empty, not `.` or `..`, and
/// without a separator, drive or root that would let `folder.join(name)`
/// leave the folder.
fn is_plain_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(
        (parts.next(), parts.next()),
        (Some(Component::Normal(part)), None) if part == std::ffi::OsStr::new(name)
    ) && !name.contains('\0')
}

struct PendingListing {
    path: Box<str>,
    modified_ms: i64,
    entries: Vec<IndexedEntry>,
}

impl PendingListing {
    fn into_listing(self) -> DirListing {
        DirListing {
            path: self.path,
            modified_ms: self.modified_ms,
            entries: self.entries.into_boxed_slice(),
            skipped_names: 0,
        }
    }
}

/// Read one line of at most [`MAX_LINE_BYTES`]. `false` at the end of the file.
fn read_bounded_line(reader: &mut BufReader<fs::File>, line: &mut String) -> io::Result<bool> {
    line.clear();
    let read = reader.by_ref().take(MAX_LINE_BYTES).read_line(line)?;
    if read as u64 == MAX_LINE_BYTES && !line.ends_with('\n') {
        return Err(invalid("A line in the saved index is too long"));
    }
    Ok(read > 0)
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

fn escape(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => result.push_str("\\\\"),
            '\t' => result.push_str("\\t"),
            '\n' => result.push_str("\\n"),
            '\r' => result.push_str("\\r"),
            other => result.push(other),
        }
    }
    result
}

fn unescape(text: &str) -> Option<String> {
    if !text.contains('\\') {
        return Some(text.to_owned());
    }
    let mut result = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            result.push(ch);
            continue;
        }
        result.push(match chars.next()? {
            '\\' => '\\',
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            _ => return None,
        });
    }
    Some(result)
}

/// Bring the stored index of `roots` up to date after changes that were not
/// seen. Only folders whose own modification time differs are read again, so
/// the cost is one `stat` per folder, not per file. A root without a stored
/// listing is scanned in full.
pub fn reconcile(
    store: &IndexStore,
    roots: &[PathBuf],
    options: &ScanOptions,
    cancelled: &dyn Fn() -> bool,
    pause: &dyn Fn(),
) -> io::Result<ScanSummary> {
    let mut summary = ScanSummary::default();
    for root in roots {
        let key = root.to_string_lossy().into_owned();
        if store.get(&key).is_none() {
            let scanned = store.scan_tree(root, options, cancelled, pause, &mut |_| {})?;
            summary.folders += scanned.folders;
            summary.entries += scanned.entries;
            summary.unreadable += scanned.unreadable;
            summary.truncated |= scanned.truncated;
            continue;
        }
        let mut pending = vec![key.clone()];
        while let Some(folder) = pending.pop() {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let Some(listing) = store.get(&folder) else {
                continue;
            };
            summary.folders += 1;
            // Only the root may be a link. A folder that has become a link or
            // an online-only folder since it was listed is dropped unread,
            // even when its parent's time did not change.
            let is_root = folder == key;
            let current = check_enterable(Path::new(&folder), is_root)
                .and_then(|meta| meta.modified())
                .map(millis);
            match current {
                Ok(time) if time == listing.modified_ms => {}
                Ok(_) => {
                    summary.changed += 1;
                    store.update_directory_from(Path::new(&folder), is_root, options, cancelled)?;
                }
                Err(_) => {
                    summary.unreadable += 1;
                    store.remove_tree(&folder);
                    continue;
                }
            }
            if let Some(updated) = store.get(&folder) {
                summary.entries += updated.entries.len();
                pending.extend(updated.subfolders());
            }
            pause();
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use crate::search::test_support::make_online_only;
    use crate::search::test_support::{hide, make_folder_link, replace_folder_with_link};
    use tempfile::tempdir;

    fn quiet() -> ScanOptions {
        ScanOptions::default()
    }

    fn names(store: &IndexStore) -> Vec<String> {
        let mut result: Vec<String> = store
            .snapshot()
            .folders()
            .iter()
            .flat_map(|folder| {
                folder
                    .entries()
                    .iter()
                    .map(|entry| folder.path_of(entry).to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
            })
            .collect();
        result.sort();
        result
    }

    fn scan(store: &IndexStore, root: &Path, options: &ScanOptions) -> ScanSummary {
        store
            .scan_tree(root, options, &|| false, &|| {}, &mut |_| {})
            .unwrap()
    }

    #[test]
    fn a_scan_records_names_sizes_and_kinds_without_reading_content() {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("docs")).unwrap();
        fs::write(root.path().join("docs/a.txt"), b"hello").unwrap();
        fs::write(root.path().join("b.md"), b"").unwrap();
        let store = IndexStore::new();
        let summary = scan(&store, root.path(), &quiet());
        assert_eq!((summary.folders, summary.entries), (2, 3));
        assert_eq!(store.entry_count(), 3);
        let listing = store
            .get(&root.path().join("docs").to_string_lossy())
            .unwrap();
        assert_eq!(listing.entries()[0].size, 5);
        assert_eq!(&*listing.entries()[0].name, "a.txt");
        let top = store.get(&root.path().to_string_lossy()).unwrap();
        let docs = top
            .entries()
            .iter()
            .find(|entry| &*entry.name == "docs")
            .unwrap();
        assert_ne!(docs.flags & flags::FOLDER, 0);
    }

    #[test]
    fn exclusions_and_name_patterns_are_left_out() {
        let root = tempdir().unwrap();
        fs::create_dir_all(root.path().join("node_modules/pkg")).unwrap();
        fs::create_dir_all(root.path().join("private/inner")).unwrap();
        fs::write(root.path().join("node_modules/pkg/x.js"), b"").unwrap();
        fs::write(root.path().join("private/inner/secret.txt"), b"").unwrap();
        fs::write(root.path().join("keep.txt"), b"").unwrap();
        fs::write(root.path().join("scratch.tmp"), b"").unwrap();
        let options = ScanOptions {
            exclusions: Exclusions::parse(&[
                "Node_Modules".into(),
                "*.tmp".into(),
                root.path().join("private").to_string_lossy().into_owned(),
            ]),
            include_hidden: false,
            max_entries: 0,
        };
        let store = IndexStore::new();
        scan(&store, root.path(), &options);
        let found = names(&store);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].ends_with("keep.txt"));
    }

    #[test]
    fn exclusion_paths_match_whole_folder_names_only() {
        let exclusions = Exclusions::parse(&["/data/private".into()]);
        assert!(exclusions.excludes_folder("/data/private"));
        assert!(exclusions.excludes_folder("/data/Private/deeper"));
        assert!(!exclusions.excludes_folder("/data/private-notes"));
        let patterns = Exclusions::parse(&["cache*".into(), "*.bak".into()]);
        assert!(patterns.excludes_name("Cache2"));
        assert!(patterns.excludes_name("old.BAK"));
        assert!(!patterns.excludes_name("mycache"));
    }

    #[cfg(windows)]
    #[test]
    fn online_only_folders_are_listed_but_never_entered() {
        let root = tempdir().unwrap();
        let remote = root.path().join("remote");
        fs::create_dir(&remote).unwrap();
        fs::write(remote.join("inside.txt"), b"").unwrap();
        assert!(
            std::process::Command::new("attrib.exe")
                .arg("+O")
                .arg(&remote)
                .status()
                .unwrap()
                .success()
        );
        let store = IndexStore::new();
        scan(&store, root.path(), &quiet());
        let found = names(&store);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].ends_with("remote"));
        let top = store.get(&root.path().to_string_lossy()).unwrap();
        assert_ne!(top.entries()[0].flags & flags::ONLINE_ONLY, 0);
    }

    #[test]
    fn updates_add_rename_and_remove_entries_and_folders() {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("a")).unwrap();
        fs::write(root.path().join("a/one.txt"), b"1").unwrap();
        let store = IndexStore::new();
        scan(&store, root.path(), &quiet());
        assert_eq!(store.entry_count(), 2);

        fs::create_dir_all(root.path().join("new/deep")).unwrap();
        fs::write(root.path().join("new/deep/two.txt"), b"2").unwrap();
        assert!(
            store
                .update_directory(root.path(), &quiet(), &|| false)
                .unwrap()
        );
        assert_eq!(store.entry_count(), 5);

        fs::remove_dir_all(root.path().join("a")).unwrap();
        assert!(
            store
                .update_directory(root.path(), &quiet(), &|| false)
                .unwrap()
        );
        assert_eq!(store.entry_count(), 3);
        assert!(
            store
                .get(&root.path().join("a").to_string_lossy())
                .is_none()
        );
        assert!(
            !store
                .update_directory(root.path(), &quiet(), &|| false)
                .unwrap()
        );
    }

    #[test]
    fn a_folder_that_vanishes_leaves_no_names_behind() {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("gone")).unwrap();
        fs::write(root.path().join("gone/secret.txt"), b"").unwrap();
        let store = IndexStore::new();
        scan(&store, root.path(), &quiet());
        fs::remove_dir_all(root.path().join("gone")).unwrap();
        store
            .update_directory(&root.path().join("gone"), &quiet(), &|| false)
            .unwrap();
        assert!(
            !names(&store)
                .iter()
                .any(|name| name.ends_with("secret.txt"))
        );
    }

    #[test]
    fn reconcile_finds_changes_that_no_event_reported() {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("kept")).unwrap();
        fs::create_dir(root.path().join("removed")).unwrap();
        fs::write(root.path().join("kept/stays.txt"), b"").unwrap();
        fs::write(root.path().join("removed/old.txt"), b"").unwrap();
        let store = IndexStore::new();
        scan(&store, root.path(), &quiet());
        let roots = [root.path().to_owned()];

        // Nothing changed: only folders are checked, none is read again.
        let quiet_run = reconcile(&store, &roots, &quiet(), &|| false, &|| {}).unwrap();
        assert_eq!(quiet_run.changed, 0);
        assert_eq!(quiet_run.folders, 3);

        std::thread::sleep(std::time::Duration::from_millis(30));
        fs::remove_dir_all(root.path().join("removed")).unwrap();
        fs::write(root.path().join("kept/added.txt"), b"").unwrap();
        let after = reconcile(&store, &roots, &quiet(), &|| false, &|| {}).unwrap();
        assert!(after.changed >= 2, "{after:?}");
        let found = names(&store);
        assert!(found.iter().any(|name| name.ends_with("added.txt")));
        assert!(!found.iter().any(|name| name.ends_with("old.txt")));
    }

    #[test]
    fn reconcile_scans_a_root_that_was_never_indexed() {
        let root = tempdir().unwrap();
        fs::write(root.path().join("a.txt"), b"").unwrap();
        let store = IndexStore::new();
        let summary = reconcile(
            &store,
            &[root.path().to_owned()],
            &quiet(),
            &|| false,
            &|| {},
        )
        .unwrap();
        assert_eq!(summary.entries, 1);
        assert_eq!(store.entry_count(), 1);
    }

    #[test]
    fn a_saved_index_loads_back_and_forgets_removed_roots() {
        let data = tempdir().unwrap();
        let first = tempdir().unwrap();
        let second = tempdir().unwrap();
        fs::write(first.path().join("tab\there.txt"), b"abc").ok();
        fs::write(first.path().join("plain.txt"), b"abc").unwrap();
        fs::write(second.path().join("other.txt"), b"").unwrap();
        let store = IndexStore::new();
        scan(&store, first.path(), &quiet());
        scan(&store, second.path(), &quiet());
        let roots = vec![first.path().to_owned(), second.path().to_owned()];
        store.save(data.path(), &roots).unwrap();

        let loaded = IndexStore::load(data.path(), &roots).unwrap();
        assert_eq!(names(&loaded), names(&store));
        let only_first = IndexStore::load(data.path(), &roots[..1]).unwrap();
        assert_eq!(only_first.entry_count(), store.entry_count() - 1);
    }

    /// A name with every character the saved format escapes. A backslash is a
    /// path separator on Windows, so it cannot be part of a name there.
    fn special_name() -> &'static str {
        if cfg!(windows) {
            "tab\there\nnewline"
        } else {
            "tab\there\nnewline\\slash"
        }
    }

    #[test]
    fn names_with_control_characters_survive_saving() {
        let data = tempdir().unwrap();
        let top = tempdir().unwrap();
        let listing_path = top.path().join("dir").to_string_lossy().into_owned();
        let folder = DirListing::from_entries(
            &listing_path,
            vec![IndexedEntry {
                name: special_name().into(),
                flags: 0,
                size: 3,
                modified: 9,
            }],
        );
        let store = IndexStore::new();
        store.insert(folder);
        let roots = [top.path().to_owned()];
        store.save(data.path(), &roots).unwrap();
        let loaded = IndexStore::load(data.path(), &roots).unwrap();
        let listing = loaded.get(&listing_path).unwrap();
        assert_eq!(&*listing.entries()[0].name, special_name());
        assert_eq!(listing.entries()[0].modified, 9);
    }

    #[test]
    fn a_damaged_saved_index_is_an_error_not_a_crash() {
        let data = tempdir().unwrap();
        let path = data.path().join(INDEX_FILE_NAME);
        for content in [
            "not an index\n".to_owned(),
            format!("{INDEX_HEADER}\nF\t0\t1\t1\torphan\n"),
            format!("{INDEX_HEADER}\nD\tx\t/a\n"),
            format!("{INDEX_HEADER}\nD\t1\t/a\nF\t0\t1\t1\tbad\\q\n"),
            format!("{INDEX_HEADER}\nsurprise\n"),
        ] {
            fs::write(&path, content).unwrap();
            assert!(IndexStore::load(data.path(), &[]).is_err());
        }
        assert!(IndexStore::load(&data.path().join("missing"), &[]).is_err());
    }

    #[test]
    fn scans_stop_when_asked() {
        let root = tempdir().unwrap();
        for index in 0..5 {
            fs::create_dir(root.path().join(format!("d{index}"))).unwrap();
        }
        let store = IndexStore::new();
        let result = store.scan_tree(root.path(), &quiet(), &|| true, &|| {}, &mut |_| {});
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }

    #[test]
    fn exclusions_applied_later_purge_the_index() {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join("drafts")).unwrap();
        fs::write(root.path().join("drafts/a.txt"), b"").unwrap();
        fs::write(root.path().join("b.log"), b"").unwrap();
        let store = IndexStore::new();
        scan(&store, root.path(), &quiet());
        store.apply_options(&ScanOptions {
            exclusions: Exclusions::parse(&[
                root.path().join("drafts").to_string_lossy().into_owned(),
                "*.log".into(),
            ]),
            ..ScanOptions::default()
        });
        let found = names(&store);
        assert_eq!(found.len(), 0, "{found:?}");
        assert_eq!(store.entry_count(), 0);
        assert_eq!(
            store.folder_count(),
            1,
            "the excluded folder's listing goes too"
        );
    }

    // --- Unsafe saved paths ------------------------------------------------

    /// A saved index whose single folder is `folder` and whose single entry is
    /// named `name`.
    fn saved_index(folder: &str, name: &str) -> String {
        format!(
            "{INDEX_HEADER}\nD\t1\t{}\nF\t0\t1\t1\t{}\n",
            escape(folder),
            escape(name)
        )
    }

    fn load_text(content: &str, roots: &[PathBuf]) -> io::Result<IndexStore> {
        let data = tempdir().unwrap();
        fs::write(data.path().join(INDEX_FILE_NAME), content).unwrap();
        IndexStore::load(data.path(), roots)
    }

    #[test]
    fn a_saved_index_with_unsafe_paths_is_rejected() {
        let root = tempdir().unwrap();
        let roots = [root.path().to_owned()];
        let inside = root.path().join("docs").to_string_lossy().into_owned();
        assert!(load_text(&saved_index(&inside, "fine.txt"), &roots).is_ok());

        // A parent path that only starts with the root.
        let climbing = root
            .path()
            .join("..")
            .join("elsewhere")
            .to_string_lossy()
            .into_owned();
        assert!(load_text(&saved_index(&climbing, "x.txt"), &roots).is_err());
        let relative = "docs";
        assert!(load_text(&saved_index(relative, "x.txt"), &roots).is_err());

        let absolute_name = if cfg!(windows) {
            r"C:\Windows\win.ini"
        } else {
            "/etc/passwd"
        };
        for name in [
            "..",
            ".",
            "",
            "sub/child.txt",
            r"sub\child.txt",
            "../escape.txt",
            absolute_name,
        ] {
            let result = load_text(&saved_index(&inside, name), &roots);
            // On macOS and Linux a backslash is an ordinary name character.
            let allowed = !cfg!(windows) && name == r"sub\child.txt";
            assert_eq!(result.is_ok(), allowed, "name {name:?}");
        }
    }

    // --- Links and online-only folders --------------------------------------

    #[test]
    fn a_scan_never_enters_a_link_below_the_root() {
        let root = tempdir().unwrap();
        let elsewhere = tempdir().unwrap();
        fs::write(elsewhere.path().join("secret.txt"), b"").unwrap();
        fs::write(root.path().join("kept.txt"), b"").unwrap();
        make_folder_link(&root.path().join("link"), elsewhere.path());
        let store = IndexStore::new();
        scan(&store, root.path(), &quiet());
        assert!(
            !names(&store)
                .iter()
                .any(|name| name.ends_with("secret.txt"))
        );
        assert_eq!(store.folder_count(), 1);
    }

    #[test]
    fn a_folder_replaced_by_a_link_is_dropped_by_updates_and_reconciling() {
        let root = tempdir().unwrap();
        let elsewhere = tempdir().unwrap();
        fs::write(elsewhere.path().join("secret.txt"), b"").unwrap();
        for folder in ["a", "b"] {
            fs::create_dir(root.path().join(folder)).unwrap();
            fs::write(root.path().join(folder).join("old.txt"), b"").unwrap();
        }
        let store = IndexStore::new();
        scan(&store, root.path(), &quiet());
        let roots = [root.path().to_owned()];

        // The change event names the folder itself, so its parent is not read.
        replace_folder_with_link(&root.path().join("a"), elsewhere.path());
        store
            .update_directory(&root.path().join("a"), &quiet(), &|| false)
            .unwrap();
        assert!(
            store
                .get(&root.path().join("a").to_string_lossy())
                .is_none()
        );

        // Reconciling walks the stored listings; the parent's recorded time
        // is made to match the folder again, as if nothing had changed.
        replace_folder_with_link(&root.path().join("b"), elsewhere.path());
        let top = store.get(&root.path().to_string_lossy()).unwrap();
        let current = fs::metadata(root.path()).unwrap().modified().unwrap();
        store.insert(DirListing {
            path: top.path.clone(),
            modified_ms: millis(current),
            entries: top.entries.clone(),
            skipped_names: 0,
        });
        reconcile(&store, &roots, &quiet(), &|| false, &|| {}).unwrap();
        assert!(
            !names(&store)
                .iter()
                .any(|name| name.ends_with("secret.txt") || name.ends_with("old.txt")),
            "{:?}",
            names(&store)
        );
        assert!(
            store
                .get(&root.path().join("b").to_string_lossy())
                .is_none()
        );
    }

    #[test]
    fn a_root_that_is_a_link_the_user_chose_is_scanned() {
        let real = tempdir().unwrap();
        let holder = tempdir().unwrap();
        fs::write(real.path().join("a.txt"), b"").unwrap();
        let link = holder.path().join("shortcut");
        make_folder_link(&link, real.path());
        let store = IndexStore::new();
        scan(&store, &link, &quiet());
        assert_eq!(store.entry_count(), 1);
        let summary = reconcile(&store, &[link], &quiet(), &|| false, &|| {}).unwrap();
        assert_eq!(summary.unreadable, 0);
        assert_eq!(store.entry_count(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn an_online_only_root_or_folder_is_never_entered() {
        let root = tempdir().unwrap();
        let remote = root.path().join("remote");
        fs::create_dir(&remote).unwrap();
        fs::write(remote.join("inside.txt"), b"").unwrap();
        make_online_only(&remote);

        let store = IndexStore::new();
        let summary = scan(&store, &remote, &quiet());
        assert_eq!((summary.folders, summary.unreadable), (0, 1));
        assert_eq!(store.entry_count(), 0);

        // A folder that became online-only after it was indexed.
        let other = tempdir().unwrap();
        fs::create_dir(other.path().join("later")).unwrap();
        fs::write(other.path().join("later/inside.txt"), b"").unwrap();
        scan(&store, other.path(), &quiet());
        make_online_only(&other.path().join("later"));
        store
            .update_directory(&other.path().join("later"), &quiet(), &|| false)
            .unwrap();
        assert!(
            store
                .get(&other.path().join("later").to_string_lossy())
                .is_none()
        );
    }

    // --- Settings changes -----------------------------------------------------

    fn hidden_options(include_hidden: bool, exclusions: &[&str]) -> ScanOptions {
        let entries: Vec<String> = exclusions.iter().map(|text| (*text).to_owned()).collect();
        ScanOptions {
            exclusions: Exclusions::parse(&entries),
            include_hidden,
            max_entries: 0,
        }
    }

    /// A folder with a hidden folder (with a file in it), a hidden file, a
    /// `cache` folder and a plain file.
    fn settings_fixture() -> tempfile::TempDir {
        let root = tempdir().unwrap();
        fs::create_dir(root.path().join(".secret")).unwrap();
        fs::write(root.path().join(".secret/inner.txt"), b"").unwrap();
        fs::write(root.path().join(".dotfile"), b"").unwrap();
        fs::create_dir(root.path().join("cache")).unwrap();
        fs::write(root.path().join("cache/data.bin"), b"").unwrap();
        fs::write(root.path().join("plain.txt"), b"").unwrap();
        hide(&root.path().join(".secret"));
        hide(&root.path().join(".dotfile"));
        root
    }

    #[test]
    fn stricter_settings_prune_old_listings_including_hidden_folders() {
        let root = settings_fixture();
        let loose = hidden_options(true, &[]);
        let store = IndexStore::new();
        store.conform_to(&loose);
        scan(&store, root.path(), &loose);
        assert!(names(&store).iter().any(|name| name.ends_with("inner.txt")));

        let strict = hidden_options(false, &["cache"]);
        store.conform_to(&strict);
        let found = names(&store);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].ends_with("plain.txt"));
        assert_eq!(
            store.folder_count(),
            1,
            "no listing of a hidden or excluded folder is left"
        );
        assert_eq!(store.entry_count(), 1);
    }

    #[test]
    fn looser_settings_discard_old_listings_even_when_no_folder_time_changed() {
        let root = settings_fixture();
        let roots = [root.path().to_owned()];
        let strict = hidden_options(false, &["cache"]);
        let store = IndexStore::new();
        store.conform_to(&strict);
        scan(&store, root.path(), &strict);
        assert_eq!(names(&store).len(), 1);

        let loose = hidden_options(true, &[]);
        store.conform_to(&loose);
        assert_eq!(store.folder_count(), 0);
        reconcile(&store, &roots, &loose, &|| false, &|| {}).unwrap();
        let found = names(&store);
        assert!(
            found.iter().any(|name| name.ends_with("inner.txt")),
            "{found:?}"
        );
        assert!(
            found.iter().any(|name| name.ends_with("data.bin")),
            "{found:?}"
        );
    }

    #[test]
    fn a_saved_index_remembers_the_settings_it_was_built_with() {
        let root = settings_fixture();
        let data = tempdir().unwrap();
        let roots = [root.path().to_owned()];
        let strict = hidden_options(false, &["cache"]);
        let store = IndexStore::new();
        store.conform_to(&strict);
        scan(&store, root.path(), &strict);
        store.save(data.path(), &roots).unwrap();

        // Loaded back and opened with looser settings, the saved listings are
        // not trusted: the next scan reads the folders again.
        let loaded = IndexStore::load(data.path(), &roots).unwrap();
        loaded.conform_to(&hidden_options(true, &[]));
        assert_eq!(loaded.folder_count(), 0);

        let same = IndexStore::load(data.path(), &roots).unwrap();
        same.conform_to(&strict);
        assert_eq!(same.entry_count(), store.entry_count());

        // An index saved by something that recorded no settings is not trusted.
        let unknown = IndexStore::new();
        scan(&unknown, root.path(), &strict);
        let without_settings = tempdir().unwrap();
        unknown.save(without_settings.path(), &roots).unwrap();
        let reloaded = IndexStore::load(without_settings.path(), &roots).unwrap();
        reloaded.conform_to(&strict);
        assert_eq!(reloaded.folder_count(), 0);
    }
}
