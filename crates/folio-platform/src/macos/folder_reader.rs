//! Reads a folder together with the hidden flag of every item.
//!
//! `readdir` gives only names and types. Asking for the flags of each item
//! separately takes one path lookup per item, which made listing a large folder
//! several times slower. `getattrlistbulk` returns names, types and flags for
//! many items per system call.

use std::{
    ffi::{CStr, OsStr, OsString},
    fs::{File, OpenOptions},
    io,
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::Path,
};

use super::packages::UF_HIDDEN;

/// Room for about 200 items per system call. A larger buffer delays the first
/// rows and does not make reading a whole folder faster.
const BUFFER_BYTES: usize = 16 * 1024;

/// Asks for the reason when the attributes of a single item cannot be read.
/// From `<sys/attr.h>`; the `libc` crate does not define it.
const ATTR_CMN_ERROR: libc::attrgroup_t = 0x2000_0000;

// `fsobj_type_t` values from `<sys/vnode.h>`.
const REGULAR_FILE: u32 = 1;
const DIRECTORY: u32 = 2;
const SYMBOLIC_LINK: u32 = 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FolderItemKind {
    Folder,
    File,
    Link,
    Other,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FolderItem {
    pub name: OsString,
    pub kind: FolderItemKind,
    /// The name starts with a dot, or Finder's hidden flag is set.
    pub hidden: bool,
}

/// Iterates over the items of one folder in the order the system returns them.
/// An item that cannot be read is an error, and the items after it still
/// follow. No item is opened, so online-only files stay online.
pub struct FolderReader {
    folder: File,
    /// `u32` elements, because the system aligns its records to four bytes.
    buffer: Vec<u32>,
    /// Where the next record starts in `buffer`, in bytes.
    next_record: usize,
    records_left: usize,
    finished: bool,
}

impl FolderReader {
    pub fn open(path: &Path) -> io::Result<Self> {
        let folder = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(path)?;
        Ok(Self {
            folder,
            buffer: vec![0; BUFFER_BYTES / size_of::<u32>()],
            next_record: 0,
            records_left: 0,
            finished: false,
        })
    }

    /// Fetch the next records. `records_left` stays zero at the end.
    fn fill_buffer(&mut self) -> io::Result<()> {
        // SAFETY: `attrlist` holds only integers, for which zero is valid.
        let mut wanted: libc::attrlist = unsafe { std::mem::zeroed() };
        wanted.bitmapcount = libc::ATTR_BIT_MAP_COUNT;
        wanted.commonattr = libc::ATTR_CMN_RETURNED_ATTRS
            | ATTR_CMN_ERROR
            | libc::ATTR_CMN_NAME
            | libc::ATTR_CMN_OBJTYPE
            | libc::ATTR_CMN_FLAGS;
        loop {
            // SAFETY: the descriptor is open, `wanted` is a valid request and
            // the buffer is writable for the length that is passed.
            let count = unsafe {
                libc::getattrlistbulk(
                    self.folder.as_raw_fd(),
                    (&raw mut wanted).cast(),
                    self.buffer.as_mut_ptr().cast(),
                    size_of_val(self.buffer.as_slice()),
                    0,
                )
            };
            if let Ok(count) = usize::try_from(count) {
                self.records_left = count;
                self.next_record = 0;
                return Ok(());
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    fn take_record(&mut self) -> io::Result<FolderItem> {
        // SAFETY: any initialized `u32` slice can be viewed as bytes.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                self.buffer.as_ptr().cast::<u8>(),
                size_of_val(self.buffer.as_slice()),
            )
        };
        let length = read_u32(bytes, self.next_record)? as usize;
        let record = bytes
            .get(self.next_record..self.next_record + length)
            .filter(|record| !record.is_empty())
            .ok_or_else(malformed_record)?;
        self.next_record += length;
        self.records_left -= 1;
        parse_record(record)
    }
}

impl Iterator for FolderReader {
    type Item = io::Result<FolderItem>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.finished {
            return None;
        }
        if self.records_left == 0 {
            if let Err(error) = self.fill_buffer() {
                self.finished = true;
                return Some(Err(error));
            }
            if self.records_left == 0 {
                self.finished = true;
                return None;
            }
        }
        Some(self.take_record())
    }
}

/// One record is its length, the set of attributes that follow, and then those
/// attributes in a fixed order. An attribute the file system lacks is left out.
fn parse_record(record: &[u8]) -> io::Result<FolderItem> {
    let returned = read_u32(record, size_of::<u32>())?;
    let mut position = size_of::<u32>() + size_of::<libc::attribute_set_t>();

    if returned & ATTR_CMN_ERROR != 0 {
        let code = read_u32(record, position)?;
        position += size_of::<u32>();
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
    }
    if returned & libc::ATTR_CMN_NAME == 0 {
        return Err(malformed_record());
    }
    // The name is stored at an offset from its own reference.
    let name_start = position + read_u32(record, position)? as usize;
    let name = record
        .get(name_start..)
        .and_then(|bytes| CStr::from_bytes_until_nul(bytes).ok())
        .ok_or_else(malformed_record)?;
    let name = OsStr::from_bytes(name.to_bytes()).to_owned();
    position += size_of::<libc::attrreference_t>();

    let mut kind = FolderItemKind::Other;
    if returned & libc::ATTR_CMN_OBJTYPE != 0 {
        kind = match read_u32(record, position)? {
            REGULAR_FILE => FolderItemKind::File,
            DIRECTORY => FolderItemKind::Folder,
            SYMBOLIC_LINK => FolderItemKind::Link,
            _ => FolderItemKind::Other,
        };
        position += size_of::<u32>();
    }
    let mut flags = 0;
    if returned & libc::ATTR_CMN_FLAGS != 0 {
        flags = read_u32(record, position)?;
    }
    let hidden = name.as_bytes().starts_with(b".") || flags & UF_HIDDEN != 0;
    Ok(FolderItem { name, kind, hidden })
}

fn read_u32(bytes: &[u8], position: usize) -> io::Result<u32> {
    bytes
        .get(position..)
        .and_then(|rest| rest.first_chunk())
        .map(|chunk| u32::from_ne_bytes(*chunk))
        .ok_or_else(malformed_record)
}

fn malformed_record() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "The system returned an unreadable folder record",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::is_hidden_item;
    use std::{collections::BTreeMap, fs, os::unix::fs::symlink};
    use tempfile::tempdir;

    /// The same facts about a folder, one item at a time.
    fn read_individually(folder: &Path) -> BTreeMap<OsString, (FolderItemKind, bool)> {
        fs::read_dir(folder)
            .unwrap()
            .map(|entry| {
                let entry = entry.unwrap();
                let metadata = entry.metadata().unwrap();
                let kind = if metadata.is_symlink() {
                    FolderItemKind::Link
                } else if metadata.is_dir() {
                    FolderItemKind::Folder
                } else if metadata.is_file() {
                    FolderItemKind::File
                } else {
                    FolderItemKind::Other
                };
                let hidden = is_hidden_item(&entry.path(), &metadata);
                (entry.file_name(), (kind, hidden))
            })
            .collect()
    }

    fn read_in_bulk(folder: &Path) -> BTreeMap<OsString, (FolderItemKind, bool)> {
        FolderReader::open(folder)
            .unwrap()
            .map(|item| item.unwrap())
            .map(|item| (item.name, (item.kind, item.hidden)))
            .collect()
    }

    #[test]
    fn names_kinds_and_hidden_flags_match_individual_lookups() {
        let folder = tempdir().unwrap();
        let path = |name: &str| folder.path().join(name);
        fs::write(path("Łódź 2026.txt"), b"x").unwrap();
        fs::write(path(".dotted"), b"x").unwrap();
        fs::write(path("flagged"), b"x").unwrap();
        crate::set_hidden_attribute(&path("flagged"), true).unwrap();
        fs::create_dir(path("Folder")).unwrap();
        symlink(path("Folder"), path("link to folder")).unwrap();
        symlink(path("missing"), path("broken link")).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(path("socket")).unwrap();

        let items = read_in_bulk(folder.path());
        assert_eq!(items, read_individually(folder.path()));
        assert_eq!(items.len(), 7);
        assert_eq!(items[OsStr::new("flagged")], (FolderItemKind::File, true));
    }

    #[test]
    fn system_folders_match_individual_lookups() {
        // The root folder holds mount points and items hidden with the flag.
        // `/dev` is a file system without native support for bulk reading.
        for folder in ["/", "/usr", "/dev"] {
            let folder = Path::new(folder);
            assert_eq!(read_in_bulk(folder), read_individually(folder));
        }
    }

    #[test]
    fn a_folder_larger_than_one_buffer_is_read_completely() {
        const ITEMS: usize = 1_500;
        let folder = tempdir().unwrap();
        for index in 0..ITEMS {
            let name = format!("{index:04}-{}", "long-name-".repeat(10));
            fs::write(folder.path().join(name), b"").unwrap();
        }
        assert_eq!(read_in_bulk(folder.path()).len(), ITEMS);
    }

    #[test]
    fn an_empty_folder_has_no_items_and_other_paths_cannot_be_read() {
        let folder = tempdir().unwrap();
        assert!(FolderReader::open(folder.path()).unwrap().next().is_none());

        let file = folder.path().join("file");
        fs::write(&file, b"x").unwrap();
        let kind_of_failure = |path: &Path| FolderReader::open(path).err().unwrap().kind();
        assert_eq!(kind_of_failure(&file), io::ErrorKind::NotADirectory);
        assert_eq!(
            kind_of_failure(&folder.path().join("missing")),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn a_damaged_record_is_an_error() {
        for length in [0, 4, 20, 30] {
            assert!(parse_record(&vec![0xff; length]).is_err());
        }
    }
}
