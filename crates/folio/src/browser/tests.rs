use std::{fs, path::Path};

use folio_core::state::{PaneSession, TabSession, WindowSession};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, Entity, Focusable, Role, TestAppContext, Window,
    WindowBounds, WindowOptions, px, size,
    test::{TestQueryExt, TestWindowExt},
};
use tempfile::tempdir;

use super::Browser;
use crate::app_state::AppState;

async fn open(path: &Path, cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Browser>) {
    let path = path.to_path_buf();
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

#[gpui_kit::test]
async fn create_rename_undo_and_confirm_delete(cx: &mut TestAppContext) {
    let dir = tempdir().unwrap();
    let (window, _browser) = open(dir.path(), cx).await;
    frame(cx, window, |w, cx| {
        w.click("new-file", cx);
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
        w.click("undo", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(dir.path().join("notes.txt").is_file());
        w.click("redo", cx);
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
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-a"
            } else {
                "ctrl-a"
            },
            cx,
        );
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
    let (window, browser) = open(dir.path(), cx).await;
    frame(cx, window, |w, cx| {
        w.click("recursive", cx);
        w.input("ext:txt min:3 after:2000-01-01", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(w.find_by_label("found.txt").visible());
        assert_eq!(browser.read(cx).rows.len(), 1);
        w.click("recursive", cx);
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
        w.click("close-tab", cx);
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
    frame(cx, handle, |w, cx| w.click("split-pane", cx));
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
        assert_eq!(AppState::get(cx).unwrap().notices.len(), 1);
        w.click("dismiss-state-notices", cx);
    });
    frame(cx, window, |w, cx| {
        assert!(w.try_find("dismiss-state-notices").is_none());
        assert!(AppState::get(cx).unwrap().notices.is_empty());
    });
}
