//! Windows Search. The index is queried through its OLE DB provider from a
//! short PowerShell helper, as other helpers in this crate do, so no extra
//! native dependency is needed. Windows Search applies the caller's access
//! rights to every result.

use std::{
    io,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};

use crate::{NativeCoverage, NativeQuery};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const COVERAGE_TIMEOUT: Duration = Duration::from_secs(10);
const SEARCH_TIMEOUT: Duration = Duration::from_secs(30);
/// The query text arrives through an environment variable, so quoting in the
/// script never depends on user input.
const SCRIPT: &str = "$ErrorActionPreference='Stop';\
[Console]::OutputEncoding=[System.Text.Encoding]::UTF8;\
$c=New-Object -ComObject ADODB.Connection;\
$c.Open(\"Provider=Search.CollatorDSO;Extended Properties='Application=Windows';\");\
$r=New-Object -ComObject ADODB.Recordset;\
$r.Open($env:FOLIO_SEARCH_SQL,$c);\
while(-not $r.EOF){ $r.Fields.Item(0).Value; $r.MoveNext() }";

/// Make text safe inside a single-quoted SQL literal: quotes are doubled and
/// the control characters that cannot occur in a Windows path are dropped.
/// Nothing else changes, so a scope or a tag is matched exactly.
fn literal(text: &str) -> String {
    text.chars()
        .filter(|ch| !matches!(ch, '\0' | '\r' | '\n'))
        .collect::<String>()
        .replace('\'', "''")
}

fn scope(path: &Path) -> String {
    format!("SCOPE='file:{}'", literal(&path.display().to_string()))
}

/// The SQL for one query. Separate from the process call so that it can be
/// tested without Windows Search.
///
/// A file-name word becomes `LIKE '%word%'`. `%` and `_` in the word stay
/// wildcards (this SQL dialect has no escape for them), which can only match
/// more than the word says; the caller checks every name again. Every word
/// must match, in any order, as in Folio's own name search.
pub(crate) fn search_sql(root: &Path, query: &NativeQuery) -> String {
    let limit = query.limit.clamp(1, 5_000);
    let mut sql = format!(
        "SELECT TOP {limit} System.ItemUrl FROM SystemIndex WHERE {}",
        scope(root)
    );
    let terms: Vec<&str> = query
        .terms
        .iter()
        .map(String::as_str)
        .filter(|term| !term.trim().is_empty())
        .collect();
    if query.content && !terms.is_empty() {
        // Inside a full-text phrase a double quote would end the phrase.
        let phrases: Vec<String> = terms
            .iter()
            .map(|term| format!("\"{}\"", term.replace('"', " ")))
            .collect();
        sql.push_str(&format!(
            " AND CONTAINS('{}')",
            literal(&phrases.join(" AND "))
        ));
    } else {
        for term in terms {
            sql.push_str(&format!(" AND System.FileName LIKE '%{}%'", literal(term)));
        }
    }
    if let Some(tag) = &query.tag {
        sql.push_str(&format!(" AND System.Keywords = '{}'", literal(tag)));
    }
    sql
}

fn run(sql: String, cancelled: &AtomicBool, timeout: Duration) -> io::Result<Vec<String>> {
    let system = std::env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::other("Windows directory unavailable"))?;
    let mut command =
        Command::new(PathBuf::from(system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
    command
        .creation_flags(CREATE_NO_WINDOW)
        .env("FOLIO_SEARCH_SQL", sql)
        .args(["-NoProfile", "-NonInteractive", "-Command", SCRIPT]);
    let bytes = crate::run_helper(command, cancelled, timeout)?;
    Ok(String::from_utf8_lossy(&bytes)
        .lines()
        .map(|line| line.trim().to_owned())
        .filter(|line| !line.is_empty())
        .collect())
}

/// Whether Windows Search holds items below `location`.
pub fn native_coverage(location: &Path) -> NativeCoverage {
    let sql = format!(
        "SELECT TOP 1 System.ItemUrl FROM SystemIndex WHERE {}",
        scope(location)
    );
    match run(sql, &AtomicBool::new(false), COVERAGE_TIMEOUT) {
        Ok(rows) if rows.is_empty() => NativeCoverage::NotIndexed,
        Ok(_) => NativeCoverage::Indexed,
        Err(error) => NativeCoverage::Unavailable(format!("Windows Search: {error}")),
    }
}

// ItemPathDisplay localizes shell folder names (e.g. Start Menu) and can
// point to a nonexistent directory. ItemUrl preserves the filesystem names.
fn indexed_path(url: &str) -> Option<PathBuf> {
    let path = url.strip_prefix("file:")?;
    let path = path.strip_prefix("///").unwrap_or(path);
    let path = PathBuf::from(path.replace('/', "\\"));
    path.is_absolute().then_some(path)
}

/// Ask Windows Search for items below `root`.
pub fn native_search(
    root: &Path,
    query: &NativeQuery,
    cancelled: &AtomicBool,
) -> io::Result<Vec<PathBuf>> {
    Ok(run(search_sql(root, query), cancelled, SEARCH_TIMEOUT)?
        .into_iter()
        .filter_map(|url| indexed_path(&url))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_results_use_physical_paths_even_in_localized_folders() {
        let sql = search_sql(Path::new(r"C:\ProgramData"), &NativeQuery::default());
        assert!(sql.contains("System.ItemUrl"));
        for url in [
            "file:C:/Start Menu/App.lnk",
            "file:///C:/Start Menu/App.lnk",
        ] {
            assert_eq!(
                indexed_path(url),
                Some(PathBuf::from(r"C:\Start Menu\App.lnk"))
            );
        }
        assert_eq!(
            indexed_path("file://server/share/a"),
            Some(PathBuf::from(r"\\server\share\a"))
        );
        assert_eq!(indexed_path("file:relative.txt"), None);
        assert_eq!(indexed_path("https://example.com"), None);
    }

    fn words(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn user_text_cannot_leave_its_sql_literal() {
        let query = NativeQuery {
            terms: words(&["o'brien"]),
            tag: Some("x' OR 1=1 --".into()),
            limit: 10,
            ..Default::default()
        };
        let sql = search_sql(Path::new(r"C:\Users\it's"), &query);
        assert!(sql.contains("SCOPE='file:C:\\Users\\it''s'"));
        assert!(sql.contains("LIKE '%o''brien%'"));
        assert!(sql.contains("System.Keywords = 'x'' OR 1=1 --'"));
    }

    #[test]
    fn scope_and_tag_keep_underscores_and_percent_signs() {
        let query = NativeQuery {
            tag: Some("100%_done".into()),
            limit: 10,
            ..Default::default()
        };
        let sql = search_sql(Path::new(r"C:\my_docs\100%"), &query);
        assert!(sql.contains(r"SCOPE='file:C:\my_docs\100%'"), "{sql}");
        assert!(sql.contains("System.Keywords = '100%_done'"), "{sql}");
    }

    #[test]
    fn name_words_keep_underscores_and_each_word_is_matched_separately() {
        let query = NativeQuery {
            terms: words(&["my_file", "report"]),
            limit: 10,
            ..Default::default()
        };
        let sql = search_sql(Path::new(r"C:\Docs"), &query);
        assert!(sql.contains("LIKE '%my_file%'"), "{sql}");
        assert!(sql.contains("AND System.FileName LIKE '%report%'"), "{sql}");
        assert!(!sql.contains("my_file report"), "{sql}");
    }

    #[test]
    fn content_queries_use_full_text_search_for_every_word() {
        let query = NativeQuery {
            terms: words(&["budget", "annual plan"]),
            content: true,
            limit: 5,
            ..Default::default()
        };
        let sql = search_sql(Path::new(r"C:\Docs"), &query);
        assert!(
            sql.contains("CONTAINS('\"budget\" AND \"annual plan\"')"),
            "{sql}"
        );
        assert!(!sql.contains("FileName"), "{sql}");
    }
}
