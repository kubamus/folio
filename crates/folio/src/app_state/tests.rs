//! Tests of [`AppState`] with a real (temporary) settings folder and the
//! deterministic GPUI test scheduler, so debounce timers and the background
//! writer run without sleeping.

use std::{
    ffi::OsString,
    fs,
    future::Future,
    path::{Path, PathBuf},
    sync::Arc,
    task::{Context, Wake, Waker},
    time::Duration,
};

use folio_core::{
    journal::{Journal, JournalItem, JournalItemStatus, JournalOpKind},
    state::{FolderPreferences, LayoutMode, PaneSession, TabSession, WindowSession},
    store::{self, Document},
};
use gpui_kit::{TestAppContext, WindowId};
use tempfile::tempdir;

use super::{AppState, LoadedState, StateFile, state_folder};

fn install(folder: &Path, cx: &mut TestAppContext) {
    let loaded = LoadedState::read(Some(folder.to_owned()));
    cx.update(|cx| AppState::install(loaded, cx));
}

/// Runs timers that would fire within `milliseconds` and the writer behind them.
fn settle(cx: &mut TestAppContext, milliseconds: u64) {
    cx.executor()
        .advance_clock(Duration::from_millis(milliseconds));
    cx.run_until_parked();
}

fn notices(cx: &mut TestAppContext) -> Vec<String> {
    cx.read(|cx| AppState::get(cx).unwrap().notices.clone())
}

fn window_with_tab(path: &str) -> WindowSession {
    WindowSession {
        tabs: vec![TabSession {
            primary: PaneSession::single(PathBuf::from(path)),
            secondary: None,
            active_pane: 0,
        }],
        active_tab: 0,
    }
}

fn saved_window_paths(folder: &Path) -> Vec<String> {
    LoadedState::read(Some(folder.to_owned()))
        .session()
        .windows
        .iter()
        .map(|window| {
            window.tabs[0]
                .primary
                .active_path()
                .unwrap()
                .display()
                .to_string()
        })
        .collect()
}

fn saved_session(folder: &Path) -> folio_core::state::SessionState {
    store::read_document(folder).unwrap()
}

fn grid() -> FolderPreferences {
    FolderPreferences {
        layout: LayoutMode::Grid,
        ..FolderPreferences::default()
    }
}

#[test]
fn the_state_folder_honours_the_environment_override() {
    let platform = Some(PathBuf::from("platform"));
    assert_eq!(
        state_folder(Some(OsString::from("custom")), platform.clone()),
        Some(PathBuf::from("custom"))
    );
    assert_eq!(
        state_folder(None, platform.clone()),
        Some(PathBuf::from("platform").join("Folio"))
    );
    assert_eq!(
        state_folder(Some(OsString::new()), platform),
        Some(PathBuf::from("platform").join("Folio")),
        "an empty override counts as unset"
    );
    assert_eq!(state_folder(None, None), None);
}

#[gpui_kit::test]
async fn without_a_folder_nothing_is_ever_written(cx: &mut TestAppContext) {
    cx.update(AppState::ensure);
    cx.update(|cx| {
        AppState::update(cx, |state| state.settings.compact_mode = true);
        AppState::save_settings(cx);
        AppState::record_recent(PathBuf::from("/a"), true, cx);
        AppState::resume_session_saving(cx);
        AppState::set_window_session(WindowId::from(1), window_with_tab("/a"), cx);
    });
    cx.update(AppState::flush).await;
    assert!(cx.read(AppState::folder).is_none());
}

#[gpui_kit::test]
async fn settings_are_written_promptly_and_with_their_version(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    cx.update(|cx| {
        AppState::update(cx, |state| state.settings.compact_mode = true);
        AppState::save_settings(cx);
    });
    cx.run_until_parked();

    let text = fs::read_to_string(folder.path().join("settings.json")).unwrap();
    assert!(text.contains("\"version\": 1"));
    assert!(
        LoadedState::read(Some(folder.path().to_owned()))
            .settings()
            .compact_mode
    );
}

#[gpui_kit::test]
async fn frequent_changes_are_saved_after_the_debounce_not_before(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    cx.update(|cx| AppState::record_recent(PathBuf::from("/first"), true, cx));
    settle(cx, 100);
    assert!(!folder.path().join("recent.json").exists());
    settle(cx, 500);
    assert!(folder.path().join("recent.json").exists());
}

#[gpui_kit::test]
async fn a_burst_of_changes_writes_the_final_state_once(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    for index in 0..5 {
        cx.update(|cx| {
            AppState::record_recent(PathBuf::from(format!("/folder-{index}")), true, cx)
        });
        settle(cx, 50);
    }
    settle(cx, 1000);

    let saved = LoadedState::read(Some(folder.path().to_owned()));
    assert_eq!(saved.recent.items().len(), 5);
    assert_eq!(saved.recent.items()[0].path, Path::new("/folder-4"));
    let files: Vec<_> = fs::read_dir(folder.path()).unwrap().collect();
    assert_eq!(files.len(), 1, "only recent.json remains");
}

#[gpui_kit::test]
async fn clearing_recents_empties_the_file_immediately(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    cx.update(|cx| AppState::record_recent(PathBuf::from("/a"), true, cx));
    cx.update(AppState::flush).await;
    assert_eq!(
        LoadedState::read(Some(folder.path().to_owned()))
            .recent
            .items()
            .len(),
        1
    );

    cx.update(AppState::clear_recent);
    cx.run_until_parked();
    assert!(
        LoadedState::read(Some(folder.path().to_owned()))
            .recent
            .items()
            .is_empty()
    );
}

#[gpui_kit::test]
async fn dismissing_recovery_writes_the_journal_immediately(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    let mut journal = Journal::default();
    journal.begin_batch(
        "Copy",
        vec![JournalItem {
            kind: JournalOpKind::Copy,
            source: "/a".into(),
            destination: "/b".into(),
            status: JournalItemStatus::InProgress,
        }],
    );
    journal.save(folder.path()).unwrap();
    install(folder.path(), cx);
    assert_eq!(
        cx.read(|cx| AppState::get(cx).unwrap().interrupted_batches.len()),
        1
    );

    cx.update(AppState::dismiss_recovery);
    cx.run_until_parked();
    assert!(
        Journal::load(folder.path())
            .unwrap()
            .interrupted_batches()
            .is_empty()
    );
}

#[gpui_kit::test]
async fn folder_preferences_are_saved_with_the_folders_recency(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    cx.update(|cx| {
        AppState::save_folder_preferences(Path::new("/photos"), grid(), cx);
        assert_eq!(
            AppState::folder_preferences_for(Path::new("/photos"), cx),
            grid()
        );
    });
    cx.update(AppState::flush).await;
    let saved = LoadedState::read(Some(folder.path().to_owned()));
    assert_eq!(saved.folder_prefs.get(Path::new("/photos")), Some(grid()));
}

#[gpui_kit::test]
async fn flush_waits_for_a_write_that_is_already_in_flight(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    // A clear is handed to the writer right away and leaves nothing in
    // `unsaved`, so only the writer's barrier can make flush wait for it.
    cx.update(|cx| {
        AppState::record_recent(PathBuf::from("/a"), true, cx);
        AppState::clear_recent(cx);
    });
    cx.update(AppState::flush).await;

    assert!(
        LoadedState::read(Some(folder.path().to_owned()))
            .recent
            .items()
            .is_empty()
    );
    assert!(folder.path().join("recent.json").exists());
}

#[gpui_kit::test]
async fn an_older_snapshot_never_overwrites_a_newer_one(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    for compact in [true, false, true, false] {
        cx.update(|cx| {
            AppState::update(cx, |state| state.settings.compact_mode = compact);
            AppState::save_settings(cx);
        });
    }
    cx.update(AppState::flush).await;
    assert!(
        !LoadedState::read(Some(folder.path().to_owned()))
            .settings()
            .compact_mode
    );
}

#[gpui_kit::test]
async fn two_windows_are_saved_and_restored_together(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    cx.update(|cx| {
        AppState::resume_session_saving(cx);
        AppState::set_window_session(WindowId::from(1), window_with_tab("/first"), cx);
        AppState::set_window_session(WindowId::from(2), window_with_tab("/second"), cx);
    });
    cx.update(AppState::flush).await;
    assert_eq!(saved_window_paths(folder.path()), ["/first", "/second"]);

    // A change in one window keeps the other window's tabs.
    cx.update(|cx| {
        AppState::set_window_session(WindowId::from(2), window_with_tab("/second/inner"), cx)
    });
    cx.update(AppState::flush).await;
    assert_eq!(
        saved_window_paths(folder.path()),
        ["/first", "/second/inner"]
    );
}

#[gpui_kit::test]
async fn closing_a_window_while_others_remain_removes_it_from_the_session(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    cx.update(|cx| {
        AppState::resume_session_saving(cx);
        AppState::set_window_session(WindowId::from(1), window_with_tab("/first"), cx);
        AppState::set_window_session(WindowId::from(2), window_with_tab("/second"), cx);
        AppState::window_closed(WindowId::from(1), true, cx);
    });
    cx.update(AppState::flush).await;

    assert_eq!(saved_window_paths(folder.path()), ["/second"]);
    assert!(
        !saved_session(folder.path()).clean_shutdown,
        "the app is still running"
    );
}

#[gpui_kit::test]
async fn closing_the_last_window_keeps_it_and_marks_a_clean_shutdown(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    cx.update(|cx| {
        AppState::resume_session_saving(cx);
        AppState::set_window_session(WindowId::from(7), window_with_tab("/work"), cx);
    });
    cx.update(AppState::flush).await;
    assert!(!saved_session(folder.path()).clean_shutdown);

    cx.update(|cx| {
        // No other window remains, so the app is quitting.
        AppState::window_closed(WindowId::from(7), false, cx);
        AppState::prepare_to_quit(cx)
    })
    .await;

    let session = saved_session(folder.path());
    assert!(session.clean_shutdown);
    assert!(!session.crashed_previously());
    assert_eq!(saved_window_paths(folder.path()), ["/work"]);
}

/// Polls `future` on the current thread until it is ready, like the blocking
/// wait GPUI does on quit, except that no foreground task can run meanwhile.
fn block_on_without_foreground_tasks(future: impl Future<Output = ()>) {
    struct WakeThread(std::thread::Thread);
    impl Wake for WakeThread {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(WakeThread(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    while future.as_mut().poll(&mut context).is_pending() {
        std::thread::park();
    }
}

#[gpui_kit::test]
async fn the_quit_observer_finishes_when_only_the_writer_is_running(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    cx.update(|cx| {
        AppState::resume_session_saving(cx);
        AppState::set_window_session(WindowId::from(1), window_with_tab("/work"), cx);
        AppState::record_recent(PathBuf::from("/last"), true, cx);
    });
    // Both files are still waiting for their debounce.
    assert!(!folder.path().join("recent.json").exists());

    let observer_future = cx.update(AppState::flush_for_quit);
    // Sending to the writer must not need the app: another thread waits.
    let (finished, finished_receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        block_on_without_foreground_tasks(observer_future);
        let _ = finished.send(());
    });
    // The writer is a background task. The test scheduler runs it here.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while finished_receiver.try_recv().is_err() {
        assert!(
            std::time::Instant::now() < deadline,
            "the quit observer never finished"
        );
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(1));
    }

    assert_eq!(
        LoadedState::read(Some(folder.path().to_owned()))
            .recent
            .items()
            .len(),
        1
    );
    let session = saved_session(folder.path());
    assert!(session.clean_shutdown, "quitting ends the session in order");
    assert_eq!(saved_window_paths(folder.path()), ["/work"]);
}

#[gpui_kit::test]
async fn quitting_after_the_last_window_closed_does_not_write_the_session_again(
    cx: &mut TestAppContext,
) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    cx.update(|cx| {
        AppState::resume_session_saving(cx);
        AppState::set_window_session(WindowId::from(7), window_with_tab("/work"), cx);
    });
    cx.update(|cx| {
        AppState::window_closed(WindowId::from(7), false, cx);
        AppState::prepare_to_quit(cx)
    })
    .await;
    assert!(saved_session(folder.path()).clean_shutdown);

    // Anything written to the file from now on would overwrite this marker.
    let marker = b"not written by folio";
    fs::write(folder.path().join("session.json"), marker).unwrap();
    let observer_future = cx.update(AppState::flush_for_quit);
    observer_future.await;

    assert_eq!(
        fs::read(folder.path().join("session.json")).unwrap(),
        marker
    );

    // A change after the close means the app is running again: the next quit
    // writes the session once more.
    cx.update(|cx| AppState::set_window_session(WindowId::from(8), window_with_tab("/other"), cx));
    cx.update(AppState::flush_for_quit).await;
    assert!(saved_session(folder.path()).clean_shutdown);
}

#[gpui_kit::test]
async fn a_window_that_closed_while_the_app_kept_running_is_forgotten(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    cx.update(|cx| {
        AppState::resume_session_saving(cx);
        AppState::set_window_session(WindowId::from(1), window_with_tab("/closed"), cx);
    });
    cx.update(AppState::prepare_to_quit).await;
    assert!(saved_session(folder.path()).clean_shutdown);

    // A file handed to Folio opened a window before the app quit, so the
    // closed window is dropped and the session says the app is running.
    cx.update(|cx| AppState::window_closed(WindowId::from(1), true, cx));
    cx.update(AppState::flush).await;
    let session = saved_session(folder.path());
    assert!(session.windows.is_empty());
    assert!(!session.clean_shutdown);
}

#[gpui_kit::test]
async fn a_running_session_that_never_quit_counts_as_a_crash(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    cx.update(|cx| {
        AppState::resume_session_saving(cx);
        AppState::set_window_session(WindowId::from(1), window_with_tab("/work"), cx);
    });
    cx.update(AppState::flush).await;

    assert!(
        LoadedState::read(Some(folder.path().to_owned()))
            .session()
            .crashed_previously()
    );
}

#[gpui_kit::test]
async fn the_previous_session_is_kept_until_every_window_is_restored(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    folio_core::state::SessionState {
        clean_shutdown: true,
        windows: vec![window_with_tab("/a"), window_with_tab("/b")],
    }
    .save(folder.path())
    .unwrap();
    install(folder.path(), cx);
    // The first restored window reports itself before the second exists.
    cx.update(|cx| AppState::set_window_session(WindowId::from(1), window_with_tab("/a"), cx));
    settle(cx, 2000);
    assert_eq!(saved_window_paths(folder.path()), ["/a", "/b"]);

    cx.update(|cx| {
        AppState::set_window_session(WindowId::from(2), window_with_tab("/b"), cx);
        AppState::resume_session_saving(cx);
    });
    cx.update(AppState::flush).await;
    assert_eq!(saved_window_paths(folder.path()), ["/a", "/b"]);
    assert!(!saved_session(folder.path()).clean_shutdown);
}

#[gpui_kit::test]
async fn quitting_writes_what_is_still_waiting_for_its_debounce(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    cx.update(|cx| AppState::record_recent(PathBuf::from("/last"), true, cx));
    cx.update(AppState::prepare_to_quit).await;

    assert_eq!(
        LoadedState::read(Some(folder.path().to_owned()))
            .recent
            .items()
            .len(),
        1
    );
}

#[gpui_kit::test]
async fn a_newer_version_of_a_file_is_never_overwritten(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    let original = br#"{"version":99,"compact_mode":true}"#;
    fs::write(folder.path().join("settings.json"), original).unwrap();
    let journal_original = br#"{"version":99,"next_id":4}"#;
    fs::write(folder.path().join("journal.json"), journal_original).unwrap();
    install(folder.path(), cx);

    let shown = notices(cx);
    assert_eq!(shown.len(), 2);
    assert!(shown.iter().all(|notice| notice.contains("newer version")));
    assert!(!cx.read(|cx| AppState::get(cx).unwrap().settings.compact_mode));

    cx.update(|cx| {
        AppState::update(cx, |state| state.settings.default_descending = true);
        AppState::save_settings(cx);
        AppState::dismiss_recovery(cx);
    });
    cx.update(AppState::flush).await;
    settle(cx, 5000);

    assert_eq!(
        fs::read(folder.path().join("settings.json")).unwrap(),
        original
    );
    assert_eq!(
        fs::read(folder.path().join("journal.json")).unwrap(),
        journal_original
    );
}

#[gpui_kit::test]
async fn a_damaged_file_is_set_aside_with_a_notice_and_replaced_on_the_next_save(
    cx: &mut TestAppContext,
) {
    let folder = tempdir().unwrap();
    fs::write(folder.path().join("journal.json"), b"{ truncated").unwrap();
    install(folder.path(), cx);
    let shown = notices(cx);
    assert_eq!(shown.len(), 1);
    assert!(shown[0].contains("journal.json.corrupt-"));

    cx.update(AppState::dismiss_recovery);
    cx.run_until_parked();

    let backups: Vec<_> = fs::read_dir(folder.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("journal.json.corrupt-"))
        .collect();
    assert_eq!(backups.len(), 1);
    assert_eq!(
        fs::read(folder.path().join(&backups[0])).unwrap(),
        b"{ truncated"
    );
    assert!(Journal::load(folder.path()).is_ok());
}

#[gpui_kit::test]
async fn an_unreadable_file_is_not_replaced_and_the_user_is_told(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    // A directory where the file should be: reading fails but is no “missing”.
    fs::create_dir(folder.path().join("recent.json")).unwrap();
    install(folder.path(), cx);
    assert_eq!(notices(cx).len(), 1);

    cx.update(|cx| AppState::record_recent(PathBuf::from("/a"), true, cx));
    cx.update(AppState::flush).await;
    settle(cx, 5000);
    assert!(folder.path().join("recent.json").is_dir());
}

#[gpui_kit::test]
async fn a_failed_write_is_reported_once_kept_pending_and_retried(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    install(folder.path(), cx);
    // A directory in the way makes replacing recent.json fail.
    fs::create_dir(folder.path().join("recent.json")).unwrap();

    cx.update(|cx| AppState::record_recent(PathBuf::from("/a"), true, cx));
    settle(cx, 600);
    assert_eq!(notices(cx).len(), 1);
    assert!(notices(cx)[0].contains("Couldn’t save recent items"));
    settle(cx, 10_000);
    assert_eq!(notices(cx).len(), 1, "one notice per outage");

    fs::remove_dir(folder.path().join("recent.json")).unwrap();
    settle(cx, 10_000);
    assert_eq!(
        LoadedState::read(Some(folder.path().to_owned()))
            .recent
            .items()
            .len(),
        1
    );
}

#[gpui_kit::test]
async fn notices_can_be_dismissed(cx: &mut TestAppContext) {
    let folder = tempdir().unwrap();
    fs::write(folder.path().join("settings.json"), b"nope").unwrap();
    install(folder.path(), cx);
    assert_eq!(notices(cx).len(), 1);
    cx.update(AppState::dismiss_notices);
    assert!(notices(cx).is_empty());
}

#[test]
fn reading_the_state_removes_old_temporary_files_only() {
    let folder = tempdir().unwrap();
    store::write_atomic(folder.path(), "settings.json", b"{}").unwrap();
    let stale = folder.path().join(".folio-write-stale");
    let fresh = folder.path().join(".folio-write-fresh");
    fs::write(&stale, b"x").unwrap();
    fs::write(&fresh, b"x").unwrap();
    fs::File::options()
        .write(true)
        .open(&stale)
        .unwrap()
        .set_modified(std::time::SystemTime::now() - Duration::from_secs(3600))
        .unwrap();

    LoadedState::read(Some(folder.path().to_owned()));

    assert!(!stale.exists());
    assert!(fresh.exists());
}

#[test]
fn every_state_file_has_a_distinct_name() {
    let names = [
        StateFile::Settings,
        StateFile::FolderPreferences,
        StateFile::Recent,
        StateFile::Session,
        StateFile::Journal,
        StateFile::SavedSearches,
        StateFile::Connections,
    ]
    .map(StateFile::file_name);
    let mut unique = names.to_vec();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), names.len());
    assert_eq!(
        StateFile::Session.file_name(),
        folio_core::state::SessionState::FILE_NAME
    );
}
