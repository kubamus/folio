//! Bounded transfer queue supporting concurrent-operation limits, pause,
//! resume, and cancellation for file transfers.

use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use crate::operations::Progress;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransferState {
    Queued,
    Running,
    Paused,
    Completed,
    Cancelled,
    Failed,
}

#[derive(Clone, Debug)]
pub struct TransferSnapshot {
    pub id: u64,
    pub label: String,
    pub state: TransferState,
    pub completed_items: usize,
    pub total_items: usize,
    pub bytes: u64,
    pub detail: Option<String>,
}

struct TransferEntry {
    id: u64,
    label: String,
    state: TransferState,
    progress: Arc<Progress>,
    completed_items: Arc<AtomicUsize>,
    total_items: Arc<AtomicUsize>,
    detail: Option<String>,
}

/// Tracks queued and active transfers across the application and enforces the
/// configured maximum concurrent-operation limit.
pub struct TransferQueue {
    inner: Mutex<QueueInner>,
}

struct QueueInner {
    next_id: u64,
    max_concurrent: usize,
    entries: Vec<TransferEntry>,
    waiting: VecDeque<u64>,
}

impl Default for TransferQueue {
    fn default() -> Self {
        Self::new(2)
    }
}

impl TransferQueue {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            inner: Mutex::new(QueueInner {
                next_id: 0,
                max_concurrent: max_concurrent.clamp(1, 8),
                entries: Vec::new(),
                waiting: VecDeque::new(),
            }),
        }
    }

    pub fn set_max_concurrent(&self, limit: usize) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.max_concurrent = limit.clamp(1, 8);
        }
    }

    pub fn max_concurrent(&self) -> usize {
        self.inner.lock().map_or(2, |inner| inner.max_concurrent)
    }

    /// Enqueue a transfer and return `(id, can_start_now, progress, completed, total)`.
    pub fn enqueue(
        &self,
        label: impl Into<String>,
        total: usize,
    ) -> (u64, bool, Arc<Progress>, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let mut inner = self.inner.lock().expect("transfer queue poisoned");
        inner.next_id += 1;
        let id = inner.next_id;
        let running = inner
            .entries
            .iter()
            .filter(|e| matches!(e.state, TransferState::Running | TransferState::Paused))
            .count();
        let can_start = running < inner.max_concurrent;
        let progress = Arc::new(Progress::default());
        let completed = Arc::new(AtomicUsize::new(0));
        let total_items = Arc::new(AtomicUsize::new(total));
        inner.entries.push(TransferEntry {
            id,
            label: label.into(),
            state: if can_start {
                TransferState::Running
            } else {
                TransferState::Queued
            },
            progress: progress.clone(),
            completed_items: completed.clone(),
            total_items: total_items.clone(),
            detail: None,
        });
        if !can_start {
            inner.waiting.push_back(id);
        }
        (id, can_start, progress, completed, total_items)
    }

    pub fn pause(&self, id: u64) {
        if let Ok(mut inner) = self.inner.lock()
            && let Some(entry) = inner.entries.iter_mut().find(|e| e.id == id)
            && entry.state == TransferState::Running
        {
            entry.progress.pause();
            entry.state = TransferState::Paused;
        }
    }

    pub fn resume(&self, id: u64) {
        if let Ok(mut inner) = self.inner.lock()
            && let Some(entry) = inner.entries.iter_mut().find(|e| e.id == id)
            && entry.state == TransferState::Paused
        {
            entry.progress.resume();
            entry.state = TransferState::Running;
        }
    }

    pub fn cancel(&self, id: u64) {
        if let Ok(mut inner) = self.inner.lock() {
            if let Some(entry) = inner.entries.iter_mut().find(|e| e.id == id) {
                entry.progress.cancel();
                if matches!(
                    entry.state,
                    TransferState::Queued | TransferState::Running | TransferState::Paused
                ) {
                    entry.state = TransferState::Cancelled;
                }
            }
            inner.waiting.retain(|&queued| queued != id);
        }
    }

    /// Mark a transfer finished and return the next queued transfer ID that can
    /// now be promoted to `Running`, if any.
    pub fn finish(&self, id: u64, state: TransferState, detail: Option<String>) -> Option<u64> {
        let mut inner = self.inner.lock().expect("transfer queue poisoned");
        if let Some(entry) = inner.entries.iter_mut().find(|e| e.id == id) {
            entry.state = state;
            entry.detail = detail;
        }
        let running = inner
            .entries
            .iter()
            .filter(|e| matches!(e.state, TransferState::Running | TransferState::Paused))
            .count();
        if running < inner.max_concurrent {
            while let Some(next_id) = inner.waiting.pop_front() {
                if let Some(next) = inner.entries.iter_mut().find(|e| e.id == next_id)
                    && next.state == TransferState::Queued
                {
                    next.state = TransferState::Running;
                    return Some(next_id);
                }
            }
        }
        None
    }

    pub fn clear_finished(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.entries.retain(|e| {
                matches!(
                    e.state,
                    TransferState::Queued | TransferState::Running | TransferState::Paused
                )
            });
        }
    }

    pub fn snapshots(&self) -> Vec<TransferSnapshot> {
        let Ok(inner) = self.inner.lock() else {
            return Vec::new();
        };
        inner
            .entries
            .iter()
            .map(|entry| TransferSnapshot {
                id: entry.id,
                label: entry.label.clone(),
                state: entry.state,
                completed_items: entry.completed_items.load(Ordering::Relaxed),
                total_items: entry.total_items.load(Ordering::Relaxed),
                bytes: entry.progress.bytes(),
                detail: entry.detail.clone(),
            })
            .collect()
    }

    pub fn has_active(&self) -> bool {
        self.inner.lock().is_ok_and(|inner| {
            inner.entries.iter().any(|e| {
                matches!(
                    e.state,
                    TransferState::Queued | TransferState::Running | TransferState::Paused
                )
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_enforces_concurrency_limit_and_pause_resume() {
        let queue = TransferQueue::new(1);
        let (id1, start1, progress1, _, _) = queue.enqueue("Copy A", 5);
        let (id2, start2, _, _, _) = queue.enqueue("Copy B", 3);
        assert!(start1);
        assert!(!start2);

        queue.pause(id1);
        assert!(progress1.is_paused());
        assert_eq!(queue.snapshots()[0].state, TransferState::Paused);

        queue.resume(id1);
        assert!(!progress1.is_paused());
        assert_eq!(queue.snapshots()[0].state, TransferState::Running);

        let next = queue.finish(id1, TransferState::Completed, None);
        assert_eq!(next, Some(id2));
        assert_eq!(queue.snapshots()[1].state, TransferState::Running);
    }
}
