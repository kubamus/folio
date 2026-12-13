//! On-demand recursive folder size calculator with live progress counters and
//! cancellation. Never follows symbolic links/reparse points or hydrates cloud
//! placeholders.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};

#[derive(Default)]
pub struct FolderSizeProgress {
    cancelled: AtomicBool,
    bytes: AtomicU64,
    files: AtomicUsize,
    folders: AtomicUsize,
    skipped: AtomicUsize,
}

impl FolderSizeProgress {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> FolderSizeSnapshot {
        FolderSizeSnapshot {
            bytes: self.bytes.load(Ordering::Relaxed),
            files: self.files.load(Ordering::Relaxed),
            folders: self.folders.load(Ordering::Relaxed),
            skipped: self.skipped.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FolderSizeSnapshot {
    pub bytes: u64,
    pub files: usize,
    pub folders: usize,
    pub skipped: usize,
}

/// Recursively compute total bytes, file count, and subfolder count under `root`.
/// Call on a background worker thread.
pub fn calculate_folder_size(
    root: &Path,
    progress: &FolderSizeProgress,
) -> io::Result<FolderSizeSnapshot> {
    let root_meta = fs::symlink_metadata(root)?;
    if folio_platform::is_redirect(&root_meta) || folio_platform::is_placeholder(root, &root_meta) {
        return Ok(FolderSizeSnapshot::default());
    }
    if root_meta.is_file() {
        progress.bytes.store(root_meta.len(), Ordering::Relaxed);
        progress.files.store(1, Ordering::Relaxed);
        return Ok(progress.snapshot());
    }

    let mut stack: Vec<PathBuf> = vec![root.to_owned()];
    while let Some(current) = stack.pop() {
        if progress.is_cancelled() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let entries = match fs::read_dir(&current) {
            Ok(entries) => entries,
            Err(_) => {
                progress.skipped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
        };
        for record in entries {
            if progress.is_cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let Ok(entry) = record else {
                progress.skipped.fetch_add(1, Ordering::Relaxed);
                continue;
            };
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                progress.skipped.fetch_add(1, Ordering::Relaxed);
                continue;
            };
            if folio_platform::is_redirect(&meta) || folio_platform::is_placeholder(&path, &meta) {
                continue;
            }
            if meta.is_dir() {
                progress.folders.fetch_add(1, Ordering::Relaxed);
                stack.push(path);
            } else if meta.is_file() {
                progress.files.fetch_add(1, Ordering::Relaxed);
                progress.bytes.fetch_add(meta.len(), Ordering::Relaxed);
            }
        }
    }

    Ok(progress.snapshot())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn calculates_nested_folder_size_and_supports_cancellation() {
        let dir = tempdir().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        fs::write(dir.path().join("a.bin"), vec![1u8; 1024]).unwrap();
        fs::write(sub.join("b.bin"), vec![2u8; 2048]).unwrap();

        let progress = FolderSizeProgress::default();
        let result = calculate_folder_size(dir.path(), &progress).unwrap();
        assert_eq!(result.bytes, 3072);
        assert_eq!(result.files, 2);
        assert_eq!(result.folders, 1);

        let cancelled = FolderSizeProgress::default();
        cancelled.cancel();
        let err = calculate_folder_size(dir.path(), &cancelled).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Interrupted);
    }
}
