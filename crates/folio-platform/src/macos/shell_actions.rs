//! macOS system actions: Finder places, Get Info, Quick Look and Terminal.
//!
//! Finder has no API for opening its sidebar places or its Get Info window, so
//! those go through Apple Events to Finder. The first time, macOS asks the user
//! to allow Folio to control Finder (Privacy & Security > Automation).

use std::{ffi::OsStr, io, path::Path, process::Command, time::Duration};

use super::{context_menu, tool};
use crate::NativeAction;

/// Long enough for the user to answer the permission prompt that macOS shows
/// the first time.
const SCRIPT_TIMEOUT: Duration = Duration::from_secs(60);

/// Brings Finder forward and presses a Finder keyboard shortcut. The check
/// keeps the keystroke from reaching another program if Finder is slow.
const FINDER_SHORTCUT_SCRIPT: [&str; 8] = [
    "on run argv",
    "tell application \"Finder\" to activate",
    "delay 0.3",
    "tell application \"System Events\"",
    "if (name of first application process whose frontmost is true) is not \"Finder\" then error \"Finder did not come to the front\"",
    "keystroke (item 1 of argv) using {command down, shift down}",
    "end tell",
    "end run",
];

pub(crate) fn platform_action_available(action: NativeAction) -> bool {
    // macOS has no application chooser dialog. The context menu offers the
    // applications as an Open With submenu instead.
    action != NativeAction::OpenWith
}

pub(crate) fn platform_item_action(action: NativeAction, path: &Path) -> io::Result<()> {
    match action {
        NativeAction::ContextMenu => context_menu::show_item_menu(path),
        NativeAction::Share => context_menu::show_share_menu(path),
        NativeAction::Properties => show_get_info(path),
        NativeAction::Preview => show_quick_look(path),
        NativeAction::OpenWith => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "macOS offers Open With as a list of applications, not as a dialog",
        )),
        _ => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This action is not available on macOS",
        )),
    }
}

pub(crate) fn platform_place(action: NativeAction) -> io::Result<()> {
    match action {
        NativeAction::Home => run_script(
            &[
                "tell application \"Finder\"",
                "activate",
                "open home",
                "end tell",
            ],
            &[],
        ),
        NativeAction::Trash => run_script(
            &[
                "tell application \"Finder\"",
                "activate",
                "open trash",
                "end tell",
            ],
            &[],
        ),
        // Computer lists the startup disk, other volumes and connected devices.
        NativeAction::Devices => run_script(
            &[
                "tell application \"Finder\"",
                "activate",
                "open computer container",
                "end tell",
            ],
            &[],
        ),
        // Finder scripts cannot open these, so press their menu shortcuts, Go >
        // Network (shift-command-K) and Go > Recents (shift-command-F). Typing
        // needs the Accessibility permission.
        NativeAction::Network => run_script(&FINDER_SHORTCUT_SCRIPT, &[OsStr::new("k")]),
        NativeAction::Recents => run_script(&FINDER_SHORTCUT_SCRIPT, &[OsStr::new("f")]),
        _ => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "This place is not available on macOS",
        )),
    }
}

/// Open Terminal in `folder`. Terminal is the only terminal that every Mac has,
/// and macOS has no setting that names another one as the default.
pub(crate) fn platform_terminal(folder: &Path) -> io::Result<()> {
    let status = Command::new("/usr/bin/open")
        .args(["-a", "Terminal"])
        .arg(folder)
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("Could not open Terminal"))
    }
}

fn show_get_info(path: &Path) -> io::Result<()> {
    run_script(
        &[
            "on run argv",
            "tell application \"Finder\"",
            "activate",
            "open information window of (POSIX file (item 1 of argv) as alias)",
            "end tell",
            "end run",
        ],
        &[path.as_os_str()],
    )
}

/// Show the Quick Look window. `qlmanage` stays running until the user closes
/// the window, so it is started and left alone.
fn show_quick_look(path: &Path) -> io::Result<()> {
    let mut command = Command::new("/usr/bin/qlmanage");
    command.arg("-p").arg(path);
    crate::spawn_detached(command)
}

/// Run an AppleScript with its text lines and arguments, which reach the
/// script as `argv` so that file names are never part of the script text.
fn run_script(lines: &[&str], arguments: &[&OsStr]) -> io::Result<()> {
    let mut command = Command::new("/usr/bin/osascript");
    for line in lines {
        command.arg("-e").arg(line);
    }
    command.args(arguments);
    let outcome = tool::run_tool(command, SCRIPT_TIMEOUT).map_err(|error| {
        if error.kind() == io::ErrorKind::TimedOut {
            io::Error::new(io::ErrorKind::TimedOut, "Finder did not answer in time")
        } else {
            error
        }
    })?;
    if outcome.success {
        Ok(())
    } else {
        Err(io::Error::other(explain_script_failure(
            &outcome.diagnostics,
        )))
    }
}

/// Plain words for the errors that the user can fix in System Settings.
fn explain_script_failure(diagnostics: &str) -> String {
    if diagnostics.contains("-1743") {
        "Allow Folio to control Finder in System Settings > Privacy & Security > Automation.".into()
    } else if diagnostics.contains("-1719")
        || diagnostics.contains("-25211")
        || diagnostics.contains("not allowed to send keystrokes")
    {
        "Allow Folio in System Settings > Privacy & Security > Accessibility.".into()
    } else {
        let detail = diagnostics.trim();
        if detail.is_empty() {
            "Finder could not do this".into()
        } else {
            format!("Finder could not do this: {detail}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_errors_say_where_to_fix_them() {
        let automation = explain_script_failure("execution error: Not authorized (-1743)");
        assert!(automation.contains("Automation"));
        let accessibility =
            explain_script_failure("osascript is not allowed to send keystrokes. (1002)");
        assert!(accessibility.contains("Accessibility"));
        assert!(explain_script_failure("").contains("could not"));
    }

    #[test]
    fn scripts_receive_names_as_arguments_not_text() {
        // A name that would end a quoted string must come back unchanged.
        let hostile = OsStr::new("a\" & (do shell script \"exit 7\") & \"b");
        run_script(
            &[
                "on run argv",
                "if (item 1 of argv) is not equal to \"a\\\" & (do shell script \\\"exit 7\\\") & \\\"b\" then error \"changed\"",
                "end run",
            ],
            &[hostile],
        )
        .unwrap();
    }

    #[test]
    fn failing_scripts_report_an_error() {
        assert!(run_script(&["error \"no\""], &[]).is_err());
    }
}
