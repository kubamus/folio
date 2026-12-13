#![forbid(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod browser;

use gpui_kit::{
    component::{ActiveTheme, Theme},
    *,
};
use std::{env, path::PathBuf};

use browser::Browser;

// Keep native builds independent of asset files on the developer's machine.
gpui_kit::assets::icon_assets!(
    BrowserAssets,
    [
        ArrowLeft, ArrowRight, ArrowUp, House, RefreshCw, Search, Close, Check, File, Folder, Link
    ]
);

fn main() {
    gpui_kit::application()
        .with_assets(BrowserAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            Theme::sync_system_appearance(None, cx);
            browser::bind_keys(cx);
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
                let start = env::args_os()
                    .nth(1)
                    .map(PathBuf::from)
                    .map(|path| std::path::absolute(&path).unwrap_or(path))
                    .unwrap_or_else(|| home.clone());
                (home, start)
            });
            cx.spawn(async move |cx| {
                let (home, start) = locations.await;
                cx.update(|cx| open_browser(home, start, cx));
            })
            .detach();
        });
}

fn open_browser(home: PathBuf, path: PathBuf, cx: &mut App) {
    let rem = cx.theme().font_size;
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(rem * 60., rem * 39.),
            cx,
        ))),
        window_min_size: Some(size(rem * 38., rem * 16.)),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| Browser::new(home, path, window, cx))
    })
    .detach_and_log_err(cx);
}
