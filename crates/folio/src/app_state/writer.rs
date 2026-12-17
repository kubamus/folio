//! The single background task that writes state files.
//!
//! One task owns every write, so a later save of a file can never be
//! overtaken by an earlier one. Requests that pile up while a write is in
//! progress are coalesced: only the newest revision of each file is encoded
//! and written.

use std::{collections::HashMap, io, path::Path, path::PathBuf};

use async_channel::{Receiver, Sender};
use folio_core::store;

use super::StateFile;

/// Delivers `Ok(())` once the content is on disk, or when a newer revision of
/// the same file replaced this one before it was written.
pub(super) type WriteReply = Sender<Result<(), String>>;

/// Turns a snapshot of a document into file content. It runs on the writer
/// thread, so serializing never delays the UI, and it is skipped entirely for
/// a revision that a newer one replaced.
pub(super) type EncodeDocument = Box<dyn FnOnce() -> io::Result<Vec<u8>> + Send>;

pub(super) struct WriteRequest {
    pub file: StateFile,
    pub encode: EncodeDocument,
    pub reply: WriteReply,
}

pub(super) enum WriterMessage {
    Write(WriteRequest),
    /// Answered after every request sent before it has been written (or has
    /// failed). Lets a caller wait for writes it no longer holds a reply for,
    /// including the one that is in flight right now.
    Barrier(Sender<()>),
}

/// Writes requests until every sender is dropped.
pub(super) async fn run(folder: PathBuf, messages: Receiver<WriterMessage>) {
    while let Ok(first) = messages.recv().await {
        write_pending(&folder, first, &messages);
    }
}

/// Handles `first` plus everything already queued behind it.
fn write_pending(folder: &Path, first: WriterMessage, messages: &Receiver<WriterMessage>) {
    let mut writes = Vec::new();
    let mut barriers = Vec::new();
    let mut queue = vec![first];
    while let Ok(next) = messages.try_recv() {
        queue.push(next);
    }
    for message in queue {
        match message {
            WriterMessage::Write(request) => writes.push(request),
            WriterMessage::Barrier(reply) => barriers.push(reply),
        }
    }
    let (latest, superseded) = coalesce(writes);
    for request in superseded {
        let _ = request.reply.try_send(Ok(()));
    }
    for request in latest {
        let result = (request.encode)()
            .and_then(|bytes| store::write_atomic(folder, request.file.file_name(), &bytes))
            .map_err(|error| error.to_string());
        let _ = request.reply.try_send(result);
    }
    for barrier in barriers {
        let _ = barrier.try_send(());
    }
}

/// Splits requests into the newest one per file (in first-seen file order)
/// and the older requests that it replaces.
fn coalesce(batch: Vec<WriteRequest>) -> (Vec<WriteRequest>, Vec<WriteRequest>) {
    let mut newest: Vec<WriteRequest> = Vec::new();
    let mut position_of_file: HashMap<StateFile, usize> = HashMap::new();
    let mut superseded = Vec::new();
    for request in batch {
        match position_of_file.get(&request.file) {
            Some(&position) => superseded.push(std::mem::replace(&mut newest[position], request)),
            None => {
                position_of_file.insert(request.file, newest.len());
                newest.push(request);
            }
        }
    }
    (newest, superseded)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::*;

    fn request(file: StateFile, text: &str) -> (WriteRequest, Receiver<Result<(), String>>) {
        let (reply, done) = async_channel::bounded(1);
        let bytes = text.as_bytes().to_vec();
        (
            WriteRequest {
                file,
                encode: Box::new(move || Ok(bytes)),
                reply,
            },
            done,
        )
    }

    fn write(request: WriteRequest) -> WriterMessage {
        WriterMessage::Write(request)
    }

    #[test]
    fn only_the_newest_revision_of_each_file_is_written() {
        let folder = tempdir().unwrap();
        let (sender, receiver) = async_channel::unbounded();
        let (first, first_done) = request(StateFile::Settings, "old");
        let (other, other_done) = request(StateFile::Recent, "recent");
        let (newest, newest_done) = request(StateFile::Settings, "new");
        sender.try_send(write(other)).unwrap();
        sender.try_send(write(newest)).unwrap();

        write_pending(folder.path(), write(first), &receiver);

        assert_eq!(
            fs::read(folder.path().join("settings.json")).unwrap(),
            b"new"
        );
        assert_eq!(
            fs::read(folder.path().join("recent.json")).unwrap(),
            b"recent"
        );
        // The replaced request is acknowledged, not left waiting forever.
        assert_eq!(first_done.try_recv().unwrap(), Ok(()));
        assert_eq!(newest_done.try_recv().unwrap(), Ok(()));
        assert_eq!(other_done.try_recv().unwrap(), Ok(()));
    }

    #[test]
    fn an_older_revision_can_never_overwrite_a_newer_one() {
        let folder = tempdir().unwrap();
        let (sender, receiver) = async_channel::unbounded();
        // Requests are handled in the order they were queued, whichever batch
        // they land in: the second batch holds the newer revision.
        let (older, _older_done) = request(StateFile::Session, "older");
        write_pending(folder.path(), write(older), &receiver);
        let (newer, _newer_done) = request(StateFile::Session, "newer");
        sender.try_send(write(newer)).unwrap();
        let queued = receiver.try_recv().unwrap();
        write_pending(folder.path(), queued, &receiver);

        assert_eq!(
            fs::read(folder.path().join("session.json")).unwrap(),
            b"newer"
        );
    }

    #[test]
    fn a_failed_write_is_reported_and_keeps_the_previous_file() {
        let folder = tempdir().unwrap();
        // Make the target unreplaceable: a directory cannot be overwritten.
        fs::create_dir(folder.path().join("settings.json")).unwrap();
        let (sender, receiver) = async_channel::unbounded::<WriterMessage>();
        let (failing, done) = request(StateFile::Settings, "new");
        let (healthy, healthy_done) = request(StateFile::Recent, "fine");
        sender.try_send(write(healthy)).unwrap();

        write_pending(folder.path(), write(failing), &receiver);

        assert!(done.try_recv().unwrap().is_err());
        assert_eq!(healthy_done.try_recv().unwrap(), Ok(()));
        assert!(folder.path().join("settings.json").is_dir());
        let leftovers: Vec<_> = fs::read_dir(folder.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            leftovers.len(),
            2,
            "no temporary files remain: {leftovers:?}"
        );
    }

    #[test]
    fn requests_for_different_files_keep_their_arrival_order() {
        let (a, _a) = request(StateFile::Session, "1");
        let (b, _b) = request(StateFile::Settings, "2");
        let (c, _c) = request(StateFile::Session, "3");
        let (mut latest, superseded) = coalesce(vec![a, b, c]);
        let order: Vec<_> = latest.iter().map(|request| request.file).collect();
        assert_eq!(order, [StateFile::Session, StateFile::Settings]);
        assert_eq!((latest.remove(0).encode)().unwrap(), b"3");
        assert_eq!(superseded.len(), 1);
    }

    #[test]
    fn a_barrier_is_answered_only_after_the_writes_before_it() {
        let folder = tempdir().unwrap();
        let (sender, receiver) = async_channel::unbounded();
        let (first, first_done) = request(StateFile::Settings, "content");
        let (barrier, barrier_done) = async_channel::bounded(1);
        sender.try_send(WriterMessage::Barrier(barrier)).unwrap();

        write_pending(folder.path(), write(first), &receiver);

        assert_eq!(first_done.try_recv().unwrap(), Ok(()));
        assert!(barrier_done.try_recv().is_ok());
        assert_eq!(
            fs::read(folder.path().join("settings.json")).unwrap(),
            b"content"
        );
    }

    #[test]
    fn a_replaced_revision_is_never_encoded() {
        let folder = tempdir().unwrap();
        let (sender, receiver) = async_channel::unbounded();
        let (reply, _done) = async_channel::bounded(1);
        let old = WriteRequest {
            file: StateFile::Settings,
            encode: Box::new(|| panic!("a replaced revision must not be encoded")),
            reply,
        };
        let (newest, _newest_done) = request(StateFile::Settings, "new");
        sender.try_send(write(newest)).unwrap();

        write_pending(folder.path(), write(old), &receiver);

        assert_eq!(
            fs::read(folder.path().join("settings.json")).unwrap(),
            b"new"
        );
    }

    #[test]
    fn an_encoding_failure_is_reported_and_writes_nothing() {
        let folder = tempdir().unwrap();
        let (_sender, receiver) = async_channel::unbounded();
        let (reply, done) = async_channel::bounded(1);
        let failing = WriteRequest {
            file: StateFile::Settings,
            encode: Box::new(|| Err(io::Error::other("too large"))),
            reply,
        };

        write_pending(folder.path(), write(failing), &receiver);

        assert!(done.try_recv().unwrap().is_err());
        assert!(!folder.path().join("settings.json").exists());
    }
}
