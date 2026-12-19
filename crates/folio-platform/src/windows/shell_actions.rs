//! Windows Shell actions: properties, open-with, terminal, share and the
//! system places that Folio hands over to Explorer.

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    os::windows::{ffi::OsStrExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
};

use ::windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND},
        System::Registry::{HKEY, HKEY_CLASSES_ROOT, KEY_READ, RegCloseKey, RegOpenKeyExW},
        UI::{
            Shell::{
                OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OPENASINFO, SHOP_FILEPATH, SHObjectProperties,
                SHOpenWithDialog, ShellExecuteW,
            },
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::{HRESULT, HSTRING, PCWSTR},
};

use super::{com::ComApartment, shell_menu, shell_share};
use crate::NativeAction;

const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

/// The Home page of Explorer, added in Windows 11.
const HOME_PLACE: &str = "shell:::{F874310E-B6B7-47DC-BC84-B9E6B38F5903}";
/// Quick access, the Windows 10 starting page of Explorer.
const QUICK_ACCESS_PLACE: &str = "shell:::{679F85CB-0220-4080-B29B-5540CC05AA6C}";

pub(crate) fn platform_action_available(action: NativeAction) -> bool {
    // Windows has no recent files place, and no system quick preview that other
    // programs can open. Folio previews files inside its own window instead.
    !matches!(action, NativeAction::Recents | NativeAction::Preview)
}

pub(crate) fn platform_item_action(action: NativeAction, path: &Path) -> io::Result<()> {
    match action {
        NativeAction::ContextMenu => shell_menu::show_context_menu(path),
        NativeAction::Properties => show_properties(path),
        NativeAction::Share => shell_share::share_file(path),
        NativeAction::OpenWith => choose_application(path),
        _ => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This action is not available on Windows",
        )),
    }
}

pub(crate) fn platform_place(action: NativeAction) -> io::Result<()> {
    let place = match action {
        NativeAction::Home if explorer_has_home_page() => HOME_PLACE,
        NativeAction::Home => QUICK_ACCESS_PLACE,
        NativeAction::Network => "shell:NetworkPlacesFolder",
        NativeAction::Trash => "shell:RecycleBinFolder",
        // This PC lists drives and also the phones and cameras that connect
        // through Windows Portable Devices.
        NativeAction::Devices => "shell:MyComputerFolder",
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "This place is not available on Windows",
            ));
        }
    };
    open_with_shell(OsStr::new(place))
}

/// Open `target`, a path or `shell:` location, the way a double-click would.
pub(super) fn open_with_shell(target: &OsStr) -> io::Result<()> {
    let _apartment = ComApartment::enter();
    let target = HSTRING::from(target);
    // ShellExecuteW reports success with a value above 32 instead of an HRESULT.
    let result = unsafe {
        ShellExecuteW(
            None,
            &HSTRING::from("open"),
            &target,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if result.0 as usize > 32 {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Windows could not open this location (code {})",
            result.0 as usize
        )))
    }
}

fn explorer_has_home_page() -> bool {
    let key_name = HSTRING::from(r"CLSID\{F874310E-B6B7-47DC-BC84-B9E6B38F5903}");
    let mut key = HKEY::default();
    // The key handle is closed immediately; only its existence matters.
    let opened = unsafe { RegOpenKeyExW(HKEY_CLASSES_ROOT, &key_name, None, KEY_READ, &mut key) };
    if opened.is_ok() {
        unsafe {
            let _ = RegCloseKey(key);
        }
    }
    opened.is_ok()
}

fn show_properties(path: &Path) -> io::Result<()> {
    let name = HSTRING::from(path.as_os_str());
    // The property sheet keeps using the apartment of the thread that asked for
    // it, so it is requested from the thread that lives as long as the program.
    let shown = super::shell_thread::run_on_shell_thread(move || unsafe {
        SHObjectProperties(None, SHOP_FILEPATH, &name, PCWSTR::null())
    })?;
    if shown.as_bool() {
        Ok(())
    } else {
        Err(io::Error::other("Windows could not show the properties"))
    }
}

fn choose_application(path: &Path) -> io::Result<()> {
    let _apartment = ComApartment::enter();
    let file = HSTRING::from(path.as_os_str());
    let request = OPENASINFO {
        pcszFile: PCWSTR(file.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_EXEC | OAIF_ALLOW_REGISTRATION,
    };
    // `file` outlives the modal dialog, which opens the file with the choice.
    match unsafe { SHOpenWithDialog(None::<HWND>, &request) } {
        Ok(()) => Ok(()),
        // Closing the dialog without choosing is not an error.
        Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => Ok(()),
        Err(error) => Err(io::Error::other(error)),
    }
}

/// Open Windows Terminal in `folder`, or the console that the user configured
/// as the default terminal application when Windows Terminal is not installed.
pub(crate) fn platform_terminal(folder: &Path) -> io::Result<()> {
    // Windows Terminal treats `;` in its command line as a command separator.
    let splits_terminal_arguments = folder
        .as_os_str()
        .encode_wide()
        .any(|unit| unit == b';' as u16);
    if !splits_terminal_arguments && let Some(terminal) = find_windows_terminal() {
        let mut command = Command::new(terminal);
        command.arg("-d").arg(folder);
        return crate::spawn_detached(command);
    }
    // A new console opens in the default terminal application chosen in
    // Windows settings. The folder travels in the environment because it may
    // contain characters that command-line quoting cannot carry safely.
    let mut command = Command::new(system_powershell()?);
    command
        .creation_flags(CREATE_NEW_CONSOLE)
        .env("FOLIO_TERMINAL_FOLDER", folder)
        .args([
            "-NoLogo",
            "-NoExit",
            "-Command",
            "Set-Location -LiteralPath $env:FOLIO_TERMINAL_FOLDER",
        ]);
    crate::spawn_detached(command)
}

fn find_windows_terminal() -> Option<PathBuf> {
    let search_path = std::env::var_os("PATH")?;
    std::env::split_paths(&search_path)
        .map(|directory| directory.join("wt.exe"))
        // Windows Terminal is an app execution alias, which a plain `exists`
        // cannot see because the alias is a special reparse point.
        .find(|candidate| fs::symlink_metadata(candidate).is_ok())
}

pub(super) fn system_powershell() -> io::Result<PathBuf> {
    let system_root: OsString = std::env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::other("The Windows directory is unavailable"))?;
    Ok(PathBuf::from(system_root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
}
