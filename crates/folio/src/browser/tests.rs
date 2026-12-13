use std::{fs, path::Path};

use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, Entity, Role, TestAppContext, Window, WindowBounds,
    WindowOptions, px, size,
    test::{TestQueryExt, TestWindowExt},
};
use tempfile::tempdir;

use super::Browser;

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
