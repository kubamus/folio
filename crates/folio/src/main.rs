#![forbid(unsafe_code)]
#![cfg_attr(
    all(windows, not(debug_assertions), not(feature = "native-benchmark")),
    windows_subsystem = "windows"
)]

mod app_state;
mod browser;
mod network_service;
mod search_service;
mod workspace;

use gpui_kit::{
    component::{ActiveTheme, Theme, ThemeMode},
    *,
};
use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
};

use app_state::{AppState, LoadedState};
use workspace::{Quit, Workspace};

// Keep native builds independent of asset files on the developer's machine.
gpui_kit::assets::icon_assets!(
    BrowserAssets,
    [
        ArrowLeft,
        ArrowRight,
        ArrowUp,
        House,
        RefreshCw,
        Search,
        Close,
        Check,
        File,
        Folder,
        Link,
        Plus,
        ChevronRight,
        ChevronDown,
        ChevronUp,
        Ellipsis,
        Copy,
        Scissors,
        ClipboardPaste,
        Trash,
        FolderPlus,
        FilePlus,
        Pencil,
        Undo2,
        Redo2,
        PanelLeft,
        PanelRight,
        Pin,
        Eject,
        HardDrive,
        List,
        LayoutGrid,
        Columns3,
        Info,
        Star,
        ArrowDown,
        Image,
        CircleX,
        Cloud,
        Download,
        FolderSearch,
        Network,
        Server,
        TriangleAlert,
        Unplug
    ]
);

fn main() {
    #[cfg(feature = "native-benchmark")]
    browser::probe::mark_launch();
    // Folio quits itself, after saving (see `handle_window_closed`). With the
    // default mode GPUI would quit the moment the last window closes on
    // Windows and Linux, before the session had been written.
    let app = gpui_kit::application()
        .with_assets(BrowserAssets)
        .with_quit_mode(QuitMode::Explicit);
    let (sender, urls) = async_channel::unbounded();
    app.on_open_urls(move |events| {
        for value in events {
            if let Some(path) = parse_file_url(&value) {
                let _ = sender.try_send(path);
            }
        }
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        #[cfg(target_os = "macos")]
        cx.activate(true);
        apply_appearance(Appearance::System, None, cx);
        browser::bind_keys(cx);
        workspace::bind_keys(cx);
        browser::set_menus(cx);
        cx.on_window_closed(handle_window_closed).detach();
        install_quit_action(|cx| cx.quit(), cx);

        // Saved state is read before any window opens, so the first window
        // already has its settings and the right startup plan.
        let startup = cx.background_spawn(async {
            let home = env::home_dir()
                .or_else(|| env::current_dir().ok())
                .unwrap_or_default();
            let paths: Vec<_> = env::args_os()
                .skip(1)
                .map(PathBuf::from)
                .map(|path| std::path::absolute(&path).unwrap_or(path))
                .collect();
            let saved_state = LoadedState::read(AppState::state_folder_from_environment());
            (home, paths, saved_state)
        });
        cx.spawn(async move |cx| {
            let (home, mut paths, saved_state) = startup.await;
            paths.extend(std::iter::from_fn(|| urls.try_recv().ok()));
            let restore_windows = if paths.is_empty()
                && saved_state.settings().startup_behavior
                    == folio_core::state::StartupBehavior::RestoreSession
            {
                saved_state.session().windows.clone()
            } else {
                Vec::new()
            };
            cx.update(|cx| {
                AppState::install(saved_state, cx);
                search_service::SearchService::configure(cx);
                network_service::NetworkService::start_monitoring(cx);
            });
            if restore_windows.is_empty() {
                if paths.is_empty() {
                    paths.push(home.clone());
                }
                let opening: Vec<_> = paths
                    .into_iter()
                    .map(|path| cx.update(|cx| open_location(home.clone(), path, cx)))
                    .collect();
                let mut opened_windows = 0;
                for window in opening {
                    if window.await {
                        opened_windows += 1;
                    }
                }
                cx.update(|cx| open_home_if_nothing_opened(opened_windows, home.clone(), cx))
                    .await;
                cx.update(AppState::resume_session_saving);
            } else {
                let opening: Vec<_> = restore_windows
                    .into_iter()
                    .map(|window_session| {
                        cx.update(|cx| open_window_from_session(home.clone(), window_session, cx))
                    })
                    .collect();
                let mut opened_windows = 0;
                let mut failed_windows = 0;
                for window in opening {
                    if window.await {
                        opened_windows += 1;
                    } else {
                        failed_windows += 1;
                    }
                }
                if failed_windows > 0 {
                    cx.update(|cx| report_failed_restores(failed_windows, cx));
                }
                cx.update(|cx| open_home_if_nothing_opened(opened_windows, home.clone(), cx))
                    .await;
                cx.update(AppState::resume_session_saving);
            }
            while let Ok(path) = urls.recv().await {
                cx.update(|cx| open_location(home.clone(), path, cx))
                    .detach();
            }
        })
        .detach();
    });
}

/// Tells the user that some windows of the previous session are gone. They
/// are dropped from the saved session once saving resumes.
fn report_failed_restores(failed_windows: usize, cx: &mut App) {
    AppState::report_problem(
        if failed_windows == 1 {
            "A window from the previous session couldn’t be reopened.".to_owned()
        } else {
            format!("{failed_windows} windows from the previous session couldn’t be reopened.")
        },
        cx,
    );
}

/// Without a window the process would sit invisible, because the app only
/// quits explicitly. When every window that should have opened at startup
/// failed, opens one at the home folder instead, and quits if even that fails.
fn open_home_if_nothing_opened(opened_windows: usize, home: PathBuf, cx: &mut App) -> Task<()> {
    if opened_windows > 0 {
        return Task::ready(());
    }
    let opening = open_window_at(home.clone(), home, None, cx);
    cx.spawn(async move |cx| {
        if !opening.await {
            cx.update(|cx| cx.quit());
        }
    })
}

/// Handles the Quit action. `quit` ends the app; tests pass their own.
fn install_quit_action(quit: fn(&mut App), cx: &mut App) {
    cx.on_action(move |_: &Quit, cx| quit_after_saving(quit, cx));
}

/// Quits after saving, unless a window is in the middle of an operation:
/// closing such a window is refused too, so quitting is as well. The check is
/// repeated once the save is done, because an operation can start while the
/// writer is busy.
fn quit_after_saving(quit: fn(&mut App), cx: &mut App) {
    if workspace::any_window_busy(cx) {
        return;
    }
    let saved = AppState::prepare_to_quit(cx);
    cx.spawn(async move |cx| {
        saved.await;
        cx.update(|cx| {
            if workspace::any_window_busy(cx) {
                AppState::cancel_quit(cx);
            } else {
                quit(cx);
            }
        });
    })
    .detach();
}

/// A window closed. While other windows remain, only they are saved. The last
/// window closing ends the app: its tabs stay in the saved session, and
/// everything pending (including writes already in flight) is written before
/// quitting, because the quit handlers themselves only get a fraction of a
/// second. This is the only place that quits after a window closes: the app
/// uses [`QuitMode::Explicit`].
fn handle_window_closed(cx: &mut App, window_id: WindowId) {
    let last_window = cx.windows().is_empty();
    AppState::window_closed(window_id, !last_window, cx);
    if !last_window {
        return;
    }
    let saved = AppState::prepare_to_quit(cx);
    cx.spawn(async move |cx| {
        saved.await;
        cx.update(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            } else {
                // A window opened meanwhile (a file handed to Folio) keeps the
                // app running, so the closed window no longer belongs to it.
                AppState::window_closed(window_id, true, cx);
            }
        });
    })
    .detach();
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum Appearance {
    #[default]
    System,
    Light,
    Dark,
}

impl Global for Appearance {}

pub(crate) fn appearance(cx: &App) -> Appearance {
    cx.try_global::<Appearance>().copied().unwrap_or_default()
}

pub(crate) fn apply_appearance(mode: Appearance, window: Option<&mut Window>, cx: &mut App) {
    cx.set_global(mode);
    match mode {
        Appearance::System => Theme::sync_system_appearance(window, cx),
        Appearance::Light => Theme::change(ThemeMode::Light, window, cx),
        Appearance::Dark => Theme::change(ThemeMode::Dark, window, cx),
    }
    sync_accent(cx);
}

fn sync_accent(cx: &mut App) {
    if let Some(color) = folio_platform::accent_rgb() {
        Theme::update(cx, |theme| theme.colors.ring = rgb(color).into());
    }
}

fn parse_file_url(value: &str) -> Option<PathBuf> {
    url::Url::parse(value).ok()?.to_file_path().ok()
}

fn resolve_launch_target(path: PathBuf, home: &Path) -> (PathBuf, Option<OsString>) {
    if std::fs::symlink_metadata(&path).is_ok_and(|info| info.is_file()) {
        let folder = path.parent().unwrap_or(home).to_owned();
        (folder, path.file_name().map(ToOwned::to_owned))
    } else {
        (path, None)
    }
}

/// Opens a window for a file or folder given to the app. Resolves to whether
/// a window opened.
fn open_location(home: PathBuf, path: PathBuf, cx: &mut App) -> Task<bool> {
    let fallback = home.clone();
    let work = cx.background_spawn(async move { resolve_launch_target(path, &fallback) });
    cx.spawn(async move |cx| {
        let (folder, selected) = work.await;
        cx.update(|cx| open_window_at(home, folder, selected, cx))
            .await
    })
}

fn open_browser(home: PathBuf, path: PathBuf, cx: &mut App) {
    open_window_at(home, path, None, cx).detach();
}

fn new_window_options(cx: &App) -> WindowOptions {
    let rem = cx.theme().font_size;
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(rem * 60., rem * 39.),
            cx,
        ))),
        window_min_size: Some(size(rem * 46., rem * 22.)),
        ..Default::default()
    }
}

fn open_window_from_session(
    home: PathBuf,
    session: folio_core::state::WindowSession,
    cx: &mut App,
) -> Task<bool> {
    let options = new_window_options(cx);
    let opening = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| Workspace::from_session(home, session, window, cx))
    });
    cx.spawn(async move |_| match opening.await {
        Ok(_) => true,
        Err(error) => {
            eprintln!("Could not reopen a window: {error:#}");
            false
        }
    })
}

fn open_window_at(
    home: PathBuf,
    path: PathBuf,
    selected: Option<std::ffi::OsString>,
    cx: &mut App,
) -> Task<bool> {
    let options = new_window_options(cx);
    let opening = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| {
            let workspace = Workspace::new(home, path, window, cx);
            if let Some(name) = selected {
                workspace.reveal(name, cx);
            }
            workspace
        })
    });
    cx.spawn(async move |_| match opening.await {
        Ok(_) => true,
        Err(error) => {
            eprintln!("Could not open a window: {error:#}");
            false
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{open_home_if_nothing_opened, parse_file_url, resolve_launch_target};
    use gpui_kit::TestAppContext;
    use tempfile::tempdir;

    #[gpui_kit::test]
    async fn a_home_window_opens_only_when_no_startup_window_opened(cx: &mut TestAppContext) {
        let home = tempdir().unwrap();
        cx.update(gpui_kit::init);

        cx.update(|cx| open_home_if_nothing_opened(1, home.path().to_owned(), cx))
            .await;
        assert_eq!(cx.update(|cx| cx.windows().len()), 0);

        cx.update(|cx| open_home_if_nothing_opened(0, home.path().to_owned(), cx))
            .await;
        assert_eq!(cx.update(|cx| cx.windows().len()), 1);
    }

    #[test]
    fn launch_target_reveals_files_and_opens_folders() {
        let root = tempdir().unwrap();
        let file = root.path().join("report.txt");
        std::fs::write(&file, b"ok").unwrap();
        let (folder, selected) = resolve_launch_target(file, root.path());
        assert_eq!(folder, root.path());
        assert_eq!(
            selected.as_deref(),
            Some(std::ffi::OsStr::new("report.txt"))
        );

        let (folder, selected) = resolve_launch_target(root.path().to_owned(), root.path());
        assert_eq!(folder, root.path());
        assert!(selected.is_none());
    }

    #[test]
    fn file_url_parsing_accepts_local_paths_and_rejects_other_schemes() {
        let root = tempdir().unwrap();
        let url = url::Url::from_directory_path(root.path()).unwrap();
        assert_eq!(parse_file_url(url.as_str()).as_deref(), Some(root.path()));
        assert!(parse_file_url("https://example.com/folder").is_none());
        assert!(parse_file_url("not a url").is_none());
    }
}
