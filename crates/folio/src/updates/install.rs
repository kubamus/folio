//! Last checks before an installer runs, and the hand-off to the operating
//! system. Folio never installs files itself: Windows runs the signed
//! per-user setup program, macOS opens the notarized disk image so the user can
//! replace the app, and both keep the old version until the user's own action.
//!
//! The staged file is only ever referred to by a path Folio built inside its
//! private update folder, never by anything taken from the network.

use std::{
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use super::{UpdateError, manifest::Version};

const TOOL_TIMEOUT: Duration = Duration::from_secs(60);
const TOOL_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// What the operating system's signature must say about the staged file.
pub(super) struct ExpectedSigner<'a> {
    /// Windows: the signing certificate's common name. macOS: the Apple Team ID.
    pub publisher: &'a str,
    pub version: Version,
}

/// Windows script run by PowerShell. The path arrives in an environment
/// variable so that it can never be parsed as script text.
const WINDOWS_REPORT_SCRIPT: &str = "\
$ErrorActionPreference = 'Stop'
$path = $env:FOLIO_STAGED_FILE
$signature = Get-AuthenticodeSignature -LiteralPath $path
'status=' + $signature.Status
if ($signature.SignerCertificate) {
    'publisher=' + $signature.SignerCertificate.GetNameInfo('SimpleName', $false)
}
'version=' + (Get-Item -LiteralPath $path).VersionInfo.FileVersion
";

/// Checks the Authenticode signature (trusted chain, expected publisher) and
/// the file version on Windows, or `codesign` and `spctl` (valid Developer ID
/// signature, notarization, expected team) on macOS.
pub(super) fn verify_os_signature(
    path: &Path,
    expected: &ExpectedSigner,
) -> Result<(), UpdateError> {
    if cfg!(windows) {
        let report = run_tool(
            Command::new(windows_powershell_path())
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    WINDOWS_REPORT_SCRIPT,
                ])
                .env("FOLIO_STAGED_FILE", path),
        )?;
        check_windows_report(&report.stdout, expected)
    } else if cfg!(target_os = "macos") {
        let verify = run_tool(
            Command::new("/usr/bin/codesign")
                .args(["--verify", "--strict", "--verbose=2"])
                .arg(path),
        )?;
        require_success(&verify, "codesign rejected the staged update")?;
        let assess = run_tool(
            Command::new("/usr/sbin/spctl")
                .args([
                    "--assess",
                    "--type",
                    "open",
                    "--context",
                    "context:primary-signature",
                ])
                .arg(path),
        )?;
        require_success(&assess, "Gatekeeper rejected the staged update")?;
        let display = run_tool(
            Command::new("/usr/bin/codesign")
                .args(["--display", "--verbose=4"])
                .arg(path),
        )?;
        check_macos_signing_details(&display.stderr, expected)
    } else {
        Err(UpdateError::Installer(
            "this platform has no installer verification".to_owned(),
        ))
    }
}

/// Starts the operating system's installer for the verified file and returns
/// without waiting. Folio stays running; the caller decides when to quit.
pub(super) fn hand_off_to_installer(path: &Path) -> Result<(), UpdateError> {
    let mut command = if cfg!(windows) {
        Command::new(path)
    } else {
        let mut open = Command::new("/usr/bin/open");
        open.arg(path);
        open
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|error| UpdateError::Installer(format!("could not start the installer: {error}")))
}

fn check_windows_report(report: &str, expected: &ExpectedSigner) -> Result<(), UpdateError> {
    let field = |name: &str| {
        report
            .lines()
            .find_map(|line| line.trim().strip_prefix(name)?.strip_prefix('='))
    };
    if field("status") != Some("Valid") {
        return Err(UpdateError::Installer(format!(
            "the staged update's Authenticode signature is {}, not Valid",
            field("status").unwrap_or("missing")
        )));
    }
    if field("publisher") != Some(expected.publisher) {
        return Err(UpdateError::Installer(
            "the staged update is not signed by Folio's publisher".to_owned(),
        ));
    }
    // Windows file versions have four parts; the fourth is always 0 for Folio.
    let file_version = field("version").unwrap_or_default();
    let matches_manifest = file_version == expected.version.to_string()
        || file_version == format!("{}.0", expected.version);
    if matches_manifest {
        Ok(())
    } else {
        Err(UpdateError::Installer(format!(
            "the staged update's file version {file_version:?} is not {}",
            expected.version
        )))
    }
}

fn check_macos_signing_details(
    codesign_display_output: &str,
    expected: &ExpectedSigner,
) -> Result<(), UpdateError> {
    let team = codesign_display_output
        .lines()
        .find_map(|line| line.trim().strip_prefix("TeamIdentifier="));
    if team == Some(expected.publisher) {
        Ok(())
    } else {
        Err(UpdateError::Installer(
            "the staged update is not signed by Folio's Apple team".to_owned(),
        ))
    }
}

struct ToolOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

fn require_success(output: &ToolOutput, message: &str) -> Result<(), UpdateError> {
    if output.success {
        Ok(())
    } else {
        Err(UpdateError::Installer(format!(
            "{message}: {}",
            output.stderr.trim()
        )))
    }
}

/// Runs a system tool to completion, killing it after [`TOOL_TIMEOUT`].
/// Their output is a few lines, far below the pipe buffer, so polling for exit
/// before reading cannot deadlock.
fn run_tool(command: &mut Command) -> Result<ToolOutput, UpdateError> {
    hide_console_window(command);
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            UpdateError::Installer(format!("could not run a verification tool: {error}"))
        })?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() < TOOL_TIMEOUT => thread::sleep(TOOL_POLL_INTERVAL),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(UpdateError::Installer(
                    "a verification tool took too long".to_owned(),
                ));
            }
            Err(error) => {
                return Err(UpdateError::Installer(format!(
                    "could not wait for a verification tool: {error}"
                )));
            }
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|error| UpdateError::Installer(format!("could not read tool output: {error}")))?;
    Ok(ToolOutput {
        success: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

/// The system's own PowerShell, by absolute path, so that a `powershell.exe`
/// earlier on `PATH` or in the working directory is never run instead.
fn windows_powershell_path() -> std::path::PathBuf {
    let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    Path::new(&system_root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe")
}

#[cfg(windows)]
fn hide_console_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console_window(_command: &mut Command) {}

#[cfg(test)]
mod tests;
