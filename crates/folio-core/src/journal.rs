//! Durable write-ahead operation journal for crash recovery of interrupted file
//! operations. Every mutation flushes atomically via a temporary file beside the
//! journal so a crash mid-write never corrupts prior state.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

const MAX_RETAINED_BATCHES: usize = 32;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum JournalOpKind {
    CreateFile,
    CreateFolder,
    Copy,
    Move,
    Recycle,
    DeletePermanently,
    Restore,
    BulkRename,
    CreateLink,
    ExtractArchive,
    CreateArchive,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum JournalItemStatus {
    Pending,
    InProgress,
    Completed,
    Skipped,
    Failed(String),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct JournalItem {
    pub kind: JournalOpKind,
    pub source: PathBuf,
    pub destination: PathBuf,
    pub status: JournalItemStatus,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum BatchStatus {
    Active,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct JournalBatch {
    pub id: u64,
    pub label: String,
    pub started_at: u64,
    pub status: BatchStatus,
    pub items: Vec<JournalItem>,
}

impl JournalBatch {
    pub fn completed_count(&self) -> usize {
        self.items
            .iter()
            .filter(|item| item.status == JournalItemStatus::Completed)
            .count()
    }

    pub fn pending_items(&self) -> Vec<&JournalItem> {
        self.items
            .iter()
            .filter(|item| {
                matches!(
                    item.status,
                    JournalItemStatus::Pending | JournalItemStatus::InProgress
                )
            })
            .collect()
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Journal {
    next_id: u64,
    batches: Vec<JournalBatch>,
}

impl Journal {
    pub fn file_path(config_dir: &Path) -> PathBuf {
        config_dir.join("journal.json")
    }

    pub fn load(config_dir: &Path) -> io::Result<Self> {
        let path = Self::file_path(config_dir);
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|err| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Corrupted operation journal: {err}"),
                )
            }),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err),
        }
    }

    pub fn save(&self, config_dir: &Path) -> io::Result<()> {
        fs::create_dir_all(config_dir)?;
        let path = Self::file_path(config_dir);
        let temp = tempfile::NamedTempFile::new_in(config_dir)?;
        serde_json::to_writer_pretty(temp.as_file(), self)?;
        temp.as_file().sync_all()?;
        temp.persist(&path).map_err(|err| err.error)?;
        Ok(())
    }

    pub fn begin_batch(&mut self, label: impl Into<String>, items: Vec<JournalItem>) -> u64 {
        self.next_id = self.next_id.saturating_add(1);
        let id = self.next_id;
        let started_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs());
        self.batches.push(JournalBatch {
            id,
            label: label.into(),
            started_at,
            status: BatchStatus::Active,
            items,
        });
        self.prune();
        id
    }

    pub fn set_item_status(&mut self, batch_id: u64, index: usize, status: JournalItemStatus) {
        if let Some(batch) = self.batches.iter_mut().find(|batch| batch.id == batch_id)
            && let Some(item) = batch.items.get_mut(index)
        {
            item.status = status;
        }
    }

    pub fn finish_batch(&mut self, batch_id: u64, status: BatchStatus) {
        if let Some(batch) = self.batches.iter_mut().find(|batch| batch.id == batch_id) {
            batch.status = status;
        }
        self.prune();
    }

    pub fn interrupted_batches(&self) -> Vec<&JournalBatch> {
        self.batches
            .iter()
            .filter(|batch| batch.status == BatchStatus::Active)
            .collect()
    }

    pub fn dismiss_interrupted(&mut self) {
        for batch in &mut self.batches {
            if batch.status == BatchStatus::Active {
                batch.status = BatchStatus::Cancelled;
            }
        }
        self.prune();
    }

    pub fn batches(&self) -> &[JournalBatch] {
        &self.batches
    }

    fn prune(&mut self) {
        if self.batches.len() <= MAX_RETAINED_BATCHES {
            return;
        }
        let mut to_remove = self.batches.len() - MAX_RETAINED_BATCHES;
        self.batches.retain(|batch| {
            if to_remove > 0 && batch.status != BatchStatus::Active {
                to_remove -= 1;
                false
            } else {
                true
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn journal_persists_and_recovers_interrupted_batches() {
        let dir = tempdir().unwrap();
        let mut journal = Journal::load(dir.path()).unwrap();
        assert!(journal.interrupted_batches().is_empty());

        let batch_id = journal.begin_batch(
            "Copy 2 files",
            vec![
                JournalItem {
                    kind: JournalOpKind::Copy,
                    source: PathBuf::from("/src/a.txt"),
                    destination: PathBuf::from("/dst/a.txt"),
                    status: JournalItemStatus::Pending,
                },
                JournalItem {
                    kind: JournalOpKind::Copy,
                    source: PathBuf::from("/src/b.txt"),
                    destination: PathBuf::from("/dst/b.txt"),
                    status: JournalItemStatus::Pending,
                },
            ],
        );
        journal.set_item_status(batch_id, 0, JournalItemStatus::Completed);
        journal.set_item_status(batch_id, 1, JournalItemStatus::InProgress);
        journal.save(dir.path()).unwrap();

        // Simulate crash and reload
        let mut reloaded = Journal::load(dir.path()).unwrap();
        let interrupted = reloaded.interrupted_batches();
        assert_eq!(interrupted.len(), 1);
        assert_eq!(interrupted[0].completed_count(), 1);
        assert_eq!(interrupted[0].pending_items().len(), 1);
        assert_eq!(
            interrupted[0].pending_items()[0].source,
            PathBuf::from("/src/b.txt")
        );

        reloaded.dismiss_interrupted();
        reloaded.save(dir.path()).unwrap();
        let final_load = Journal::load(dir.path()).unwrap();
        assert!(final_load.interrupted_batches().is_empty());
    }
}
