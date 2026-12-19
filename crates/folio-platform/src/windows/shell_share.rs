//! The Windows Share window for a file.
//!
//! Windows only offers its sharing targets to a program window, so this needs
//! a visible window of Folio itself to anchor the share window to.

use std::{
    io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use ::windows::{
    ApplicationModel::DataTransfer::{DataRequestedEventArgs, DataTransferManager},
    Foundation::TypedEventHandler,
    Storage::{IStorageItem, StorageFile},
    Win32::{
        Foundation::{HWND, LPARAM, TRUE},
        System::Threading::GetCurrentProcessId,
        UI::{
            Shell::IDataTransferManagerInterop,
            WindowsAndMessaging::{
                DispatchMessageW, EnumWindows, GW_OWNER, GetForegroundWindow, GetWindow,
                GetWindowThreadProcessId, IsWindowVisible, MSG, PM_REMOVE, PeekMessageW,
                TranslateMessage,
            },
        },
    },
    core::{AgileReference, HSTRING, Interface, factory},
};
use ::windows_collections::IIterable;

use super::com::ComApartment;

/// How long to wait for Windows to ask for the file after the window opens.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) fn share_file(path: &Path) -> io::Result<()> {
    let owner = application_window()
        .ok_or_else(|| io::Error::other("Windows can share only from a visible Folio window"))?;
    let path = path.to_owned();
    // A window handle is only a number, so it can cross to the new thread.
    let owner = owner.0 as isize;
    // The window is shown from a thread of its own that pumps messages, which
    // Windows needs to deliver its request for the file.
    std::thread::Builder::new()
        .name("folio-share".into())
        .spawn(move || show_share_window(HWND(owner as *mut _), &path))?
        .join()
        .map_err(|_| io::Error::other("The Windows share window stopped unexpectedly"))?
}

fn show_share_window(owner: HWND, path: &Path) -> io::Result<()> {
    let _apartment = ComApartment::enter();
    let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))
        .and_then(|operation| operation.join())
        .map_err(io::Error::other)?;
    let title = HSTRING::from(path.file_name().unwrap_or_default());
    // Windows calls the handler from its own thread, so the file travels as an
    // agile reference that any thread can resolve.
    let shared_file = AgileReference::new(&file.cast::<IStorageItem>().map_err(io::Error::other)?)
        .map_err(io::Error::other)?;

    let interop =
        factory::<DataTransferManager, IDataTransferManagerInterop>().map_err(io::Error::other)?;
    let manager: DataTransferManager =
        unsafe { interop.GetForWindow(owner) }.map_err(io::Error::other)?;

    let answered = Arc::new(AtomicBool::new(false));
    let handler_answered = Arc::clone(&answered);
    let registration = manager
        .DataRequested(&TypedEventHandler::<
            DataTransferManager,
            DataRequestedEventArgs,
        >::new(move |_, arguments| {
            let data = arguments.ok()?.Request()?.Data()?;
            data.Properties()?.SetTitle(&title)?;
            let items = IIterable::<IStorageItem>::from(vec![Some(shared_file.resolve()?)]);
            data.SetStorageItems(&items, true)?;
            handler_answered.store(true, Ordering::Release);
            Ok(())
        }))
        .map_err(io::Error::other)?;
    let shown = unsafe { interop.ShowShareUIForWindow(owner) };
    let outcome = shown.map_err(io::Error::other).and_then(|()| {
        let started = Instant::now();
        while !answered.load(Ordering::Acquire) {
            if started.elapsed() > REQUEST_TIMEOUT {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Windows did not ask for the file to share",
                ));
            }
            pump_messages();
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    });
    let _ = manager.RemoveDataRequested(registration);
    outcome
}

fn pump_messages() {
    let mut message = MSG::default();
    // Drains this thread's queue without blocking.
    while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// A visible top-level window of this process, preferring the active one.
fn application_window() -> Option<HWND> {
    let process = unsafe { GetCurrentProcessId() };
    let belongs_to_process = |window: HWND| {
        let mut owner_process = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&mut owner_process)) };
        owner_process == process
    };
    let foreground = unsafe { GetForegroundWindow() };
    if !foreground.is_invalid() && belongs_to_process(foreground) {
        return Some(foreground);
    }

    struct Search {
        process: u32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn consider(window: HWND, search: LPARAM) -> ::windows::core::BOOL {
        // `search` points at the `Search` below for the whole enumeration.
        let search = unsafe { &mut *(search.0 as *mut Search) };
        let mut owner_process = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&mut owner_process)) };
        let is_main_window = owner_process == search.process
            && unsafe { IsWindowVisible(window) }.as_bool()
            && unsafe { GetWindow(window, GW_OWNER) }.map_or(true, |owner| owner.is_invalid());
        if is_main_window {
            search.found = Some(window);
            return ::windows::core::BOOL(0);
        }
        TRUE
    }
    let mut search = Search {
        process,
        found: None,
    };
    // Stopping the enumeration early makes EnumWindows report an error.
    let _ = unsafe {
        EnumWindows(
            Some(consider),
            LPARAM(std::ptr::from_mut(&mut search) as isize),
        )
    };
    search.found
}
