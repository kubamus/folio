//! Plain-language explanations for failures on cloud and network locations.

use std::io;

use crate::cloud::is_online_only_error;

/// The error's own message, followed by a hint when the cause is a sync
/// provider or a network share (a server that is offline, a password that
/// is needed, a file that is only in the cloud).
pub fn explain(error: &io::Error) -> String {
    if is_online_only_error(error) {
        return error.to_string();
    }
    if let Some(issue) = folio_platform::cloud_issue(error) {
        return format!("{error} {}", issue.explanation());
    }
    if let Some(issue) = folio_platform::network_issue(error) {
        return format!("{error} {}", issue.explanation());
    }
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_timeouts_gain_a_hint_and_ordinary_errors_do_not() {
        let timeout = explain(&io::Error::from(io::ErrorKind::TimedOut));
        assert!(timeout.len() > io::Error::from(io::ErrorKind::TimedOut).to_string().len());
        let plain = io::Error::from(io::ErrorKind::NotFound);
        assert_eq!(explain(&plain), plain.to_string());
    }

    #[test]
    fn online_only_files_explain_themselves() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("Report.docx");
        std::fs::write(&file, "x").unwrap();
        // A regular file is local, so it is not refused.
        assert!(crate::cloud::ensure_local(&file).is_ok());
        let error = io::Error::other(crate::cloud::OnlineOnlyError::for_path(&file));
        assert!(is_online_only_error(&error));
        assert!(explain(&error).contains("Report.docx"));
    }
}
