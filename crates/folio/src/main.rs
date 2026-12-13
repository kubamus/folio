#![forbid(unsafe_code)]
#![cfg_attr(
    all(windows, not(debug_assertions), not(feature = "native-benchmark")),
    windows_subsystem = "windows"
)]

mod browser;
mod workspace;

use gpui_kit::{
    component::{ActiveTheme, Theme},
    *,
};
use std::{env, path::PathBuf};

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
            if let Ok(url) = url::Url::parse(&value)
                && let Ok(path) = url.to_file_path()
            {
                let _ = sender.try_send(path);
            }
        }
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        Theme::sync_system_appearance(None, cx);
        sync_accent(cx);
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
            (home, paths)
        });
        cx.spawn(async move |cx| {
            let (home, mut paths) = locations.await;
            paths.extend(std::iter::from_fn(|| urls.try_recv().ok()));
            if paths.is_empty() {
                paths.push(home.clone());
            }
            for path in paths {
                cx.update(|cx| open_location(home.clone(), path, cx));
            }
            while let Ok(path) = urls.recv().await {
                cx.update(|cx| open_location(home.clone(), path, cx));
            }
        })
        .detach();
    });
}

fn sync_accent(cx: &mut App) {
    if let Some(color) = folio_platform::accent_rgb() {
        Theme::update(cx, |theme| theme.colors.ring = rgb(color).into());
    }
}

fn open_location(home: PathBuf, path: PathBuf, cx: &mut App) {
    let work = cx.background_spawn(async move {
        let is_file = std::fs::symlink_metadata(&path).is_ok_and(|info| info.is_file());
        (path, is_file)
    });
    cx.spawn(async move |cx| {
        let (path, is_file) = work.await;
        cx.update(|cx| {
            if is_file {
                let folder = path.parent().unwrap_or(&home).to_owned();
                open_window_at(home, folder, path.file_name().map(ToOwned::to_owned), cx);
            } else {
                open_browser(home, path, cx);
            }
        });
    })
    .detach();
}

fn open_browser(home: PathBuf, path: PathBuf, cx: &mut App) {
    open_window_at(home, path, None, cx);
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
