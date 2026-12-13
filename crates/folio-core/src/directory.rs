use std::{
    ffi::{OsStr, OsString},
    fs::{self, DirEntry, ReadDir},
    io,
    path::Path,
    sync::Arc,
};

// A small first page keeps time to first results independent of directory size.
// Completed pages can be shared with the UI while the reader fills the next one.
const PAGE_SIZE: usize = 256;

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
    fn read(entry: DirEntry) -> io::Result<Self> {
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
        let hidden = {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
            entry.metadata()?.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
        };
        #[cfg(not(windows))]
        let hidden = name.as_encoded_bytes().starts_with(b".");

        Ok(Self { name, kind, hidden })
    }

    pub fn name(&self) -> &OsStr {
        &self.name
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
            if entry.matches(&query) {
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

/// A non-recursive, blocking directory reader owned by a background worker.
/// Dropping it closes the OS enumeration handle. No file contents are opened.
pub struct Scan {
    source: ReadDir,
    directory: Directory,
}

impl Scan {
    pub fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            source: fs::read_dir(path)?,
            directory: Directory::default(),
        })
    }

    /// Read one page initially, then double the published count. This bounds
    /// notifications to logarithmic growth while still checking cancellation
    /// between pages. After an error, discard the reader.
    pub fn advance(&mut self, cancelled: impl Fn() -> bool) -> io::Result<Directory> {
        if self.directory.is_complete() {
            return Ok(self.directory.clone());
        }
        let pages_to_read = self.directory.pages.len().max(1);
        for _ in 0..pages_to_read {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let page = self
                .source
                .by_ref()
                .take(PAGE_SIZE)
                .map(|entry| Entry::read(entry?))
                .collect::<io::Result<Vec<_>>>()?;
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
