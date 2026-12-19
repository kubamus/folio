#![forbid(unsafe_code)]
#![cfg_attr(
    all(windows, not(debug_assertions), not(feature = "native-benchmark")),
    windows_subsystem = "windows"
)]

mod accessibility;
mod app_state;
mod browser;
mod launch;
mod network_service;
mod search_service;
mod surface;
mod updates;
mod workspace;

use gpui_kit::{
    component::{ActiveTheme, Theme, ThemeMode, TitleBar},
    *,
};
use std::{env, path::PathBuf};

use app_state::{AppState, LoadedState};
use launch::{LaunchRequest, parse_launch_arguments, resolve_launch_request};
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
        Settings,
        Command,
        Keyboard,
        Monitor,
        FileText,
        Music,
        Video,
        FolderTree,
        ArrowLeftRight,
        Unplug,
        // The window controls of the title bar.
        WindowMinimize,
        WindowMaximize,
        WindowRestore,
        WindowClose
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
                let _ = sender.try_send(LaunchRequest::Open(path));
            }
        }
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        #[cfg(target_os = "macos")]
        cx.activate(true);
        accessibility::install(cx);
        apply_appearance(Appearance::System, None, cx);
        browser::bind_keys(cx);
        workspace::bind_keys(cx);
        browser::set_menus(cx);
        cx.on_window_closed(handle_window_closed).detach();
        install_quit_action(|cx| cx.quit(), cx);
        updates::start();

        // Saved state is read before any window opens, so the first window
        // already has its settings and the right startup plan.
        let startup = cx.background_spawn(async {
            let home = env::home_dir()
                .or_else(|| env::current_dir().ok())
                .unwrap_or_default();
            let arguments = parse_launch_arguments(env::args_os().skip(1));
            let requests: Vec<_> = arguments.requests.into_iter().map(absolute).collect();
            let saved_state = LoadedState::read(AppState::state_folder_from_environment());
            (home, requests, arguments.problems, saved_state)
        });
        cx.spawn(async move |cx| {
            let (home, mut requests, problems, saved_state) = startup.await;
            requests.extend(std::iter::from_fn(|| urls.try_recv().ok()));
            let restore_windows = if requests.is_empty()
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
                for problem in problems {
                    AppState::report_problem(problem, cx);
                }
            });
            if restore_windows.is_empty() {
                if requests.is_empty() {
                    requests.push(LaunchRequest::Open(home.clone()));
                }
                let opening: Vec<_> = requests
                    .into_iter()
                    .map(|request| cx.update(|cx| open_location(home.clone(), request, cx)))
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
            while let Ok(request) = urls.recv().await {
                cx.update(|cx| open_location(home.clone(), request, cx))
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
    let mut window = window;
    match mode {
        Appearance::System => Theme::sync_system_appearance(window.as_deref_mut(), cx),
        Appearance::Light => Theme::change(ThemeMode::Light, window.as_deref_mut(), cx),
        Appearance::Dark => Theme::change(ThemeMode::Dark, window.as_deref_mut(), cx),
    }
    // ".SystemUIFont" resolves to the platform's own interface font (Segoe UI
    // on Windows, SF Pro on macOS) and exists on every system. A named family
    // such as "Segoe UI Variable Text" does not exist before Windows 11.
    Theme::update(cx, |theme| theme.font_family = ".SystemUIFont".into());
    sync_accent(cx);
    // Last, so that high contrast also replaces the accent.
    accessibility::apply_high_contrast(cx);
    // A manual light theme over a dark system (or the reverse) needs an opaque
    // window.
    accessibility::update_backdrop(window, cx);
}

fn sync_accent(cx: &mut App) {
    if let Some(color) = folio_platform::accent_rgb() {
        Theme::update(cx, |theme| theme.colors.ring = rgb(color).into());
    }
}

fn parse_file_url(value: &str) -> Option<PathBuf> {
    url::Url::parse(value).ok()?.to_file_path().ok()
}

/// Relative paths on the command line are relative to where Folio was
/// started, which the window cannot know later.
fn absolute(request: LaunchRequest) -> LaunchRequest {
    let make_absolute = |path: PathBuf| std::path::absolute(&path).unwrap_or(path);
    match request {
        LaunchRequest::Open(path) => LaunchRequest::Open(make_absolute(path)),
        LaunchRequest::Reveal(path) => LaunchRequest::Reveal(make_absolute(path)),
    }
}

/// Opens a window for a file or folder given to the app. Resolves to whether
/// a window opened.
fn open_location(home: PathBuf, request: LaunchRequest, cx: &mut App) -> Task<bool> {
    let fallback = home.clone();
    let work = cx.background_spawn(async move { resolve_launch_request(request, &fallback) });
    cx.spawn(async move |cx| {
        let target = work.await;
        if let Some(notice) = target.notice {
            cx.update(|cx| AppState::report_problem(notice, cx));
        }
        cx.update(|cx| open_window_at(home, target.folder, target.select, cx))
            .await
    })
}

fn open_browser(home: PathBuf, path: PathBuf, cx: &mut App) {
    open_window_at(home, path, None, cx).detach();
}

/// Fill and text color of selected rows, as `(fill, text)`.
///
/// Windows tints the surface with the accent, as Explorer does. macOS fills
/// with the accent itself. Either way the text color is chosen for contrast,
/// since accents such as yellow cannot carry white text.
fn selection_colors(cx: &App) -> (Hsla, Hsla) {
    let theme = cx.theme();
    if accessibility::high_contrast(cx).is_on() {
        return (theme.primary, theme.primary_foreground);
    }
    let accent = theme.ring;
    if cfg!(target_os = "macos") {
        (accent, readable_text(accent, white()))
    } else {
        let fill =
            theme
                .background
                .blend(accent.opacity(if theme.is_dark() { 0.38 } else { 0.20 }));
        (fill, readable_text(fill, theme.foreground))
    }
}

/// WCAG relative luminance of a color.
fn luminance(color: Hsla) -> f32 {
    let rgb = color.to_rgb();
    let linear = |channel: f32| {
        if channel <= 0.03928 {
            channel / 12.92
        } else {
            ((channel + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * linear(rgb.r) + 0.7152 * linear(rgb.g) + 0.0722 * linear(rgb.b)
}

/// WCAG contrast ratio between two opaque colors, from 1 to 21.
fn contrast_ratio(first: Hsla, second: Hsla) -> f32 {
    let (first, second) = (luminance(first), luminance(second));
    (first.max(second) + 0.05) / (first.min(second) + 0.05)
}

/// The preferred text color when it is legible on `fill`, otherwise black or
/// white, whichever contrasts more.
fn readable_text(fill: Hsla, preferred: Hsla) -> Hsla {
    const MINIMUM_CONTRAST: f32 = 4.5;
    if contrast_ratio(fill, preferred) >= MINIMUM_CONTRAST {
        preferred
    } else if contrast_ratio(fill, white()) >= contrast_ratio(fill, black()) {
        white()
    } else {
        black()
    }
}

/// The window material: acrylic on Windows 11 and vibrancy on macOS (both are
/// `Blurred`) where the system draws it and it matches the theme, otherwise an
/// opaque window.
fn backdrop(cx: &App) -> WindowBackgroundAppearance {
    backdrop_for(
        accessibility::high_contrast(cx).is_on(),
        accessibility::material_is_legible(cx),
    )
}

fn backdrop_for(high_contrast: bool, material_is_legible: bool) -> WindowBackgroundAppearance {
    if high_contrast || !material_is_legible {
        WindowBackgroundAppearance::Opaque
    } else {
        WindowBackgroundAppearance::Blurred
    }
}

// Override only the root fill. Controls and popovers still resolve an opaque
// theme background, and the layers of `surface` decide what shows the window
// material.
fn workspace_root(
    workspace: Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<base::Root> {
    cx.new(|cx| base::Root::new(workspace, window, cx).bg(transparent_black()))
}

fn new_window_options(cx: &App) -> WindowOptions {
    let rem = cx.theme().font_size;
    WindowOptions {
        window_background: backdrop(cx),
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(rem * 60., rem * 39.),
            cx,
        ))),
        window_min_size: Some(size(rem * 46., rem * 22.)),
        // The tabs are in the title bar, which the app draws itself.
        ..TitleBar::window_options()
    }
}

fn open_window_from_session(
    home: PathBuf,
    session: folio_core::state::WindowSession,
    cx: &mut App,
) -> Task<bool> {
    let options = new_window_options(cx);
    let opening = cx.open_window(options, move |window, cx| {
        let workspace = cx.new(|cx| Workspace::from_session(home, session, window, cx));
        workspace_root(workspace, window, cx)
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
    let opening = cx.open_window(options, move |window, cx| {
        let view = cx.new(|cx| {
            let workspace = Workspace::new(home, path, window, cx);
            if let Some(name) = selected {
                workspace.reveal(name, cx);
            }
            workspace
        });
        workspace_root(view, window, cx)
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
    use super::{
        backdrop_for, contrast_ratio, open_home_if_nothing_opened, parse_file_url, readable_text,
    };
    use gpui_kit::{AppContext, TestAppContext, WindowBackgroundAppearance, black, hsla, white};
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

    /// What a launched window shows: the names listed, the names selected and
    /// the notices raised.
    struct Shown {
        listed: Vec<String>,
        selected: Vec<String>,
        notices: Vec<String>,
    }

    /// Opens a window for `request` and reports what it shows.
    async fn launch(
        request: crate::launch::LaunchRequest,
        home: &std::path::Path,
        cx: &mut TestAppContext,
    ) -> Shown {
        use gpui_kit::test::{TestQueryExt, TestWindowExt};
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::browser::bind_keys(cx);
            crate::app_state::AppState::ensure(cx);
        });
        let opened = cx
            .update(|cx| super::open_location(home.to_owned(), request, cx))
            .await;
        assert!(opened);
        cx.run_until_parked();
        let window = cx.update(|cx| cx.windows()[0]);
        let mut listed = Vec::new();
        let mut selected = Vec::new();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            for row in window.find_all_by_role(gpui_kit::Role::ListBoxOption) {
                let name = row.label().unwrap().to_owned();
                if row.selected() == Some(true) {
                    selected.push(name.clone());
                }
                listed.push(name);
            }
        })
        .unwrap();
        let notices = cx.update(|cx| {
            crate::app_state::AppState::get(cx)
                .map(|state| state.notices.clone())
                .unwrap_or_default()
        });
        Shown {
            listed,
            selected,
            notices,
        }
    }

    #[gpui_kit::test]
    async fn reveal_opens_the_folder_with_the_item_selected(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        std::fs::write(root.path().join("report.txt"), b"ok").unwrap();
        std::fs::write(root.path().join("other.txt"), b"ok").unwrap();
        let request = crate::launch::LaunchRequest::Reveal(root.path().join("report.txt"));
        let shown = launch(request, root.path(), cx).await;
        assert_eq!(shown.listed, ["other.txt", "report.txt"]);
        assert_eq!(shown.selected, ["report.txt"]);
        assert!(shown.notices.is_empty());
    }

    #[gpui_kit::test]
    async fn open_shows_a_folder_without_selecting_anything(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        std::fs::write(root.path().join("report.txt"), b"ok").unwrap();
        let request = crate::launch::LaunchRequest::Open(root.path().to_owned());
        let shown = launch(request, root.path(), cx).await;
        assert_eq!(shown.listed, ["report.txt"]);
        assert!(shown.selected.is_empty());
        assert!(shown.notices.is_empty());
    }

    #[gpui_kit::test]
    async fn revealing_something_that_is_gone_opens_its_folder_and_says_so(
        cx: &mut TestAppContext,
    ) {
        let root = tempdir().unwrap();
        std::fs::write(root.path().join("report.txt"), b"ok").unwrap();
        let missing = root.path().join("deleted").join("old.txt");
        let request = crate::launch::LaunchRequest::Reveal(missing);
        let shown = launch(request, root.path(), cx).await;
        assert_eq!(shown.listed, ["report.txt"]);
        assert!(shown.selected.is_empty());
        assert_eq!(shown.notices.len(), 1);
        assert!(
            shown.notices[0].contains("no longer exists"),
            "{:?}",
            shown.notices
        );
    }

    #[test]
    fn the_window_material_is_blur_where_legible_and_opaque_otherwise() {
        assert_eq!(
            backdrop_for(false, true),
            WindowBackgroundAppearance::Blurred
        );
        // Transparency off, a build without the material, or a theme that
        // differs from the system appearance.
        assert_eq!(
            backdrop_for(false, false),
            WindowBackgroundAppearance::Opaque
        );
        // High contrast wins over everything.
        for legible in [false, true] {
            assert_eq!(
                backdrop_for(true, legible),
                WindowBackgroundAppearance::Opaque
            );
        }
    }

    #[test]
    fn file_url_parsing_accepts_local_paths_and_rejects_other_schemes() {
        let root = tempdir().unwrap();
        let url = url::Url::from_directory_path(root.path()).unwrap();
        assert_eq!(parse_file_url(url.as_str()).as_deref(), Some(root.path()));
        assert!(parse_file_url("https://example.com/folder").is_none());
        assert!(parse_file_url("not a url").is_none());
    }

    #[test]
    fn selection_text_is_legible_on_every_accent_hue() {
        // Yellow and cyan accents are the cases where white text fails.
        for hue in (0..360).step_by(5) {
            for lightness in [0.3, 0.5, 0.7] {
                let fill = hsla(hue as f32 / 360., 0.9, lightness, 1.);
                let text = readable_text(fill, white());
                assert!(
                    contrast_ratio(fill, text) >= 4.5,
                    "hue {hue} lightness {lightness} gives contrast {}",
                    contrast_ratio(fill, text)
                );
            }
        }
    }

    #[test]
    fn readable_text_keeps_the_preferred_color_when_it_is_legible() {
        let dark_blue = hsla(0.6, 0.8, 0.3, 1.);
        assert_eq!(readable_text(dark_blue, white()), white());
        let yellow = hsla(0.14, 1., 0.5, 1.);
        assert_eq!(readable_text(yellow, white()), black());
    }
}
