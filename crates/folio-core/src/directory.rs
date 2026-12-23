use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

// A small first page keeps time to first results independent of directory size.
// Completed pages can be shared with the UI while the reader fills the next one.
const PAGE_SIZE: usize = 256;

// macOS reads the hidden flag of every item along with the names. The other
// systems use the standard library.
#[cfg(target_os = "macos")]
type FolderReader = folio_platform::FolderReader;
#[cfg(not(target_os = "macos"))]
type FolderReader = fs::ReadDir;

fn read_folder(path: &Path) -> io::Result<FolderReader> {
    #[cfg(target_os = "macos")]
    return FolderReader::open(path);
    #[cfg(not(target_os = "macos"))]
    return fs::read_dir(path);
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntryKind {
    Folder,
    File,
    Link,
    Other,
}

#[derive(Debug)]
pub struct Entry {
    name: OsString,
    kind: EntryKind,
    hidden: bool,
}

impl Entry {
    #[cfg(target_os = "macos")]
    fn read(item: folio_platform::FolderItem) -> io::Result<Self> {
        use folio_platform::FolderItemKind;
        let kind = match item.kind {
            FolderItemKind::Folder => EntryKind::Folder,
            FolderItemKind::File => EntryKind::File,
            FolderItemKind::Link => EntryKind::Link,
            FolderItemKind::Other => EntryKind::Other,
        };
        Ok(Self {
            name: item.name,
            kind,
            hidden: item.hidden,
        })
    }

    #[cfg(not(target_os = "macos"))]
    fn read(entry: fs::DirEntry) -> io::Result<Self> {
        let name = entry.file_name();
        let kind = entry.file_type()?;
        let kind = if kind.is_symlink() {
            EntryKind::Link
        } else if kind.is_dir() {
            EntryKind::Folder
        } else if kind.is_file() {
            EntryKind::File
        } else {
            EntryKind::Other
        };

        // Windows already supplies attributes with the directory record.
        #[cfg(windows)]
        let (hidden, kind) = {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
            let metadata = entry.metadata()?;
            let kind = if folio_platform::is_redirect(&metadata) {
                EntryKind::Link
            } else {
                kind
            };
            (
                metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0,
                kind,
            )
        };
        #[cfg(not(windows))]
        let hidden = name.as_encoded_bytes().starts_with(b".");

        Ok(Self { name, kind, hidden })
    }

    pub fn name(&self) -> &OsStr {
        &self.name
    }

    pub fn file_name(&self) -> &OsStr {
        Path::new(&self.name).file_name().unwrap_or(&self.name)
    }

    pub fn extension(&self) -> &OsStr {
        Path::new(&self.name).extension().unwrap_or_default()
    }

    pub fn kind(&self) -> EntryKind {
        self.kind
    }

    pub fn is_hidden(&self) -> bool {
        self.hidden
    }

    fn matches(&self, lowercase_query: &str) -> bool {
        if lowercase_query.is_empty() {
            return true;
        }
        let name = self.name.as_encoded_bytes();
        if name.is_ascii() {
            // Avoid allocating a lowercase copy for each ASCII name on every keystroke.
            name.windows(lowercase_query.len())
                .any(|part| part.eq_ignore_ascii_case(lowercase_query.as_bytes()))
        } else {
            self.name
                .to_string_lossy()
                .to_lowercase()
                .contains(lowercase_query)
        }
    }
}

/// A snapshot of one scan. Row IDs are stable across its pages, sorting and filtering.
/// Only the final snapshot is sorted, so early results don't move with each batch.
#[derive(Clone, Default, Debug)]
pub struct Directory {
    pages: Vec<Arc<[Entry]>>,
    len: usize,
    sorted: Option<Arc<[usize]>>,
    skipped: usize,
    recursive: bool,
}

impl Directory {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn is_complete(&self) -> bool {
        self.sorted.is_some()
    }

    pub fn skipped(&self) -> usize {
        self.skipped
    }

    pub fn entry(&self, id: usize) -> &Entry {
        &self.pages[id / PAGE_SIZE][id % PAGE_SIZE]
    }

    /// Build a projection without copying names or accessing the filesystem.
    /// Call on a worker and discard the result if the request was superseded.
    pub fn rows(
        &self,
        query: &str,
        show_hidden: bool,
        cancelled: impl Fn() -> bool,
    ) -> io::Result<Vec<usize>> {
        let query = query.to_lowercase();
        let mut rows = Vec::with_capacity(if query.is_empty() { self.len } else { 0 });
        for position in 0..self.len {
            if position % PAGE_SIZE == 0 && cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let id = self
                .sorted
                .as_ref()
                .map_or(position, |order| order[position]);
            let entry = self.entry(id);
            if !show_hidden && entry.hidden {
                continue;
            }
            let matches = if self.recursive && !query.is_empty() {
                entry
                    .file_name()
                    .to_string_lossy()
                    .to_lowercase()
                    .contains(&query)
            } else {
                entry.matches(&query)
            };
            if matches {
                rows.push(id);
            }
        }
        Ok(rows)
    }

    fn sort(&mut self) {
        let mut order: Vec<_> = (0..self.len).collect();
        order.sort_unstable_by(|&left, &right| {
            let left = self.entry(left);
            let right = self.entry(right);
            (left.kind != EntryKind::Folder, &left.name)
                .cmp(&(right.kind != EntryKind::Folder, &right.name))
        });
        self.sorted = Some(order.into());
    }
}

/// A blocking directory reader owned by a background worker.
/// Dropping it closes the OS enumeration handle. No file contents are opened.
pub struct Scan {
    source: FolderReader,
    directory: Directory,
    walk: Option<Traversal>,
}

struct Traversal {
    root: PathBuf,
    relative: PathBuf,
    pending: Vec<PathBuf>,
    show_hidden: bool,
}

impl Scan {
    pub fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            source: read_folder(path)?,
            directory: Directory::default(),
            walk: None,
        })
    }

    pub fn recursive(path: &Path, show_hidden: bool) -> io::Result<Self> {
        let mut scan = Self::open(path)?;
        scan.directory.recursive = true;
        scan.walk = Some(Traversal {
            root: path.to_owned(),
            relative: PathBuf::new(),
            pending: Vec::new(),
            show_hidden,
        });
        Ok(scan)
    }

    fn recursive_page(&mut self, cancelled: &impl Fn() -> bool) -> io::Result<Vec<Entry>> {
        let walk = self.walk.as_mut().expect("recursive scan");
        let mut page = Vec::with_capacity(PAGE_SIZE);
        while page.len() < PAGE_SIZE {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            if let Some(record) = self.source.next() {
                let Ok(mut entry) = record.and_then(Entry::read) else {
                    self.directory.skipped += 1;
                    continue;
                };
                if entry.hidden && !walk.show_hidden {
                    continue;
                }
                let relative = walk.relative.join(entry.name());
                if entry.kind == EntryKind::Folder {
                    walk.pending.push(relative.clone());
                }
                entry.name = relative.into_os_string();
                page.push(entry);
                continue;
            }
            let Some(relative) = walk.pending.pop() else {
                break;
            };
            let path = walk.root.join(&relative);
            // Recheck when dequeued. The folder could have become a junction
            // or an online-only placeholder since enumeration.
            if let Ok(meta) = fs::symlink_metadata(&path)
                && !folio_platform::is_redirect(&meta)
                && !folio_platform::is_placeholder(&path, &meta)
                && let Ok(next) = read_folder(&path)
            {
                walk.relative = relative;
                self.source = next;
            } else {
                self.directory.skipped += 1;
            }
        }
        Ok(page)
    }

    /// Read one page initially, then double the published count. This bounds
    /// notifications to logarithmic growth while still checking cancellation
    /// between pages. After an error, discard the reader.
    pub fn advance(&mut self, cancelled: impl Fn() -> bool) -> io::Result<Directory> {
        if self.directory.is_complete() {
            return Ok(self.directory.clone());
        }
        let pages_to_read = if self.walk.is_some() {
            self.directory.pages.len().clamp(1, 16)
        } else {
            self.directory.pages.len().max(1)
        };
        for _ in 0..pages_to_read {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let page = if self.walk.is_some() {
                self.recursive_page(&cancelled)?
            } else {
                let mut page = Vec::with_capacity(PAGE_SIZE);
                while page.len() < PAGE_SIZE {
                    let Some(record) = self.source.next() else {
                        break;
                    };
                    match record.and_then(Entry::read) {
                        Ok(entry) => page.push(entry),
                        Err(_) => self.directory.skipped += 1,
                    }
                }
                page
            };
            let at_end = page.len() < PAGE_SIZE;
            if !page.is_empty() {
                self.directory.len += page.len();
                self.directory.pages.push(page.into());
            }
            if at_end {
                if cancelled() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                self.directory.sort();
                break;
            }
        }
        Ok(self.directory.clone())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStringExt;

    #[cfg(target_os = "macos")]
    #[test]
    fn finder_hidden_flag_is_respected_without_renaming() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("report");
        fs::write(&path, b"report").unwrap();
        for hidden in [true, false] {
            folio_platform::set_hidden_attribute(&path, hidden).unwrap();
            let entry = read_folder(root.path()).unwrap().next().unwrap().unwrap();
            assert_eq!(Entry::read(entry).unwrap().is_hidden(), hidden);
            assert_eq!(
                folio_platform::read_attributes(&path).unwrap().hidden,
                hidden
            );
        }
    }

    #[test]
    fn matching_never_replaces_invalid_bytes_in_the_native_name() {
        let bytes = b"bad-\xff".to_vec();
        let entry = Entry {
            name: OsString::from_vec(bytes.clone()),
            kind: EntryKind::File,
            hidden: false,
        };
        assert!(entry.matches("bad-"));
        assert_eq!(entry.name().as_encoded_bytes(), bytes);
    }
}
