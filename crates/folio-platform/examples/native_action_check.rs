//! Runs one native shell action by hand, to see the real system window.
//!
//!     cargo run -p folio-platform --example native_action_check -- <action> [path] [seconds]
//!
//! Actions: context-menu, properties, share, terminal, open-with, preview,
//! home, network, trash, devices, recents. The process exits after `seconds`
//! (default 20) whatever the action is doing, so a menu left open is closed.
use std::{env, io, path::PathBuf, time::Duration};

use folio_platform::NativeAction;

fn parse_action(name: &str) -> Option<NativeAction> {
    Some(match name {
        "context-menu" => NativeAction::ContextMenu,
        "properties" => NativeAction::Properties,
        "share" => NativeAction::Share,
        "terminal" => NativeAction::Terminal,
        "open-with" => NativeAction::OpenWith,
        "preview" => NativeAction::Preview,
        "home" => NativeAction::Home,
        "network" => NativeAction::Network,
        "trash" => NativeAction::Trash,
        "devices" => NativeAction::Devices,
        "recents" => NativeAction::Recents,
        _ => return None,
    })
}

fn main() -> io::Result<()> {
    let mut arguments = env::args().skip(1);
    let action = arguments
        .next()
        .and_then(|name| parse_action(&name))
        .ok_or_else(|| io::Error::other("Name an action, for example `home`"))?;
    let path = arguments.next().map(PathBuf::from).unwrap_or_default();
    let seconds = arguments
        .next()
        .and_then(|text| text.parse().ok())
        .unwrap_or(20);
    println!(
        "{}: available = {}",
        action.label(),
        folio_platform::native_action_available(action)
    );

    // The share window needs a window of this process, and Windows delivers
    // some replies through its message queue.
    let window = show_window();
    std::thread::spawn(move || {
        // Leaves time to click the window, which menus need in order to be
        // dismissed by a click elsewhere, as they are in the real application.
        std::thread::sleep(Duration::from_secs(2));
        let result = folio_platform::native_action(action, &path);
        println!("{} finished: {result:?}", action.label());
    });
    wait_for(window, Duration::from_secs(seconds));
    Ok(())
}

#[cfg(windows)]
fn show_window() -> usize {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let title: Vec<u16> = "Folio native action check\0".encode_utf16().collect();
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    // A plain system window class is enough to own the share window.
    let window = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            100,
            100,
            480,
            200,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        )
    };
    assert!(!window.is_null(), "could not create the window");
    window as usize
}

#[cfg(windows)]
fn wait_for(_window: usize, duration: Duration) {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let deadline = std::time::Instant::now() + duration;
    let mut message = unsafe { std::mem::zeroed::<MSG>() };
    while std::time::Instant::now() < deadline {
        while unsafe { PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(not(windows))]
fn show_window() -> usize {
    0
}

#[cfg(not(windows))]
fn wait_for(_window: usize, duration: Duration) {
    std::thread::sleep(duration);
}
