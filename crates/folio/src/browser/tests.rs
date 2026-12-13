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
