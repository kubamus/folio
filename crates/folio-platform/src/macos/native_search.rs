//! Spotlight. The index is queried with the system's own `mdfind`, which
//! applies the caller's access rights to every result.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};

use crate::{NativeCoverage, NativeQuery};

const COVERAGE_TIMEOUT: Duration = Duration::from_secs(10);
const SEARCH_TIMEOUT: Duration = Duration::from_secs(30);
/// How many items of a folder are looked up to see whether Spotlight covers it.
/// More than one, because an item created moments ago may not be indexed yet.
const PROBED_ITEMS: usize = 16;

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
            // Without the wildcards Spotlight only matches whole words.
            parts.push(format!("kMDItemTextContent == \"*{text}*\"cd"));
        } else {
            parts.push(format!("kMDItemFSName == \"*{text}*\"cd"));
        }
    }
    if let Some(tag) = &query.tag {
        parts.push(format!("kMDItemUserTags == \"{}\"cd", quoted(tag)));
    }
    if parts.is_empty() {
        // Every item. A lone `*` wildcard matches nothing.
        "kMDItemFSName != \"\"".into()
    } else {
        parts.join(" && ")
    }
}

/// Whether Spotlight knows what `location` holds.
///
/// `mdutil -s` only answers for a whole volume, and an indexed volume still has
/// folders that Spotlight skips, such as `/private/tmp` and hidden ones.
/// Trusting it would hide everything in those folders. So this looks up a few
/// items of the folder by their exact names instead, which stays fast however
/// large the folder is. An empty folder counts as not indexed.
pub fn native_coverage(location: &Path) -> NativeCoverage {
    let names = match visible_item_names(location) {
        Ok(names) => names,
        Err(error) => return NativeCoverage::Unavailable(format!("Spotlight: {error}")),
    };
    if names.is_empty() {
        return NativeCoverage::NotIndexed;
    }
    let command = mdfind(location, &any_of_these_names(&names));
    match crate::run_helper(command, &AtomicBool::new(false), COVERAGE_TIMEOUT) {
        Ok(output) if output.is_empty() => NativeCoverage::NotIndexed,
        Ok(_) => NativeCoverage::Indexed,
        Err(error) => NativeCoverage::Unavailable(format!("Spotlight: {error}")),
    }
}

/// The names of up to [`PROBED_ITEMS`] items directly in `folder`, without the
/// dot files that Spotlight never indexes.
fn visible_item_names(folder: &Path) -> io::Result<Vec<String>> {
    Ok(fs::read_dir(folder)?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| !name.starts_with('.'))
        .take(PROBED_ITEMS)
        .collect())
}

fn any_of_these_names(names: &[String]) -> String {
    names
        .iter()
        .map(|name| format!("kMDItemFSName == \"{}\"", quoted(name)))
        .collect::<Vec<_>>()
        .join(" || ")
}

fn mdfind(root: &Path, expression: &str) -> Command {
    let mut command = Command::new("/usr/bin/mdfind");
    command.arg("-onlyin").arg(root).arg(expression);
    command
}

/// Ask Spotlight for items below `root`.
pub fn native_search(
    root: &Path,
    query: &NativeQuery,
    cancelled: &AtomicBool,
) -> io::Result<Vec<PathBuf>> {
    let command = mdfind(root, &query_expression(query));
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
            "kMDItemTextContent == \"*annual*\"cd && kMDItemTextContent == \"*plan b*\"cd"
        );
    }

    #[test]
    fn a_query_without_words_asks_for_every_item() {
        assert_eq!(
            query_expression(&NativeQuery::default()),
            "kMDItemFSName != \"\""
        );
    }

    #[test]
    fn coverage_looks_up_exact_names_and_skips_dot_files() {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join(".hidden"), b"x").unwrap();
        fs::write(folder.path().join("a \"b\"*.txt"), b"x").unwrap();
        let names = visible_item_names(folder.path()).unwrap();
        assert_eq!(names, ["a \"b\"*.txt"]);
        assert_eq!(
            any_of_these_names(&["one".into(), names[0].clone()]),
            "kMDItemFSName == \"one\" || kMDItemFSName == \"a \\\"b\\\"\\*.txt\""
        );
    }

    #[test]
    fn folders_that_spotlight_skips_are_not_reported_as_indexed() {
        // Spotlight never indexes hidden folders, whatever the volume says.
        let parent = tempfile::tempdir().unwrap();
        let hidden = parent.path().join(".hidden");
        fs::create_dir(&hidden).unwrap();
        assert_eq!(native_coverage(&hidden), NativeCoverage::NotIndexed);
        fs::write(hidden.join("report.txt"), b"x").unwrap();
        assert_eq!(native_coverage(&hidden), NativeCoverage::NotIndexed);
        assert!(matches!(
            native_coverage(&parent.path().join("missing")),
            NativeCoverage::Unavailable(_)
        ));
    }

    #[test]
    #[ignore = "Needs a Mac whose Spotlight index is turned on and complete"]
    fn spotlight_finds_a_system_application() {
        let applications = Path::new("/System/Applications");
        assert_eq!(native_coverage(applications), NativeCoverage::Indexed);
        let query = NativeQuery {
            terms: vec!["CALCUL".into(), "app".into()],
            limit: 10,
            ..Default::default()
        };
        let found = native_search(applications, &query, &AtomicBool::new(false)).unwrap();
        assert!(
            found.contains(&applications.join("Calculator.app")),
            "{found:?}"
        );
    }
}
