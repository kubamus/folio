use std::{fs, path::Path};

use folio_core::state::{PaneSession, TabSession, WindowSession};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, Entity, Focusable, Pixels, Role, TestAppContext,
    Window, WindowBounds, WindowOptions, px, size,
    test::{TestQueryExt, TestWindowExt},
};
use tempfile::tempdir;

use super::Browser;
use crate::app_state::AppState;

async fn open(path: &Path, cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Browser>) {
    open_with_width(path, px(800.), cx).await
}

async fn open_with_width(
    path: &Path,
    width: Pixels,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<Browser>) {
    let path = path.to_path_buf();
    let result = cx
        .update(|cx| {
            gpui_kit::init(cx);
            super::bind_keys(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(width, px(480.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| Browser::new(path.clone(), path, window, cx))
            })
        })
        .await
        .unwrap();
    cx.run_until_parked();
    result
}

fn frame(
    cx: &mut TestAppContext,
    handle: AnyWindowHandle,
    inspect: impl FnOnce(&mut Window, &mut App),
) {
    cx.run_until_parked();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        inspect(window, cx);
    })
    .unwrap();
}

#[gpui_kit::test]
async fn keyboard_and_pointer_share_navigation_history(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let folder = root.path().join("Pictures");
    fs::create_dir(&folder).unwrap();
    fs::write(root.path().join("note.txt"), []).unwrap();
    let (window, browser) = open(root.path(), cx).await;
    frame(cx, window, |window, cx| {
        assert_eq!(window.find("back").disabled(), Some(true));
        assert_eq!(window.find("status").label(), Some("2 items"));
        window.press("down", cx);
        assert_eq!(window.find_by_label("Pictures").selected(), Some(true));
        window.press("enter", cx);
    });
    frame(cx, window, |window, cx| {
        assert_eq!(browser.read(cx).history.path(), folder);
        assert_eq!(window.find("status").label(), Some("0 items"));
        window.click("back", cx);
    });
    frame(cx, window, |window, cx| {
        assert_eq!(browser.read(cx).history.path(), root.path());
        window.click("forward", cx);
    });
    frame(cx, window, |window, cx| {
        assert_eq!(browser.read(cx).history.path(), folder);
        window.click("up", cx);
    });
    frame(cx, window, |window, cx| {
        let row = window.find_by_label("Pictures");
        window.double_click(row.path().last().unwrap().clone(), cx);
    });
    frame(cx, window, |_, cx| {
        assert_eq!(browser.read(cx).history.path(), folder)
    });
}

#[gpui_kit::test]
async fn filter_and_address_route_input_to_the_right_control(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    fs::write(root.path().join("report.txt"), []).unwrap();
    fs::write(root.path().join("image.png"), []).unwrap();
    let (window, browser) = open(root.path(), cx).await;
    frame(cx, window, |window, cx| {
        window.press("end", cx);
        window.press(
            if cfg!(target_os = "macos") {
                "cmd-f"
            } else {
                "ctrl-f"
            },
            cx,
        );
        assert_eq!(window.find("filter").focused(), Some(true));
        window.input("REPO", cx);
    });
    frame(cx, window, |window, cx| {
        assert_eq!(window.find("status").label(), Some("1 item"));
        assert_eq!(window.find_by_label("report.txt").selected(), Some(true));
        assert!(window.try_find_by_label("image.png").is_none());
        window.press("escape", cx);
    });
    frame(cx, window, |window, cx| {
        assert_eq!(window.find("status").label(), Some("2 items"));
        window.press(
            if cfg!(target_os = "macos") {
                "cmd-shift-g"
            } else {
                "ctrl-l"
            },
            cx,
        );
        assert_eq!(window.find("address").focused(), Some(true));
        window.input("missing", cx);
        window.press("enter", cx);
    });
    frame(cx, window, |window, cx| {
        let view = browser.read(cx);
        assert_eq!(view.history.path(), root.path().join("missing"));
        assert!(view.error.is_some());
        assert!(view.rows.is_empty());
        window.click("home", cx);
    });
    frame(cx, window, |window, cx| {
        assert!(browser.read(cx).error.is_none());
        assert_eq!(window.find("status").label(), Some("2 items"));
    });
}

#[gpui_kit::test]
async fn large_list_only_renders_the_viewport_and_scrolls_to_selection(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    for index in 0..600 {
        fs::write(root.path().join(format!("file-{index:03}")), []).unwrap();
    }
    let (window, _) = open(root.path(), cx).await;
    frame(cx, window, |window, cx| {
        assert_eq!(window.find("status").label(), Some("600 items"));
        let count = window.find_all_by_role(Role::ListBoxOption).len();
        assert!((1..50).contains(&count));
        assert!(window.try_find_by_label("file-599").is_none());
        window.press("end", cx);
    });
    frame(cx, window, |window, cx| {
        assert_eq!(window.find_by_label("file-599").selected(), Some(true));
        window.press("home", cx);
    });
    frame(cx, window, |window, _| {
        assert_eq!(window.find_by_label("file-000").selected(), Some(true));
    });
}

#[gpui_kit::test]
async fn back_during_a_pending_load_keeps_the_newest_location(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let child = root.path().join("child");
    fs::create_dir(&child).unwrap();
    fs::write(child.join("child-only"), []).unwrap();
    fs::write(root.path().join("root-only"), []).unwrap();
    let (window, browser) = open(root.path(), cx).await;
    frame(cx, window, |window, cx| {
        window.press("down", cx);
        window.press("enter", cx);
        assert_eq!(browser.read(cx).history.path(), child);
        // Navigate again before the scheduler can deliver the child scan.
        window.click("back", cx);
    });
    frame(cx, window, |window, cx| {
        assert_eq!(browser.read(cx).history.path(), root.path());
        assert!(window.find_by_label("root-only").visible());
        assert!(window.try_find_by_label("child-only").is_none());
        assert!(!window.find("forward").disabled().unwrap_or_default());
        window.click("forward", cx);
    });
    frame(cx, window, |window, cx| {
        assert_eq!(browser.read(cx).history.path(), child);
        assert!(window.find_by_label("child-only").visible());
        assert!(window.try_find_by_label("root-only").is_none());
    });
}

#[gpui_kit::test]
async fn hidden_toggle_updates_an_existing_snapshot(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let item = root.path().join(".private");
    fs::write(&item, []).unwrap();
    #[cfg(windows)]
    assert!(
        std::process::Command::new("attrib.exe")
            .arg("+H")
            .arg(&item)
            .status()
            .unwrap()
            .success()
    );
    let (window, _) = open(root.path(), cx).await;
    frame(cx, window, |window, cx| {
        assert_eq!(window.find("status").label(), Some("0 items"));
        window.click("show-hidden", cx);
    });
    frame(cx, window, |window, cx| {
        assert!(window.find_by_label(".private").visible());
        assert_eq!(window.find("show-hidden").checked(), Some(true));
        window.press(
            if cfg!(target_os = "macos") {
                "cmd-shift-."
            } else {
                "ctrl-h"
            },
            cx,
        );
    });
    frame(cx, window, |window, _| {
        assert_eq!(window.find("status").label(), Some("0 items"));
        assert_eq!(window.find("show-hidden").checked(), Some(false));
    });
}

const SELECT_ALL_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-a"
} else {
    "ctrl-a"
};
const UNDO_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-z"
} else {
    "ctrl-z"
};
const REDO_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-shift-z"
} else {
    "ctrl-y"
};
const SEARCH_SUBFOLDERS_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-shift-f"
} else {
    "ctrl-shift-f"
};

#[gpui_kit::test]
async fn create_rename_undo_and_confirm_delete(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let (window, _browser) = open_with_width(dir.path(), px(1400.), cx).await;
    frame(cx, window, |w, cx| w.click("new-menu", cx));
    frame(cx, window, |w, cx| {
        let item = w.find_by_label("File");
        w.click(item.path().last().unwrap().clone(), cx);
    });
    frame(cx, window, |w, cx| {
        w.input("notes.txt", cx);
        w.press("enter", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(dir.path().join("notes.txt").is_file());
        assert_eq!(w.find_by_label("notes.txt").selected(), Some(true));
        w.press("f2", cx);
        w.input("renamed.txt", cx);
        w.press("enter", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(dir.path().join("renamed.txt").is_file());
        assert!(!dir.path().join("notes.txt").exists());
        w.press(UNDO_KEY, cx);
    });
    frame(cx, window, |w, cx| {
        assert!(dir.path().join("notes.txt").is_file());
        w.press(REDO_KEY, cx);
    });
    frame(cx, window, |w, cx| {
        assert!(dir.path().join("renamed.txt").is_file());
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-alt-backspace"
            } else {
                "shift-delete"
            },
            cx,
        );
        assert!(w.find("confirm-delete").visible());
        w.click("cancel-command", cx);
        assert!(dir.path().join("renamed.txt").is_file());
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-alt-backspace"
            } else {
                "shift-delete"
            },
            cx,
        );
    });
    frame(cx, window, |w, cx| {
        assert!(!w.find("confirm-delete").disabled().unwrap_or_default());
        w.click("confirm-delete", cx);
    });
    frame(cx, window, |w, _| {
        assert!(!dir.path().join("renamed.txt").exists());
        assert_eq!(w.find("status").label(), Some("0 items"));
    });
}

#[gpui_kit::test]
async fn range_selection_and_views_use_model_rows(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    for index in 0..15 {
        fs::write(dir.path().join(format!("photo-{index:02}.txt")), b"file").unwrap();
    }
    let (window, browser) = open(dir.path(), cx).await;
    frame(cx, window, |w, cx| {
        w.press("home", cx);
        w.press("shift-down", cx);
        w.press("shift-down", cx);
        assert_eq!(browser.read(cx).selection.count(), 3);
        w.press(SELECT_ALL_KEY, cx);
        assert_eq!(browser.read(cx).selection.count(), 15);
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-3"
            } else {
                "ctrl-3"
            },
            cx,
        );
        assert!(browser.read(cx).columns > 1);
        w.press("end", cx);
    });
    frame(cx, window, |w, cx| {
        assert_eq!(w.find_by_label("photo-14.txt").selected(), Some(true));
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-2"
            } else {
                "ctrl-2"
            },
            cx,
        );
        assert_eq!(browser.read(cx).columns, 1);
        w.press("home", cx);
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-d"
            } else {
                "ctrl-d"
            },
            cx,
        );
    });
    frame(cx, window, |_, _| {
        assert_eq!(
            fs::read(dir.path().join("photo-00 (2).txt")).unwrap(),
            b"file"
        );
    });
}

#[gpui_kit::test]
async fn recursive_search_filters_and_cancels(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let child = dir.path().join("child");
    fs::create_dir(&child).unwrap();
    fs::write(child.join("found.txt"), b"1234").unwrap();
    fs::write(child.join("short.txt"), b"ab").unwrap();
    fs::write(child.join("found.png"), b"1234").unwrap();
    let (window, browser) = open_with_width(dir.path(), px(1400.), cx).await;
    frame(cx, window, |w, cx| {
        w.press(SEARCH_SUBFOLDERS_KEY, cx);
        w.input("ext:txt min:3 after:2000-01-01", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(w.find_by_label("found.txt").visible());
        assert_eq!(browser.read(cx).rows.len(), 1);
        w.press(SEARCH_SUBFOLDERS_KEY, cx);
    });
    frame(cx, window, |_, cx| {
        assert!(browser.read(cx).rows.is_empty());
        assert!(!browser.read(cx).recursive);
    });
}

#[gpui_kit::test]
async fn tabs_retain_independent_navigation(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("nested")).unwrap();
    let root = dir.path().to_owned();
    let first_tab_name = root.file_name().unwrap().to_string_lossy().into_owned();
    let (handle, _workspace) = cx
        .update(|cx| {
            gpui_kit::init(cx);
            super::bind_keys(cx);
            crate::workspace::bind_keys(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(960.), px(600.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |w, cx| {
                cx.new(|cx| crate::workspace::Workspace::new(root.clone(), root, w, cx))
            })
        })
        .await
        .unwrap();
    frame(cx, handle, |w, cx| w.click("new-tab", cx));
    frame(cx, handle, |w, cx| {
        w.press("down", cx);
        w.press("enter", cx);
    });
    frame(cx, handle, |w, cx| {
        assert_eq!(w.find("status").label(), Some("0 items"));
        w.press("ctrl-tab", cx);
    });
    frame(cx, handle, |w, cx| {
        assert_eq!(w.find("status").label(), Some("1 item"));
        // The first tab is shown. Its own close button closes it.
        let close = w.find_by_label(&format!("Close tab {first_tab_name}"));
        w.click(close.path().last().unwrap().clone(), cx);
    });
    frame(cx, handle, |w, _| {
        assert_eq!(w.find("status").label(), Some("0 items"))
    });
}

#[gpui_kit::test]
async fn drop_into_a_folder_and_resolve_a_conflict(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let target = root.path().join("Destination");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("record.txt"), b"existing").unwrap();
    fs::write(root.path().join("record.txt"), b"new").unwrap();
    let (window, _browser) = open(root.path(), cx).await;
    frame(cx, window, |w, cx| {
        let file = w.find_by_label("record.txt");
        let folder = w.find_by_label("Destination");
        w.drag_to(
            file.path().last().unwrap().clone(),
            folder.path().last().unwrap().clone(),
            cx,
        );
    });
    frame(cx, window, |w, cx| {
        assert!(w.find("both").visible());
        w.click("both", cx);
    });
    frame(cx, window, |_, _| {
        assert_eq!(fs::read(target.join("record.txt")).unwrap(), b"existing");
        assert_eq!(fs::read(target.join("record (2).txt")).unwrap(), b"new");
        assert_eq!(fs::read(root.path().join("record.txt")).unwrap(), b"new");
    });
}

#[gpui_kit::test]
async fn replaced_file_is_protected_during_delete_confirmation(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let item = root.path().join("changes.txt");
    fs::write(&item, b"original").unwrap();
    let (window, browser) = open(root.path(), cx).await;
    frame(cx, window, |w, cx| {
        w.press("down", cx);
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-alt-backspace"
            } else {
                "shift-delete"
            },
            cx,
        );
    });
    frame(cx, window, |w, cx| {
        assert!(!w.find("confirm-delete").disabled().unwrap_or_default());
        fs::write(&item, b"replacement after confirmation opened").unwrap();
        w.click("confirm-delete", cx);
    });
    frame(cx, window, |_, cx| {
        assert!(browser.read(cx).notice.as_ref().unwrap().contains("failed"));
        assert_eq!(
            fs::read(&item).unwrap(),
            b"replacement after confirmation opened"
        );
    });
}

#[gpui_kit::test]
async fn type_to_select_and_keep_selected_items_after_sort(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    for file in ["alpha.csv", "beta.png", "zulu.md"] {
        fs::write(root.path().join(file), file).unwrap();
    }
    let (window, browser) = open(root.path(), cx).await;
    frame(cx, window, |w, cx| w.press("b", cx));
    frame(cx, window, |w, cx| {
        assert_eq!(w.find_by_label("beta.png").selected(), Some(true));
        w.press("shift-down", cx);
        w.dispatch_action(Box::new(super::controls::SortType), cx);
    });
    frame(cx, window, |w, cx| {
        assert_eq!(browser.read(cx).selection.count(), 2);
        assert_eq!(w.find_by_label("beta.png").selected(), Some(true));
        assert_eq!(w.find_by_label("zulu.md").selected(), Some(true));
        assert_eq!(w.find_by_label("alpha.csv").selected(), Some(false));
    });
}

#[gpui_kit::test]
async fn theme_switching_updates_appearance_and_mode(cx: &mut TestAppContext) {
    use gpui_kit::component::{ActiveTheme, ThemeMode};

    let root = tempdir().unwrap();
    let (window, _) = open(root.path(), cx).await;
    frame(cx, window, |w, cx| {
        w.dispatch_action(Box::new(super::controls::ThemeDark), cx);
    });
    frame(cx, window, |w, cx| {
        assert_eq!(crate::appearance(cx), crate::Appearance::Dark);
        assert_eq!(cx.theme().mode, ThemeMode::Dark);
        w.dispatch_action(Box::new(super::controls::ThemeLight), cx);
    });
    frame(cx, window, |w, cx| {
        assert_eq!(crate::appearance(cx), crate::Appearance::Light);
        assert_eq!(cx.theme().mode, ThemeMode::Light);
        w.dispatch_action(Box::new(super::controls::ThemeSystem), cx);
    });
    frame(cx, window, |_, cx| {
        assert_eq!(crate::appearance(cx), crate::Appearance::System);
    });
}

#[gpui_kit::test]
async fn grid_range_selection_and_missing_file_during_size_sort(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    fs::write(root.path().join("a.txt"), b"1").unwrap();
    fs::write(root.path().join("b.txt"), b"22").unwrap();
    fs::write(root.path().join("c.txt"), b"333").unwrap();
    let (window, browser) = open(root.path(), cx).await;
    frame(cx, window, |w, cx| {
        w.dispatch_action(Box::new(super::controls::GridView), cx);
        w.press("down", cx);
        w.press("shift-right", cx);
    });
    frame(cx, window, |w, cx| {
        assert_eq!(browser.read(cx).selection.count(), 2);
        // Remove one file after the scan snapshot, then sort by size.
        // Remaining accessible files must still be listed.
        fs::remove_file(root.path().join("b.txt")).unwrap();
        w.dispatch_action(Box::new(super::controls::SortSize), cx);
    });
    frame(cx, window, |w, cx| {
        assert!(browser.read(cx).filter_error.is_none());
        assert!(w.find_by_label("a.txt").visible());
        assert!(w.find_by_label("c.txt").visible());
        assert!(w.try_find_by_label("b.txt").is_none());
    });
}

#[gpui_kit::test]
async fn split_pane_and_session_restore_keep_independent_paths(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let child = dir.path().join("Subfolder");
    fs::create_dir(&child).unwrap();
    let root = dir.path().to_owned();
    let (handle, workspace) = cx
        .update(|cx| {
            gpui_kit::init(cx);
            super::bind_keys(cx);
            crate::workspace::bind_keys(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    gpui_kit::Point::default(),
                    size(px(1100.), px(640.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |w, cx| {
                cx.new(|cx| crate::workspace::Workspace::new(root.clone(), root, w, cx))
            })
        })
        .await
        .unwrap();
    frame(cx, handle, |w, cx| {
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-\\"
            } else {
                "ctrl-\\"
            },
            cx,
        )
    });
    frame(cx, handle, |w, cx| {
        w.press("down", cx);
        w.press("enter", cx);
    });
    let session = cx.update(|cx| workspace.read(cx).window_session(cx));
    assert_eq!(session.tabs.len(), 1);
    assert_eq!(session.tabs[0].primary.active_path(), Some(dir.path()));
    assert_eq!(
        session.tabs[0]
            .secondary
            .as_ref()
            .and_then(|s| s.active_path()),
        Some(child.as_path())
    );

    // Restore into a fresh workspace and verify both panes survive.
    let home = dir.path().to_owned();
    let (_restored_handle, restored) = cx
        .update(|cx| {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    gpui_kit::Point::default(),
                    size(px(1100.), px(640.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |w, cx| {
                cx.new(|cx| crate::workspace::Workspace::from_session(home, session, w, cx))
            })
        })
        .await
        .unwrap();
    let restored_session = cx.update(|cx| restored.read(cx).window_session(cx));
    assert_eq!(
        restored_session.tabs[0]
            .secondary
            .as_ref()
            .and_then(|s| s.active_path()),
        Some(child.as_path())
    );
}

#[gpui_kit::test]
async fn column_gallery_views_and_per_folder_preferences_persist(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let sub = root.path().join("Photos");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("note.md"), b"# Title").unwrap();
    let (window, browser) = open(root.path(), cx).await;

    frame(cx, window, |w, cx| {
        w.dispatch_action(Box::new(super::controls::ColumnView), cx);
    });
    frame(cx, window, |_, cx| {
        assert_eq!(
            browser.read(cx).options.layout,
            super::projection::Layout::Columns
        );
    });

    // Navigate into Photos and set Gallery view.
    frame(cx, window, |w, cx| {
        w.press("down", cx);
        w.press("enter", cx);
    });
    frame(cx, window, |w, cx| {
        w.dispatch_action(Box::new(super::controls::GalleryView), cx);
    });
    frame(cx, window, |_, cx| {
        assert_eq!(
            browser.read(cx).options.layout,
            super::projection::Layout::Gallery
        );
    });

    // Navigate back to root: Columns should be remembered.
    frame(cx, window, |w, cx| {
        w.dispatch_action(Box::new(super::view::Back), cx);
    });
    frame(cx, window, |_, cx| {
        assert_eq!(
            browser.read(cx).options.layout,
            super::projection::Layout::Columns
        );
    });
}

#[gpui_kit::test]
async fn quick_look_command_palette_and_settings_overlays_open_and_dismiss(
    cx: &mut TestAppContext,
) {
    let root = tempdir().unwrap();
    fs::write(root.path().join("readme.md"), b"# Hello Folio").unwrap();
    let (window, browser) = open(root.path(), cx).await;

    frame(cx, window, |w, cx| {
        w.press("down", cx);
        w.press("space", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(browser.read(cx).media.quick_look);
        w.press("escape", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(!browser.read(cx).media.quick_look);
        w.dispatch_action(Box::new(super::controls::OpenCommandPalette), cx);
    });
    frame(cx, window, |w, cx| {
        assert!(browser.read(cx).phase2.command_palette.is_some());
        w.press("escape", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(browser.read(cx).phase2.command_palette.is_none());
        w.dispatch_action(Box::new(super::controls::OpenSettings), cx);
    });
    frame(cx, window, |w, cx| {
        assert!(browser.read(cx).phase2.settings_open);
        w.press("escape", cx);
    });
    frame(cx, window, |_, cx| {
        assert!(!browser.read(cx).phase2.settings_open);
    });
}

#[gpui_kit::test]
async fn archive_virtual_browsing_and_folder_size_calculation(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let payload = root.path().join("docs");
    fs::create_dir(&payload).unwrap();
    fs::write(payload.join("guide.txt"), vec![b'a'; 1500]).unwrap();
    let zip_path = root.path().join("docs.zip");
    folio_core::archive::create_zip(
        std::slice::from_ref(&payload),
        &zip_path,
        None,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();

    let (window, browser) = open(root.path(), cx).await;
    // Open the ZIP archive as a virtual folder via Enter.
    frame(cx, window, |w, cx| {
        w.press("down", cx);
        w.press("down", cx);
        w.press("enter", cx);
    });
    frame(cx, window, |_, cx| {
        let archive = browser
            .read(cx)
            .archive_view
            .as_ref()
            .expect("archive open");
        assert_eq!(archive.visible.len(), 1);
        assert_eq!(archive.visible[0].name, "docs");
    });

    // Exit archive and calculate folder size on `docs`.
    frame(cx, window, |w, cx| {
        w.click("archive-exit", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(browser.read(cx).archive_view.is_none());
        w.press("down", cx);
        w.dispatch_action(Box::new(super::controls::CalculateFolderSize), cx);
    });
    frame(cx, window, |_, cx| {
        assert!(browser.read(cx).folder_sizes.contains_key(&payload));
    });
}

/// Opens a window whose browser was restored from `session`, without
/// activating it, like a tab that is not shown yet.
async fn open_restored(
    session: PaneSession,
    home: &Path,
    cx: &mut TestAppContext,
) -> (AnyWindowHandle, Entity<Browser>) {
    let home = home.to_path_buf();
    let result = cx
        .update(|cx| {
            gpui_kit::init(cx);
            super::bind_keys(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    Default::default(),
                    size(px(800.), px(480.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| Browser::from_session(home, session, window, cx))
            })
        })
        .await
        .unwrap();
    cx.run_until_parked();
    result
}

fn activate(window: AnyWindowHandle, browser: &Entity<Browser>, cx: &mut TestAppContext) {
    cx.update_window(window, |_, window, cx| {
        browser.update(cx, |browser, cx| browser.activate(window, cx));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn permanent_delete_always_asks_even_if_an_old_setting_turned_it_off(
    cx: &mut TestAppContext,
) {
    let root = tempdir().unwrap();
    let item = root.path().join("keep.txt");
    fs::write(&item, b"data").unwrap();
    let (window, _browser) = open(root.path(), cx).await;
    cx.update(|cx| {
        AppState::update(cx, |state| {
            state.settings.confirm_permanent_delete = false;
            state.settings.confirm_trash = false;
        });
    });
    frame(cx, window, |w, cx| {
        w.press("down", cx);
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-alt-backspace"
            } else {
                "shift-delete"
            },
            cx,
        );
    });
    frame(cx, window, |w, _| {
        assert!(w.find("confirm-delete").visible());
    });
    assert!(item.exists(), "nothing is deleted before the user confirms");
}

#[gpui_kit::test]
async fn trash_without_a_prompt_is_still_verified_and_never_flashes_the_bar(
    cx: &mut TestAppContext,
) {
    let root = tempdir().unwrap();
    let item = root.path().join("note.txt");
    fs::write(&item, b"data").unwrap();
    let (window, browser) = open(root.path(), cx).await;
    cx.update(|cx| AppState::update(cx, |state| state.settings.confirm_trash = false));
    frame(cx, window, |w, cx| w.press("down", cx));
    // The item disappears before the deletion is prepared, so preparing must
    // fail. That shows the check ran although the prompt is turned off.
    fs::remove_file(&item).unwrap();
    cx.update(|cx| browser.update(cx, |browser, cx| browser.confirm_delete(false, cx)));
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("confirm-delete").is_none());
    })
    .unwrap();
    assert!(browser.read_with(cx, |browser, _| browser.commands.is_confirming()));

    frame(cx, window, |window, cx| {
        assert!(window.try_find("confirm-delete").is_none());
        let notice = browser.read(cx).notice.clone().unwrap_or_default();
        assert!(
            notice.contains("Could not verify the selection"),
            "{notice}"
        );
        assert!(!browser.read(cx).commands.is_confirming());
    });
}

#[gpui_kit::test]
async fn a_restored_tab_does_not_scan_or_watch_until_it_is_shown(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    fs::write(root.path().join("one.txt"), []).unwrap();
    let (window, browser) =
        open_restored(PaneSession::single(root.path().to_owned()), root.path(), cx).await;
    browser.read_with(cx, |browser, _| {
        assert!(browser.location_unverified);
        assert!(browser.scan.is_none() && browser.watch.is_none());
        assert!(browser.directory.is_empty());
        assert_eq!(browser.path(), root.path());
    });

    activate(window, &browser, cx);
    frame(cx, window, |window, cx| {
        let browser = browser.read(cx);
        assert!(!browser.location_unverified);
        assert!(browser.watch.is_some());
        assert_eq!(window.find("status").label(), Some("1 item"));
        assert!(browser.notice.is_none());
    });
}

#[gpui_kit::test]
async fn hiding_a_restored_tab_again_keeps_it_unloaded(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let (window, browser) =
        open_restored(PaneSession::single(root.path().to_owned()), root.path(), cx).await;
    activate(window, &browser, cx);
    browser.update(cx, |browser, _| browser.deactivate());
    cx.run_until_parked();
    browser.read_with(cx, |browser, _| {
        assert!(browser.location_unverified, "checked again when shown");
        assert!(browser.watch.is_none() && browser.scan.is_none());
        assert!(browser.location_check.is_none());
    });
}

#[gpui_kit::test]
async fn a_vanished_restored_folder_is_replaced_in_place_with_a_notice(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let gone = root.path().join("gone").join("deeper");
    let session = PaneSession {
        history: vec![
            root.path().join("first"),
            gone.clone(),
            root.path().join("last"),
        ],
        current: 1,
    };
    let (window, browser) = open_restored(session, root.path(), cx).await;
    activate(window, &browser, cx);
    frame(cx, window, |_, cx| {
        let browser = browser.read(cx);
        // The nearest folder that still exists is the root of the fixture.
        assert_eq!(browser.path(), root.path());
        assert_eq!(
            browser.history.paths().len(),
            3,
            "Back and Forward are kept"
        );
        assert_eq!(browser.history.paths()[0], root.path().join("first"));
        assert_eq!(browser.history.paths()[2], root.path().join("last"));
        assert!(browser.history.has_previous() && browser.history.has_next());
        let notice = browser.notice.as_deref().unwrap();
        assert!(notice.contains("no longer available"), "{notice}");
        assert!(notice.contains("deeper"));
    });
}

#[gpui_kit::test]
async fn navigating_before_the_location_check_finishes_cancels_it(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let chosen = root.path().join("chosen");
    fs::create_dir(&chosen).unwrap();
    let gone = root.path().join("gone");
    let (window, browser) = open_restored(PaneSession::single(gone), root.path(), cx).await;
    activate(window, &browser, cx);
    assert!(browser.read_with(cx, |browser, _| browser.location_check.is_some()));

    // The user navigates while the check is still running.
    cx.update_window(window, |_, window, cx| {
        browser.update(cx, |browser, cx| browser.visit(chosen.clone(), window, cx));
    })
    .unwrap();
    browser.read_with(cx, |browser, _| {
        assert!(browser.location_check.is_none(), "the check was cancelled");
        assert!(!browser.location_unverified);
    });
    frame(cx, window, |_, cx| {
        let browser = browser.read(cx);
        assert_eq!(browser.path(), chosen);
        assert_eq!(browser.history.paths().len(), 2);
        assert!(browser.notice.is_none(), "no stale “moved” notice");
    });
}

#[gpui_kit::test]
async fn a_visible_restored_pane_is_loaded_with_its_tab(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let primary = root.path().join("primary");
    let secondary = root.path().join("secondary");
    fs::create_dir(&primary).unwrap();
    fs::create_dir(&secondary).unwrap();
    fs::write(primary.join("only-in-primary.txt"), []).unwrap();
    fs::write(secondary.join("only-in-secondary.txt"), []).unwrap();
    let session = WindowSession {
        tabs: vec![TabSession {
            primary: PaneSession::single(primary),
            secondary: Some(PaneSession::single(secondary)),
            active_pane: 1,
        }],
        active_tab: 0,
    };
    let home = root.path().to_owned();
    let (handle, _workspace) = cx
        .update(|cx| {
            gpui_kit::init(cx);
            super::bind_keys(cx);
            crate::workspace::bind_keys(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    gpui_kit::Point::default(),
                    size(px(1100.), px(640.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| crate::workspace::Workspace::from_session(home, session, window, cx))
            })
        })
        .await
        .unwrap();
    frame(cx, handle, |window, _| {
        assert!(window.try_find_by_label("only-in-primary.txt").is_some());
        assert!(window.try_find_by_label("only-in-secondary.txt").is_some());
    });
}

#[gpui_kit::test]
async fn a_late_location_check_does_not_move_focus_to_the_pane_it_restored(
    cx: &mut TestAppContext,
) {
    let root = tempdir().unwrap();
    let primary = root.path().join("primary");
    let secondary = root.path().join("secondary");
    fs::create_dir(&primary).unwrap();
    fs::create_dir(&secondary).unwrap();
    let session = WindowSession {
        tabs: vec![TabSession {
            primary: PaneSession::single(primary),
            secondary: Some(PaneSession::single(secondary)),
            active_pane: 0,
        }],
        active_tab: 0,
    };
    let home = root.path().to_owned();
    let (handle, workspace) = cx
        .update(|cx| {
            gpui_kit::init(cx);
            super::bind_keys(cx);
            crate::workspace::bind_keys(cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                    gpui_kit::Point::default(),
                    size(px(1100.), px(640.)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| crate::workspace::Workspace::from_session(home, session, window, cx))
            })
        })
        .await
        .unwrap();
    let panes = workspace.read_with(cx, |workspace, _| workspace.active_tab_panes());
    let (first_pane, second_pane) = (panes[0].clone(), panes[1].clone());
    assert!(
        first_pane.read_with(cx, |pane, _| pane.location_check.is_some()),
        "the first pane is still being checked"
    );
    cx.update_window(handle, |_, window, cx| {
        assert!(first_pane.read(cx).focus.is_focused(window));
    })
    .unwrap();

    // The user moves to the other pane while the first pane's check runs.
    cx.update_window(handle, |_, window, cx| window.press("f6", cx))
        .unwrap();
    cx.run_until_parked();

    cx.update_window(handle, |_, window, cx| {
        assert!(first_pane.read(cx).location_check.is_none(), "check done");
        assert!(second_pane.read(cx).focus.is_focused(window));
        assert!(!first_pane.read(cx).focus.is_focused(window));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_late_location_check_does_not_take_focus_from_the_address_field(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let (window, browser) =
        open_restored(PaneSession::single(root.path().to_owned()), root.path(), cx).await;
    activate(window, &browser, cx);
    assert!(browser.read_with(cx, |browser, _| browser.location_check.is_some()));

    // The user starts typing an address while the check is running.
    cx.update_window(window, |_, window, cx| {
        let address = browser.read(cx).address.clone();
        address.update(cx, |input, cx| input.focus(window, cx));
    })
    .unwrap();
    cx.run_until_parked();

    cx.update_window(window, |_, window, cx| {
        let browser = browser.read(cx);
        assert!(browser.location_check.is_none(), "check done");
        assert!(browser.address.focus_handle(cx).is_focused(window));
        assert!(!browser.focus.is_focused(window));
    })
    .unwrap();
}

#[gpui_kit::test]
async fn a_late_location_check_keeps_an_address_edit_open_with_its_text(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let gone = root.path().join("gone");
    let (window, browser) = open_restored(PaneSession::single(gone), root.path(), cx).await;
    activate(window, &browser, cx);
    assert!(browser.read_with(cx, |browser, _| browser.location_check.is_some()));

    // The user opens the address editor and types while the check is running.
    cx.update_window(window, |_, window, cx| {
        // Draws without letting the background check finish.
        window.render_frame(cx);
        window.press(
            if cfg!(target_os = "macos") {
                "cmd-shift-g"
            } else {
                "ctrl-l"
            },
            cx,
        );
        window.input("typed-draft", cx);
    })
    .unwrap();
    assert!(browser.read_with(cx, |browser, _| browser.location_check.is_some()));

    cx.run_until_parked();
    browser.read_with(cx, |browser, _| {
        assert!(browser.location_check.is_none(), "check done");
        assert_eq!(browser.path(), root.path(), "the folder was still updated");
    });
    frame(cx, window, |window, cx| {
        let browser = browser.read(cx);
        assert!(window.find("address").visible(), "the editor stays open");
        assert!(window.try_find("edit-location").is_none());
        assert_eq!(browser.address.read(cx).value().as_ref(), "typed-draft");
        assert!(browser.address.focus_handle(cx).is_focused(window));
    });
}

#[test]
fn the_nearest_existing_folder_skips_files_and_missing_folders() {
    let root = tempdir().unwrap();
    let file = root.path().join("file.txt");
    fs::write(&file, []).unwrap();
    let fallback = Path::new("fallback");

    assert_eq!(
        super::nearest_existing_folder(root.path(), fallback),
        root.path()
    );
    assert_eq!(
        super::nearest_existing_folder(&root.path().join("a").join("b"), fallback),
        root.path()
    );
    assert_eq!(
        super::nearest_existing_folder(&file.join("inside"), fallback),
        root.path(),
        "a file is not a folder"
    );
    assert_eq!(
        super::nearest_existing_folder(Path::new("no-such-folder-anywhere/child"), fallback),
        fallback
    );
}

#[gpui_kit::test]
async fn state_notices_show_in_the_window_until_dismissed(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let (window, _browser) = open(root.path(), cx).await;
    frame(cx, window, |w, _| {
        assert!(w.try_find("dismiss-state-notices").is_none())
    });

    cx.update(|cx| {
        AppState::report_problem("Settings were damaged and set aside.".into(), cx);
    });
    frame(cx, window, |w, cx| {
        assert!(w.find("dismiss-state-notices").visible());
        assert_eq!(w.find("state-notices").role(), Some(Role::Status));
        assert_eq!(
            w.find("state-notices").label(),
            Some("Settings were damaged and set aside.")
        );
        assert_eq!(AppState::get(cx).unwrap().notices.len(), 1);
        w.click("dismiss-state-notices", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(w.try_find("dismiss-state-notices").is_none());
        assert!(AppState::get(cx).unwrap().notices.is_empty());
    });
}

// Phase 3: search, network and cloud.

/// Points "search everywhere" at `root` only, so a test never walks the real
/// home folder, and keeps Windows Search and Spotlight out of the picture.
fn search_only_in(root: &Path, cx: &mut TestAppContext) {
    cx.update(|cx| {
        AppState::ensure(cx);
        AppState::update(cx, |state| {
            state.settings.search.set_locations(vec![root.to_owned()]);
            state.settings.search.use_system_search = false;
        });
    });
}

/// Lets the typing pause of the search pass and the background work finish.
fn settle_search(cx: &mut TestAppContext) {
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(300));
    cx.run_until_parked();
}

#[gpui_kit::test]
async fn search_everywhere_shows_matches_and_a_saved_search_becomes_a_smart_folder(
    cx: &mut TestAppContext,
) {
    let root = tempdir().unwrap();
    let nested = root.path().join("projects").join("2024");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("quarterly-report.txt"), b"revenue").unwrap();
    fs::write(root.path().join("notes.txt"), b"nothing").unwrap();
    search_only_in(root.path(), cx);
    let (window, browser) = open(root.path(), cx).await;

    frame(cx, window, |w, cx| {
        w.dispatch_action(Box::new(super::search::SearchEverywhere), cx);
    });
    frame(cx, window, |w, cx| {
        assert!(browser.read(cx).search.is_some());
        assert_eq!(w.find("search-input").focused(), Some(true));
        w.input("report", cx);
    });
    settle_search(cx);
    frame(cx, window, |_, cx| {
        let view = browser.read(cx);
        assert_eq!(super::search::visible_names(view), ["quarterly-report.txt"]);
        let panel = view.search.as_ref().unwrap();
        assert!(!panel.is_running());
        // Nothing has indexed the folder yet, and the panel says so.
        assert!(
            panel
                .notes()
                .iter()
                .any(|note| note.contains("not indexed yet"))
        );
    });

    // Saving the search (named after its text) adds it to the sidebar.
    frame(cx, window, |w, cx| w.click("search-save", cx));
    frame(cx, window, |w, cx| w.click("search-save-confirm", cx));
    frame(cx, window, |w, cx| {
        let saved = AppState::get(cx)
            .unwrap()
            .saved_searches
            .get("report")
            .cloned();
        assert_eq!(saved.map(|search| search.text), Some("report".to_owned()));
        assert!(w.find("smart-report").visible());
        w.press("escape", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(browser.read(cx).search.is_none());
        w.click("smart-report", cx);
    });
    settle_search(cx);
    frame(cx, window, |_, cx| {
        let view = browser.read(cx);
        assert_eq!(view.search.as_ref().unwrap().text(cx), "report");
        assert_eq!(super::search::visible_names(view), ["quarterly-report.txt"]);
    });
}

/// The result rows that are actually drawn, as opposed to the hits the panel
/// holds. A list without a definite height keeps its hits but draws no rows.
fn drawn_search_rows(window: &Window) -> Vec<gpui_kit::test::ElementSnapshot> {
    window.find_all_by_role(Role::ListBoxOption)
}

#[gpui_kit::test]
async fn search_results_are_drawn_inside_the_panel_and_follow_the_keyboard(
    cx: &mut TestAppContext,
) {
    const MATCHES: usize = 60;
    let root = tempdir().unwrap();
    for index in 0..MATCHES {
        fs::write(root.path().join(format!("report-{index:03}.txt")), b"x").unwrap();
    }
    search_only_in(root.path(), cx);
    let (window, browser) = open(root.path(), cx).await;

    frame(cx, window, |w, cx| {
        w.dispatch_action(Box::new(super::search::SearchEverywhere), cx);
    });
    frame(cx, window, |w, cx| w.input("report", cx));
    settle_search(cx);
    frame(cx, window, |w, cx| {
        assert_eq!(
            super::search::visible_names(browser.read(cx)).len(),
            MATCHES
        );
        let results = w.find("search-results").bounds();
        assert!(
            results.size.height > px(100.),
            "the results area is {:?} tall",
            results.size.height
        );

        // Only the rows near the viewport are drawn. Each one overlaps the
        // results area, and several fit inside it completely (the last one may
        // be cut off by the area's edge).
        let rows = drawn_search_rows(w);
        assert!(
            (3..MATCHES).contains(&rows.len()),
            "{} result rows were drawn",
            rows.len()
        );
        for row in &rows {
            let bounds = row.bounds();
            assert!(bounds.size.height > px(0.) && bounds.size.width > px(0.));
            assert!(
                bounds.bottom() > results.top() && bounds.top() < results.bottom(),
                "row {:?} is outside {results:?}",
                row.label()
            );
        }
        let fully_inside = rows
            .iter()
            .filter(|row| {
                row.bounds().top() >= results.top() && row.bounds().bottom() <= results.bottom()
            })
            .count();
        assert!(fully_inside >= 3, "only {fully_inside} rows fit the area");
        // The count in the status line and the rows on screen agree.
        assert_eq!(w.find("search-status").label(), Some("60 results"));
        w.press("down", cx);
    });
    frame(cx, window, |w, cx| {
        let selected: Vec<_> = drawn_search_rows(w)
            .into_iter()
            .filter(|row| row.selected() == Some(true))
            .collect();
        assert_eq!(selected.len(), 1, "the first Down selects the first row");
        for _ in 1..MATCHES {
            w.press("down", cx);
        }
    });
    // The last result is selected and has been scrolled into view.
    frame(cx, window, |w, _| {
        let results = w.find("search-results").bounds();
        let selected: Vec<_> = drawn_search_rows(w)
            .into_iter()
            .filter(|row| row.selected() == Some(true))
            .collect();
        assert_eq!(selected.len(), 1, "the last row is drawn and selected");
        assert!(selected[0].bounds().bottom() <= results.bottom());
        assert!(selected[0].bounds().top() >= results.top());
    });
}

#[gpui_kit::test]
async fn a_newer_search_replaces_the_pending_one_and_an_empty_field_clears_results(
    cx: &mut TestAppContext,
) {
    let root = tempdir().unwrap();
    fs::write(root.path().join("alpha-report.txt"), b"a").unwrap();
    fs::write(root.path().join("beta-notes.txt"), b"b").unwrap();
    search_only_in(root.path(), cx);
    let (window, browser) = open(root.path(), cx).await;

    frame(cx, window, |w, cx| {
        w.dispatch_action(Box::new(super::search::SearchEverywhere), cx);
    });
    frame(cx, window, |w, cx| w.input("report", cx));
    // Typed again before the pause ended: only the newest text is searched.
    frame(cx, window, |w, cx| {
        w.press(SELECT_ALL_KEY, cx);
        w.input("notes", cx);
    });
    settle_search(cx);
    frame(cx, window, |w, cx| {
        assert_eq!(
            super::search::visible_names(browser.read(cx)),
            ["beta-notes.txt"]
        );
        w.press(SELECT_ALL_KEY, cx);
        w.press("backspace", cx);
    });
    settle_search(cx);
    frame(cx, window, |w, cx| {
        let view = browser.read(cx);
        assert!(super::search::visible_names(view).is_empty());
        assert!(!view.search.as_ref().unwrap().is_running());
        // Escape closes the panel and the folder listing is back.
        w.press("escape", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(browser.read(cx).search.is_none());
        assert!(w.find_by_label("alpha-report.txt").visible());
    });
}

/// Scrolls the open settings dialog until `id` is on screen.
fn scroll_settings_to(id: &'static str, window: AnyWindowHandle, cx: &mut TestAppContext) {
    for _ in 0..60 {
        let mut reached = false;
        frame(cx, window, |w, cx| {
            reached = w.try_find(id).is_some_and(|element| element.visible());
            if !reached {
                w.scroll(
                    "set-indexing",
                    gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-120.))),
                    cx,
                );
            }
        });
        if reached {
            return;
        }
    }
    panic!("{id} never scrolled into view");
}

#[gpui_kit::test]
async fn search_settings_add_locations_and_exclusions(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let extra = tempdir().unwrap();
    search_only_in(root.path(), cx);
    let (window, _) = open(root.path(), cx).await;

    frame(cx, window, |w, cx| {
        w.dispatch_action(Box::new(super::controls::OpenSettings), cx);
    });
    frame(cx, window, |_, _| {});
    // The dialog is shorter than the settings: scroll to the field.
    scroll_settings_to("search-location-input", window, cx);
    frame(cx, window, |w, cx| {
        w.click("search-location-input", cx);
        assert_eq!(w.find("search-location-input").focused(), Some(true));
        w.input(&extra.path().display().to_string(), cx);
        w.press("enter", cx);
    });
    frame(cx, window, |_, cx| {
        let settings = &AppState::get(cx).unwrap().settings.search;
        assert!(settings.locations.contains(&extra.path().to_owned()));
        assert!(settings.locations.contains(&root.path().to_owned()));
    });
    let nested = extra.path().join("nested");
    fs::create_dir(&nested).unwrap();
    frame(cx, window, |w, cx| {
        w.click("search-location-input", cx);
        w.input(&nested.display().to_string(), cx);
        w.press("enter", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(
            w.find_by_label("This folder is already included in your search locations.")
                .visible()
        );
        assert_eq!(
            AppState::get(cx).unwrap().settings.search.locations.len(),
            2
        );
    });
    // The exclusion field is further down the settings: scroll to it.
    scroll_settings_to("search-exclusion-input", window, cx);
    frame(cx, window, |w, cx| {
        w.click("search-exclusion-input", cx);
        w.input("*.cache", cx);
        w.press("enter", cx);
    });
    frame(cx, window, |w, cx| {
        let settings = &AppState::get(cx).unwrap().settings.search;
        assert!(settings.exclusions.iter().any(|entry| entry == "*.cache"));
        w.click("search-reset-exclusions", cx);
    });
    frame(cx, window, |_, cx| {
        let settings = &AppState::get(cx).unwrap().settings.search;
        assert!(!settings.exclusions.iter().any(|entry| entry == "*.cache"));
    });
}

#[gpui_kit::test]
async fn the_settings_dialog_fits_inside_a_small_window(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    search_only_in(root.path(), cx);
    // The test window is 800 x 480 points, about the smallest Folio is used in.
    let (window, _) = open(root.path(), cx).await;

    frame(cx, window, |w, cx| {
        w.dispatch_action(Box::new(super::controls::OpenSettings), cx);
    });
    frame(cx, window, |w, _| {
        let screen = Bounds::new(Default::default(), w.viewport_size());
        // Both ends of the dialog are on screen, so its body is what scrolls.
        for id in ["settings-close", "set-compact"] {
            let bounds = w.find(id).bounds();
            assert!(
                screen.contains(&bounds.origin) && screen.contains(&bounds.bottom_right()),
                "{id} at {bounds:?} is outside the window {screen:?}"
            );
        }
    });
}

/// Windows gives the main thread 1 MiB of stack, and a debug build once needed
/// more than that to build the settings dialog: opening Settings crashed the
/// app with a stack overflow, while the tests (which run on 2 MiB threads)
/// passed. This runs the settings test again on a stack a little under the
/// main thread's 1 MiB, to leave room for the frames of the window system.
#[test]
fn opening_settings_fits_in_the_windows_main_thread_stack() {
    const STACK_BYTES: &str = "983040";
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "browser::tests::search_settings_add_locations_and_exclusions",
        ])
        .env("RUST_MIN_STACK", STACK_BYTES)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "the settings test failed on a {STACK_BYTES} byte stack ({}):\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[gpui_kit::test]
async fn saved_servers_show_whether_they_answer_and_never_block_the_listing(
    cx: &mut TestAppContext,
) {
    use folio_core::network::{Connection, Reachability};
    use std::time::Duration;

    let root = tempdir().unwrap();
    fs::write(root.path().join("local.txt"), b"x").unwrap();
    let connection = Connection::parse(r"\\nas.example\photos").unwrap();
    let id = connection.id();
    // Only macOS uses the mount point: a share without one is not checked.
    let mount = root.path().to_owned();
    cx.update(|cx| {
        AppState::ensure(cx);
        AppState::update(cx, |state| state.connections.add(connection));
        // An answer from a server that is down, with no real network use.
        crate::network_service::NetworkService::install_for_test(|_, _| Reachability::TimedOut, cx);
        crate::network_service::NetworkService::connected(&id, mount.clone(), cx);
    });
    let (window, _) = open(root.path(), cx).await;

    frame(cx, window, |w, _| {
        assert!(w.find_by_label("local.txt").visible());
        assert!(w.try_find(format!("connection-status-{id}")).is_some());
    });
    cx.update(crate::network_service::NetworkService::check_all_now)
        .detach();
    frame(cx, window, |w, _| {
        let label = w
            .find(format!("connection-status-{id}"))
            .label()
            .unwrap()
            .to_owned();
        assert!(label.contains("Not answering"), "{label}");
        assert!(label.contains("trying again in"), "{label}");
        // The folder being browsed stays usable while a server is down.
        assert!(w.find_by_label("local.txt").visible());
    });

    // The server comes back: the next check shows it online.
    cx.update(|cx| {
        crate::network_service::NetworkService::install_for_test(
            |_, _| Reachability::Online {
                latency: Duration::from_millis(12),
            },
            cx,
        );
        crate::network_service::NetworkService::connected(&id, mount, cx);
        crate::network_service::NetworkService::check_all_now(cx)
    })
    .detach();
    frame(cx, window, |w, _| {
        let label = w
            .find(format!("connection-status-{id}"))
            .label()
            .unwrap()
            .to_owned();
        assert!(label.ends_with("Online"), "{label}");
    });
}

/// Windows marks a cloud placeholder with the "offline" attribute, which is
/// what `attrib +O` sets, so a temporary file can stand in for one.
#[cfg(windows)]
#[gpui_kit::test]
async fn online_only_files_show_a_cloud_state_and_are_never_previewed(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let placeholder = root.path().join("holiday.bin");
    fs::write(&placeholder, b"secret contents that must stay unread").unwrap();
    assert!(
        std::process::Command::new("attrib.exe")
            .arg("+O")
            .arg(&placeholder)
            .status()
            .unwrap()
            .success()
    );
    let (window, browser) = open(root.path(), cx).await;

    frame(cx, window, |w, cx| {
        assert!(w.find_by_label("holiday.bin").visible());
        w.press("down", cx);
        w.press("space", cx);
    });
    // The preview loads after a short pause.
    settle_search(cx);
    frame(cx, window, |w, cx| {
        assert!(browser.read(cx).media.quick_look);
        // The preview offers a download instead of reading the file.
        assert!(w.find("preview-download").visible());
        assert!(w.try_find("cloud-0").is_some());
        // Only this explicit action reads the file.
        w.click("preview-download", cx);
    });
    settle_search(cx);
    frame(cx, window, |_, cx| {
        let view = browser.read(cx);
        assert!(view.downloads.is_none());
        assert_eq!(view.notice.as_deref(), Some("Download finished."));
    });
}

// ---------------------------------------------------------------------------
// Phase 4: system integration, context menu and accessibility
// ---------------------------------------------------------------------------

use folio_platform::NativeAction;
use std::sync::{Arc, Mutex};

type NativeCalls = Arc<Mutex<Vec<(NativeAction, std::path::PathBuf)>>>;

/// Replaces the platform with a recorder, so that no system dialog opens.
/// `unavailable` lists the actions this pretend system does not offer;
/// `fail` makes every action fail the way a refused dialog would.
fn record_native_actions(
    unavailable: &'static [NativeAction],
    fail: bool,
    cx: &mut TestAppContext,
) -> NativeCalls {
    let calls = NativeCalls::default();
    let recorded = calls.clone();
    cx.update(|cx| {
        super::native::install_services_for_test(
            move |action, path| {
                recorded.lock().unwrap().push((action, path.to_owned()));
                if fail {
                    Err(std::io::Error::other("The system said no."))
                } else {
                    Ok(())
                }
            },
            move |action| !unavailable.contains(&action),
            cx,
        )
    });
    calls
}

/// The system places are at the end of the sidebar, below the fold of a
/// small window.
fn scroll_sidebar_to_end(window: &mut Window, cx: &mut App) {
    // Scrolling over any button in the sidebar scrolls the sidebar.
    window.scroll(
        "pin",
        gpui_kit::ScrollDelta::Lines(gpui_kit::point(0., -200.)),
        cx,
    );
}

fn click_label(window: &mut Window, label: &str, cx: &mut App) {
    let id = window.find_by_label(label).path().last().unwrap().clone();
    window.click(id, cx);
}

/// Scrolls the open popup menu until the item is visible. Long menus are
/// capped to the window and scroll, so their last items start below the fold.
/// Returns whether the item was reached.
fn scroll_menu_to_label(label: &str, window: AnyWindowHandle, cx: &mut TestAppContext) -> bool {
    for _ in 0..40 {
        let mut reached = false;
        frame(cx, window, |w, cx| {
            reached = w.find_by_label(label).visible();
            if !reached {
                w.scroll(
                    "popup-menu",
                    gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-120.))),
                    cx,
                );
            }
        });
        if reached {
            return true;
        }
    }
    false
}

#[gpui_kit::test]
async fn right_click_selects_the_item_and_offers_the_system_actions(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    fs::write(root.path().join("a.txt"), b"a").unwrap();
    fs::write(root.path().join("b.txt"), b"b").unwrap();
    let calls = record_native_actions(&[], false, cx);
    let (window, _) = open(root.path(), cx).await;

    frame(cx, window, |window, cx| {
        assert_eq!(window.find_by_label("b.txt").selected(), Some(false));
        let id = window.find_by_label("b.txt").path().last().unwrap().clone();
        window.right_click(id, cx);
    });
    frame(cx, window, |window, _| {
        assert_eq!(window.find_by_label("b.txt").selected(), Some(true));
        for label in [
            "Open with…",
            "Share…",
            "Open terminal here",
            "More system options…",
            "System properties…",
            NativeAction::Preview.label(),
        ] {
            assert!(window.try_find_by_label(label).is_some(), "{label}");
        }
    });
    assert!(scroll_menu_to_label("Share…", window, cx));
    frame(cx, window, |window, cx| {
        click_label(window, "Share…", cx);
    });
    frame(cx, window, |_, _| {});
    assert_eq!(
        *calls.lock().unwrap(),
        [(NativeAction::Share, root.path().join("b.txt"))]
    );
}

#[gpui_kit::test]
async fn shift_f10_opens_the_context_menu_from_the_keyboard(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    fs::write(root.path().join("a.txt"), b"a").unwrap();
    let calls = record_native_actions(&[], false, cx);
    let (window, _) = open(root.path(), cx).await;

    frame(cx, window, |window, cx| {
        window.press("down", cx);
        window.press("shift-f10", cx);
    });
    frame(cx, window, |window, _| {
        assert!(window.try_find_by_label("More system options…").is_some());
    });
    assert!(scroll_menu_to_label("More system options…", window, cx));
    frame(cx, window, |window, cx| {
        click_label(window, "More system options…", cx);
    });
    frame(cx, window, |_, _| {});
    assert_eq!(
        *calls.lock().unwrap(),
        [(NativeAction::ContextMenu, root.path().join("a.txt"))]
    );
}

#[gpui_kit::test]
async fn system_actions_only_apply_to_one_item_at_a_time(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    fs::write(root.path().join("a.txt"), b"a").unwrap();
    fs::write(root.path().join("b.txt"), b"b").unwrap();
    let calls = record_native_actions(&[], false, cx);
    let (window, browser) = open(root.path(), cx).await;

    frame(cx, window, |window, cx| {
        window.press(SELECT_ALL_KEY, cx);
    });
    browser.update(cx, |browser, cx| {
        browser.execute_native_palette_command("native_share", cx);
    });
    frame(cx, window, |window, _| {
        let notice = window.find("notice").label().unwrap().to_owned();
        assert!(notice.contains("one item at a time"), "{notice}");
        assert_eq!(window.find("notice").role(), Some(Role::Status));
    });
    assert!(calls.lock().unwrap().is_empty());
}

#[gpui_kit::test]
async fn choosing_an_application_requires_a_file(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    fs::create_dir(root.path().join("Projects")).unwrap();
    let calls = record_native_actions(&[], false, cx);
    let (window, browser) = open(root.path(), cx).await;
    frame(cx, window, |window, cx| window.press("down", cx));
    browser.update(cx, |browser, cx| {
        browser.execute_native_palette_command("native_open_with", cx);
    });
    frame(cx, window, |window, _| {
        assert!(
            window
                .find("notice")
                .label()
                .unwrap()
                .contains("Select a file")
        );
    });
    assert!(calls.lock().unwrap().is_empty());
}

#[gpui_kit::test]
async fn a_terminal_opens_in_the_selected_folder_or_else_the_shown_one(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let folder = root.path().join("Projects");
    fs::create_dir(&folder).unwrap();
    fs::write(root.path().join("note.txt"), b"x").unwrap();
    let calls = record_native_actions(&[], false, cx);
    let (window, browser) = open(root.path(), cx).await;

    // Folders sort first, so the first row is the folder.
    frame(cx, window, |window, cx| window.press("down", cx));
    browser.update(cx, |browser, cx| {
        browser.execute_native_palette_command("native_terminal", cx);
    });
    frame(cx, window, |window, cx| window.press("down", cx));
    browser.update(cx, |browser, cx| {
        browser.execute_native_palette_command("native_terminal", cx);
    });
    cx.run_until_parked();
    assert_eq!(
        *calls.lock().unwrap(),
        [
            (NativeAction::Terminal, folder),
            (NativeAction::Terminal, root.path().to_owned())
        ]
    );
}

#[gpui_kit::test]
async fn actions_the_system_does_not_offer_are_hidden_everywhere(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    fs::write(root.path().join("a.txt"), b"a").unwrap();
    record_native_actions(&[NativeAction::Share, NativeAction::Trash], false, cx);
    let (window, _) = open(root.path(), cx).await;

    frame(cx, window, |window, cx| {
        assert!(window.try_find("system-devices").is_some());
        assert!(window.try_find("system-network").is_some());
        assert!(window.try_find("system-trash").is_none());
        let id = window.find_by_label("a.txt").path().last().unwrap().clone();
        window.right_click(id, cx);
    });
    frame(cx, window, |window, cx| {
        assert!(window.try_find_by_label("Share…").is_none());
        assert!(window.try_find_by_label("Open with…").is_some());
        let entries = Browser::native_palette_entries(cx);
        assert!(entries.iter().all(|(id, _)| *id != "native_share"));
        assert!(entries.iter().any(|(id, _)| *id == "native_open_with"));
    });
}

#[gpui_kit::test]
async fn system_places_in_the_sidebar_open_in_the_system_file_manager(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let calls = record_native_actions(&[], false, cx);
    let (window, _) = open(root.path(), cx).await;

    frame(cx, window, scroll_sidebar_to_end);
    for id in [
        "system-devices",
        "system-network",
        "system-trash",
        "system-recents",
    ] {
        frame(cx, window, |window, cx| {
            let label = window.find(id).label().unwrap().to_owned();
            assert!(
                label.contains(super::native::file_manager_name()),
                "{id} says where it opens: {label}"
            );
            window.click(id, cx);
        });
    }
    frame(cx, window, |_, _| {});
    let actions: Vec<_> = calls
        .lock()
        .unwrap()
        .iter()
        .map(|(action, _)| *action)
        .collect();
    assert_eq!(
        actions,
        [
            NativeAction::Devices,
            NativeAction::Network,
            NativeAction::Trash,
            NativeAction::Recents
        ]
    );
}

#[gpui_kit::test]
async fn a_refused_system_action_is_reported_and_the_window_stays_usable(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    fs::write(root.path().join("a.txt"), b"a").unwrap();
    record_native_actions(&[], true, cx);
    let (window, _) = open(root.path(), cx).await;

    frame(cx, window, scroll_sidebar_to_end);
    frame(cx, window, |window, cx| window.click("system-trash", cx));
    frame(cx, window, |window, cx| {
        let notice = window.find("notice").label().unwrap().to_owned();
        assert!(notice.contains("failed") && notice.contains("The system said no."));
        window.click("dismiss-notice", cx);
    });
    frame(cx, window, |window, _| {
        assert!(window.try_find("notice").is_none());
        assert!(window.find_by_label("a.txt").visible());
    });
}

#[gpui_kit::test]
async fn every_button_has_an_accessible_name(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    fs::write(root.path().join("a.txt"), b"a").unwrap();
    record_native_actions(&[], false, cx);
    let (window, _) = open(root.path(), cx).await;
    frame(cx, window, |window, _| {
        let unnamed: Vec<_> = window
            .find_all_by_role(Role::Button)
            .into_iter()
            .filter(|button| button.label().is_none_or(str::is_empty))
            .map(|button| format!("{:?}", button.path()))
            .collect();
        assert!(unnamed.is_empty(), "buttons without a name: {unnamed:?}");
    });
}

#[gpui_kit::test]
async fn shift_f6_moves_focus_between_the_sidebar_and_list(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let (window, browser) = open(root.path(), cx).await;
    frame(cx, window, |window, cx| {
        window.press("shift-f6", cx);
        assert!(browser.read(cx).sidebar_start.is_focused(window));
        window.press("shift-f6", cx);
        assert!(browser.read(cx).focus.is_focused(window));
    });
}

#[gpui_kit::test]
async fn system_places_can_be_reached_and_used_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let calls = record_native_actions(&[], false, cx);
    let (window, _) = open(root.path(), cx).await;

    frame(cx, window, |window, cx| {
        let mut presses = 0;
        while window.find("system-trash").focused() != Some(true) {
            assert!(presses < 100, "Tab never reached the Trash place");
            window.press("tab", cx);
            presses += 1;
        }
        window.press("enter", cx);
    });
    frame(cx, window, |_, _| {});
    assert_eq!(
        calls
            .lock()
            .unwrap()
            .iter()
            .map(|(action, _)| *action)
            .collect::<Vec<_>>(),
        [NativeAction::Trash]
    );
}

/// Buttons the command bar gives up first, as the pane narrows.
const OPTIONAL_TOOLBAR_BUTTONS: [&str; 2] = ["sort-menu", "preview"];
const CLIPBOARD_TOOLBAR_BUTTONS: [&str; 5] = ["cut", "copy", "paste", "rename", "trash"];
/// Buttons that every toolbar keeps, at any width.
const ESSENTIAL_TOOLBAR_BUTTONS: [&str; 3] = ["new-menu", "view-menu", "more"];

/// Renders twice: the first frame measures the pane and the second draws the
/// layout that follows from it.
fn settle(cx: &mut TestAppContext, window: AnyWindowHandle) {
    frame(cx, window, |_, _| {});
    frame(cx, window, |_, _| {});
}

fn assert_on_screen(w: &Window, ids: impl IntoIterator<Item = &'static str>) {
    let screen = Bounds::new(Default::default(), w.viewport_size());
    for id in ids {
        let bounds = w.find(id).bounds();
        assert!(
            screen.contains(&bounds.origin) && screen.contains(&bounds.bottom_right()),
            "{id} at {bounds:?} is outside the window {screen:?}"
        );
    }
}

#[gpui_kit::test]
async fn a_wide_toolbar_shows_every_command_as_a_button(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let (window, _) = open_with_width(root.path(), px(1400.), cx).await;
    settle(cx, window);
    frame(cx, window, |w, _| {
        for id in CLIPBOARD_TOOLBAR_BUTTONS
            .into_iter()
            .chain(OPTIONAL_TOOLBAR_BUTTONS)
            .chain(ESSENTIAL_TOOLBAR_BUTTONS)
        {
            assert!(
                w.try_find(id).is_some(),
                "{id} is missing from a wide toolbar"
            );
        }
    });
}

#[gpui_kit::test]
async fn the_default_window_shows_the_whole_command_bar(cx: &mut TestAppContext) {
    // 760 px is the narrowest the window is usually used at, with the sidebar open.
    let root = tempdir().unwrap();
    let (window, _) = open_with_width(root.path(), px(760.), cx).await;
    settle(cx, window);
    frame(cx, window, |w, _| {
        for id in OPTIONAL_TOOLBAR_BUTTONS {
            assert!(w.try_find(id).is_some(), "{id} is missing at 760 px");
        }
        assert_on_screen(w, OPTIONAL_TOOLBAR_BUTTONS);
        assert_on_screen(w, CLIPBOARD_TOOLBAR_BUTTONS);
        assert_on_screen(w, ESSENTIAL_TOOLBAR_BUTTONS);
    });
}

#[gpui_kit::test]
async fn the_command_bar_names_new_sort_and_view_and_keeps_icon_commands_unlabeled_in_the_bar(
    cx: &mut TestAppContext,
) {
    let root = tempdir().unwrap();
    let (window, _) = open_with_width(root.path(), px(1100.), cx).await;
    settle(cx, window);
    frame(cx, window, |w, _| {
        for (id, label) in [
            ("new-menu", "New"),
            ("sort-menu", "Sort"),
            ("view-menu", "View"),
        ] {
            assert_eq!(w.find(id).label(), Some(label), "{id} has no visible name");
        }
        // Every icon-only command has an accessible name for screen readers and tooltips.
        for (id, label) in [
            ("cut", "Cut"),
            ("copy", "Copy"),
            ("paste", "Paste"),
            ("rename", "Rename"),
            ("trash", "Delete"),
            ("more", "More actions"),
            ("preview", "Details pane"),
        ] {
            assert_eq!(w.find(id).label(), Some(label));
        }
        // The old unlabeled mystery icons are gone from the bar.
        for id in [
            "sidebar",
            "recursive",
            "search-everywhere",
            "palette-btn",
            "settings-btn",
            "split-pane",
            "transfers-btn",
        ] {
            assert!(w.try_find(id).is_none(), "{id} should not be in the bar");
        }
    });
}

#[gpui_kit::test]
async fn the_command_bar_and_navigation_row_are_two_rows_of_about_forty_pixels(
    cx: &mut TestAppContext,
) {
    let root = tempdir().unwrap();
    let (window, _) = open_with_width(root.path(), px(1100.), cx).await;
    settle(cx, window);
    frame(cx, window, |w, _| {
        let navigation = w.find("breadcrumbs").bounds();
        let commands = w.find("new-menu").bounds();
        // Two rows of 40 px stacked: their centers are 40 px apart.
        let distance = commands.center().y - navigation.center().y;
        assert!(
            (distance - px(40.)).abs() <= px(4.),
            "the rows' centers are {distance:?} apart"
        );
        assert!(
            commands.bottom() <= px(84.),
            "the command bar ends at {:?}",
            commands.bottom()
        );
    });
}

#[gpui_kit::test]
async fn the_reduced_toolbar_fits_at_the_narrowest_width_that_still_uses_it(
    cx: &mut TestAppContext,
) {
    use super::pane_fit::{SIDEBAR_REMS, ToolbarFit};
    // Just above the threshold, with the sidebar open.
    let width = px(16. * (SIDEBAR_REMS + 25.1));
    let root = tempdir().unwrap();
    let (window, _) = open_with_width(root.path(), width, cx).await;
    settle(cx, window);
    frame(cx, window, |w, _| {
        assert_eq!(ToolbarFit::for_width(25.1), ToolbarFit::Reduced);
        assert!(w.try_find("cut").is_some(), "the clipboard buttons stay");
        for id in OPTIONAL_TOOLBAR_BUTTONS {
            assert!(w.try_find(id).is_none(), "{id} should be in the More menu");
        }
        assert_on_screen(w, CLIPBOARD_TOOLBAR_BUTTONS);
        assert_on_screen(w, ESSENTIAL_TOOLBAR_BUTTONS);
    });
}

#[gpui_kit::test]
async fn a_minimal_toolbar_keeps_the_essentials_visible_and_moves_the_rest_to_more(
    cx: &mut TestAppContext,
) {
    let root = tempdir().unwrap();
    let (window, _) = open_with_width(root.path(), px(560.), cx).await;
    settle(cx, window);
    frame(cx, window, |w, _| {
        for id in CLIPBOARD_TOOLBAR_BUTTONS
            .into_iter()
            .chain(OPTIONAL_TOOLBAR_BUTTONS)
        {
            assert!(w.try_find(id).is_none(), "{id} should be in the More menu");
        }
        assert_on_screen(w, ESSENTIAL_TOOLBAR_BUTTONS);
    });
}

#[gpui_kit::test]
async fn the_more_menu_reaches_the_commands_a_reduced_toolbar_hides(cx: &mut TestAppContext) {
    use super::pane_fit::SIDEBAR_REMS;
    let root = tempdir().unwrap();
    let (window, _) = open_with_width(root.path(), px(16. * (SIDEBAR_REMS + 30.)), cx).await;
    settle(cx, window);
    frame(cx, window, |w, cx| w.click("more", cx));
    frame(cx, window, |w, _| {
        for label in [
            "Redo",
            "Search everywhere…",
            "Search subfolders",
            "Commands…",
            "Settings…",
            "Details pane",
            "Descending",
        ] {
            assert!(
                w.try_find_by_label(label).is_some(),
                "{label} is not in the More menu"
            );
        }
    });
}

#[gpui_kit::test]
async fn a_long_more_menu_scrolls_to_its_last_items_inside_the_window(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    // A minimal toolbar adds the most commands to More, in a short window.
    let (window, _) = open_with_width(root.path(), px(560.), cx).await;
    settle(cx, window);
    frame(cx, window, |w, cx| w.click("more", cx));
    let mut reached = false;
    for _ in 0..40 {
        frame(cx, window, |w, cx| {
            let screen = Bounds::new(Default::default(), w.viewport_size());
            let properties = w.find_by_label("Properties").bounds();
            reached =
                screen.contains(&properties.origin) && screen.contains(&properties.bottom_right());
            if !reached {
                w.scroll(
                    "popup-menu",
                    gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-120.))),
                    cx,
                );
            }
        });
        if reached {
            break;
        }
    }
    assert!(
        reached,
        "Properties in the More menu never scrolls into the window"
    );
}

#[gpui_kit::test]
async fn the_more_menu_reaches_the_clipboard_commands_a_minimal_toolbar_hides(
    cx: &mut TestAppContext,
) {
    let root = tempdir().unwrap();
    let (window, _) = open_with_width(root.path(), px(560.), cx).await;
    settle(cx, window);
    frame(cx, window, |w, cx| w.click("more", cx));
    frame(cx, window, |w, _| {
        for label in ["Cut", "Copy", "Paste", "Rename", "Move to trash", "Redo"] {
            assert!(
                w.try_find_by_label(label).is_some(),
                "{label} is not in the More menu"
            );
        }
    });
}

fn deep_folder(root: &Path) -> std::path::PathBuf {
    let folder = root
        .join("projects-with-a-long-name")
        .join("quarterly-reports-and-summaries")
        .join("final-versions-for-review")
        .join("sample");
    fs::create_dir_all(&folder).unwrap();
    folder
}

async fn assert_trail_keeps_the_current_folder_in_view(width: f32, cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let folder = deep_folder(root.path());
    let (window, _) = open_with_width(&folder, px(width), cx).await;
    settle(cx, window);
    frame(cx, window, |w, _| {
        let trail = w.find("breadcrumbs").bounds();
        let current = w.find(format!("crumb-{}", folder.display())).bounds();
        assert!(
            trail.contains(&current.origin) && trail.contains(&current.bottom_right()),
            "the current folder at {current:?} is outside the trail {trail:?} at {width}px"
        );
        assert!(
            current.size.width >= px(48.),
            "the current folder is squeezed to {current:?} at {width}px"
        );
        assert!(
            w.try_find("crumb-overflow").is_some(),
            "the ancestors that do not fit have no menu at {width}px"
        );
        assert_on_screen(w, ["edit-location", "refresh", "filter"]);
    });
}

#[gpui_kit::test]
async fn the_trail_keeps_the_current_folder_at_the_default_window_width(cx: &mut TestAppContext) {
    assert_trail_keeps_the_current_folder_in_view(760., cx).await;
}

#[gpui_kit::test]
async fn the_trail_keeps_the_current_folder_in_a_narrow_pane(cx: &mut TestAppContext) {
    assert_trail_keeps_the_current_folder_in_view(420., cx).await;
}

#[gpui_kit::test]
async fn narrow_panes_leave_room_for_files_until_the_sidebar_is_requested(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let (window, _) = open_with_width(root.path(), px(372.), cx).await;
    settle(cx, window);
    frame(cx, window, |w, cx| {
        assert!(w.try_find("pin").is_none());
        assert_on_screen(w, ESSENTIAL_TOOLBAR_BUTTONS);
        // The View menu lists the command too, but at this height its item
        // is below the menu's visible part.
        w.dispatch_action(Box::new(super::controls::ToggleSidebar), cx);
    });
    frame(cx, window, |w, _| assert_on_screen(w, ["pin"]));
}

#[gpui_kit::test]
async fn a_narrow_pane_moves_the_filter_to_its_own_row_below_the_trail(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let (window, _) = open_with_width(root.path(), px(420.), cx).await;
    settle(cx, window);
    frame(cx, window, |w, _| {
        let trail = w.find("breadcrumbs").bounds();
        let filter = w.find("filter").bounds();
        assert!(
            filter.top() >= trail.bottom(),
            "{filter:?} overlaps {trail:?}"
        );
        assert_on_screen(w, ["filter", "edit-location", "refresh", "home"]);
    });
}

#[gpui_kit::test]
async fn the_hidden_ancestors_are_one_click_away_in_the_trail_menu(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let folder = deep_folder(root.path());
    let (window, browser) = open_with_width(&folder, px(420.), cx).await;
    settle(cx, window);
    frame(cx, window, |w, cx| w.click("crumb-overflow", cx));
    let parent = folder.parent().unwrap().to_owned();
    frame(cx, window, |w, cx| {
        let item = w.find_by_label(parent.file_name().unwrap().to_str().unwrap());
        w.click(item.path().last().unwrap().clone(), cx);
    });
    frame(cx, window, |_, cx| {
        assert_eq!(browser.read(cx).history.path(), parent);
    });
}

#[gpui_kit::test]
async fn the_more_menu_offers_to_stop_an_active_subfolder_search(cx: &mut TestAppContext) {
    let root = tempdir().unwrap();
    let (window, _) = open_with_width(root.path(), px(1400.), cx).await;
    settle(cx, window);
    frame(cx, window, |w, cx| {
        w.click("more", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(w.try_find_by_label("Search subfolders").is_some());
        // Escape closes the menu before the shortcut starts the search.
        w.press("escape", cx);
        w.press(SEARCH_SUBFOLDERS_KEY, cx);
    });
    frame(cx, window, |w, cx| w.click("more", cx));
    frame(cx, window, |w, _| {
        assert!(w.try_find_by_label("Stop search").is_some());
        assert!(w.try_find_by_label("Search subfolders").is_none());
    });
}
