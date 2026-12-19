//! Spotlight. The index is queried with the system's own `mdfind`, which
//! applies the caller's access rights to every result.

use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};

use crate::{NativeCoverage, NativeQuery};

const COVERAGE_TIMEOUT: Duration = Duration::from_secs(10);
const SEARCH_TIMEOUT: Duration = Duration::from_secs(30);

/// Escape text for a double-quoted Spotlight query string.
fn quoted(text: &str) -> String {
    text.chars()
        .filter(|ch| !ch.is_control())
        .flat_map(|ch| match ch {
            '"' | '\\' | '*' => vec!['\\', ch],
            other => vec![other],
        })
        .collect()
}

/// The Spotlight query expression for `query`: every word must match, in any
/// order. The trailing `c` makes the match case-insensitive and `d`
/// diacritic-insensitive.
pub(crate) fn query_expression(query: &NativeQuery) -> String {
    let mut parts = Vec::new();
    for term in &query.terms {
        let text = quoted(term);
        if text.trim().is_empty() {
            continue;
        }
        if query.content {
            parts.push(format!("kMDItemTextContent == \"{text}\"cd"));
        } else {
            parts.push(format!("kMDItemFSName == \"*{text}*\"cd"));
        }
    }
    if let Some(tag) = &query.tag {
        parts.push(format!("kMDItemUserTags == \"{}\"cd", quoted(tag)));
    }
    if parts.is_empty() {
        "kMDItemFSName == \"*\"".into()
    } else {
        parts.join(" && ")
    }
}

/// Whether Spotlight indexes the volume that holds `location`.
pub fn native_coverage(location: &Path) -> NativeCoverage {
    let mut command = Command::new("/usr/bin/mdutil");
    command.arg("-s").arg(location);
    match crate::run_helper(command, &AtomicBool::new(false), COVERAGE_TIMEOUT) {
        Ok(output) => parse_mdutil_status(&String::from_utf8_lossy(&output)),
        Err(error) => NativeCoverage::Unavailable(format!("Spotlight: {error}")),
    }
}

pub(crate) fn parse_mdutil_status(output: &str) -> NativeCoverage {
    let text = output.to_lowercase();
    if text.contains("indexing enabled") {
        NativeCoverage::Indexed
    } else if text.contains("indexing disabled") || text.contains("no index") {
        NativeCoverage::NotIndexed
    } else {
        NativeCoverage::Unavailable("Spotlight did not report a status".into())
    }
}

/// Ask Spotlight for items below `root`.
pub fn native_search(
    root: &Path,
    query: &NativeQuery,
    cancelled: &AtomicBool,
) -> io::Result<Vec<PathBuf>> {
    let mut command = Command::new("/usr/bin/mdfind");
    command
        .arg("-onlyin")
        .arg(root)
        .arg(query_expression(query));
    let output = crate::run_helper(command, cancelled, SEARCH_TIMEOUT)?;
    Ok(String::from_utf8_lossy(&output)
        .lines()
        .take(query.limit.clamp(1, 5_000))
        .map(PathBuf::from)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_text_is_quoted_for_spotlight() {
        let query = NativeQuery {
            terms: vec!["a\"b*".into()],
            tag: Some("Red".into()),
            limit: 10,
            ..Default::default()
        };
        assert_eq!(
            query_expression(&query),
            "kMDItemFSName == \"*a\\\"b\\**\"cd && kMDItemUserTags == \"Red\"cd"
        );
    }

    #[test]
    fn every_word_must_match_separately() {
        let query = NativeQuery {
            terms: vec!["annual".into(), "plan b".into()],
            content: true,
            limit: 10,
            ..Default::default()
        };
        assert_eq!(
            query_expression(&query),
            "kMDItemTextContent == \"annual\"cd && kMDItemTextContent == \"plan b\"cd"
        );
    }

    #[test]
    fn mdutil_output_maps_to_coverage() {
        assert_eq!(
            parse_mdutil_status("/System/Volumes/Data:\n\tIndexing enabled."),
            NativeCoverage::Indexed
        );
        assert_eq!(
            parse_mdutil_status("/Volumes/X:\n\tIndexing disabled."),
            NativeCoverage::NotIndexed
        );
    }
}
