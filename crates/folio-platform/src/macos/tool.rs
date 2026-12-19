//! Running the small programs that macOS ships, such as `open`, with a time
//! limit and a message the user can read.

use std::{
    ffi::OsStr,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// `open` returns once Launch Services has accepted the request, which takes
/// well under a second. A system that waits this long is stuck.
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);

/// How a system program ended.
pub(super) struct ToolOutcome {
    pub success: bool,
    /// What the program said on its error output, for the user.
    pub diagnostics: String,
}

/// Run `command` and wait for it, at most `timeout`. The program is killed and
/// `TimedOut` is returned if it takes longer. Call on a worker thread.
pub(super) fn run_tool(mut command: Command, timeout: Duration) -> io::Result<ToolOutcome> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut diagnostics = child.stderr.take().expect("piped output");
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = diagnostics.read_to_string(&mut text);
        text
    });
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "The system did not answer in time",
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Ok(ToolOutcome {
        success: status.success(),
        diagnostics: reader.join().unwrap_or_default(),
    })
}

/// Run `/usr/bin/open` with `arguments`. `failure` is the message when `open`
/// fails without saying why.
pub(super) fn run_open(arguments: &[&OsStr], failure: &str) -> io::Result<()> {
    let mut command = Command::new("/usr/bin/open");
    command.args(arguments);
    let outcome = run_tool(command, OPEN_TIMEOUT)?;
    if outcome.success {
        return Ok(());
    }
    let reason = outcome.diagnostics.trim();
    Err(io::Error::other(if reason.is_empty() {
        failure.to_owned()
    } else {
        format!("{failure}: {reason}")
    }))
}

/// `path` in a form that a program cannot mistake for an option. A relative
/// path that starts with `-` is made explicit.
pub(super) fn operand(path: &Path) -> PathBuf {
    if path.as_os_str().as_encoded_bytes().starts_with(b"-") {
        Path::new(".").join(path)
    } else {
        path.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_never_taken_from_file_names() {
        assert_eq!(operand(Path::new("-a")), Path::new("./-a"));
        assert_eq!(operand(Path::new("/tmp/-a")), Path::new("/tmp/-a"));
        assert_eq!(operand(Path::new("plain.txt")), Path::new("plain.txt"));
    }

    #[test]
    fn a_failing_program_reports_what_it_said() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "echo bad things >&2; exit 3"]);
        let outcome = run_tool(command, Duration::from_secs(10)).unwrap();
        assert!(!outcome.success);
        assert_eq!(outcome.diagnostics.trim(), "bad things");
    }

    #[test]
    fn a_stuck_program_is_stopped() {
        let mut command = Command::new("/bin/sleep");
        command.arg("30");
        let started = Instant::now();
        let error = run_tool(command, Duration::from_millis(200)).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn open_explains_why_it_failed() {
        let missing = Path::new("/definitely/not/here.txt");
        let error = run_open(&[missing.as_os_str()], "Could not open the item").unwrap_err();
        assert!(error.to_string().starts_with("Could not open the item"));
    }
}
