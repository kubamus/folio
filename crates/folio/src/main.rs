#![forbid(unsafe_code)]
#![cfg_attr(
    all(windows, not(debug_assertions), not(feature = "native-benchmark")),
    windows_subsystem = "windows"
)]

mod app_state;
mod browser;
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

use workspace::Workspace;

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
        CircleX
    ]
);

fn main() {
    #[cfg(feature = "native-benchmark")]
    browser::probe::mark_launch();
    let app = gpui_kit::application().with_assets(BrowserAssets);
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
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let locations = cx.background_spawn(async {
            let home = env::home_dir()
                .or_else(|| env::current_dir().ok())
                .unwrap_or_default();
            let paths: Vec<_> = env::args_os()
                .skip(1)
                .map(PathBuf::from)
                .map(|path| std::path::absolute(&path).unwrap_or(path))
                .collect();
            let state = app_state::AppState::load_from(app_state::AppState::default_config_dir());
            (home, paths, state)
        });
        cx.spawn(async move |cx| {
            let (home, mut paths, state) = locations.await;
            let restore_windows = if paths.is_empty()
                && state.settings.startup_behavior
                    == folio_core::state::StartupBehavior::RestoreSession
            {
                state
                    .restored_session
                    .as_ref()
                    .map(|s| s.windows.clone())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            cx.update(|cx| app_state::AppState::init(cx, state));
            paths.extend(std::iter::from_fn(|| urls.try_recv().ok()));
            if !restore_windows.is_empty() && paths.is_empty() {
                for win in restore_windows {
                    let home_clone = home.clone();
                    cx.update(|cx| open_window_from_session(home_clone, win, cx));
                }
            } else {
                if paths.is_empty() {
                    paths.push(home.clone());
                }
                for path in paths {
                    cx.update(|cx| open_location(home.clone(), path, cx));
                }
            }
            while let Ok(path) = urls.recv().await {
                cx.update(|cx| open_location(home.clone(), path, cx));
            }
        })
        .detach();
    });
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

fn open_location(home: PathBuf, path: PathBuf, cx: &mut App) {
    let fallback = home.clone();
    let work = cx.background_spawn(async move { resolve_launch_target(path, &fallback) });
    cx.spawn(async move |cx| {
        let (folder, selected) = work.await;
        cx.update(|cx| open_window_at(home, folder, selected, cx));
    })
    .detach();
}

fn open_browser(home: PathBuf, path: PathBuf, cx: &mut App) {
    open_window_at(home, path, None, cx);
}

fn open_window_from_session(
    home: PathBuf,
    session: folio_core::state::WindowSession,
    cx: &mut App,
) {
    let rem = cx.theme().font_size;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(rem * 60., rem * 39.),
            cx,
        ))),
        window_min_size: Some(size(rem * 46., rem * 22.)),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| Workspace::from_session(home, session, window, cx))
    })
    .detach_and_log_err(cx);
}

fn open_window_at(
    home: PathBuf,
    path: PathBuf,
    selected: Option<std::ffi::OsString>,
    cx: &mut App,
) {
    let rem = cx.theme().font_size;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(rem * 60., rem * 39.),
            cx,
        ))),
        window_min_size: Some(size(rem * 46., rem * 22.)),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| {
            let workspace = Workspace::new(home, path, window, cx);
            if let Some(name) = selected {
                workspace.reveal(name, cx);
            }
            workspace
        })
    })
    .detach_and_log_err(cx);
}

#[cfg(test)]
mod tests {
    use super::{parse_file_url, resolve_launch_target};
    use tempfile::tempdir;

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
