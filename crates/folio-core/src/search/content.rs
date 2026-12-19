//! Full-text search inside files.
//!
//! Supported formats: plain text and source files (UTF-8 and UTF-16), and the
//! text of Word, Excel and PowerPoint (`.docx`, `.xlsx`, `.pptx`) and
//! OpenDocument (`.odt`, `.ods`, `.odp`) files. PDFs and other binary formats
//! are not searched.
//!
//! Content is read on demand, never stored: a search reads the candidate files
//! with a few worker threads, shows hits as they arrive, and stops when
//! cancelled. Online-only cloud files are skipped, never downloaded.

use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::mpsc,
};

use regex::Regex;
use zip::ZipArchive;

use super::index::{IndexedEntry, Snapshot};
use super::query::{EntryRef, ParsedQuery, flags};

/// The most bytes read from one text file. Longer files are searched up to
/// this point.
pub const MAX_TEXT_BYTES: u64 = 8 * 1024 * 1024;
/// Office files larger than this are skipped.
pub const MAX_OFFICE_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// The most text taken from one entry inside an Office file.
const MAX_OFFICE_ENTRY_BYTES: u64 = 4 * 1024 * 1024;
const MAX_SLIDES: usize = 200;
const MAX_SNIPPET_CHARS: usize = 160;
/// Bytes inspected for a zero byte, which marks a binary file.
const BINARY_SNIFF_BYTES: usize = 8 * 1024;
const MAX_WORKERS: usize = 4;
/// Results a worker may have waiting for the caller.
const RESULTS_PER_WORKER: usize = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ContentKind {
    Text,
    Office,
}

/// Whether the content of a file with this name can be searched.
pub fn content_kind(name: &str) -> Option<ContentKind> {
    let extension = name.rsplit_once('.')?.1.to_ascii_lowercase();
    match extension.as_str() {
        "txt" | "md" | "markdown" | "log" | "csv" | "tsv" | "json" | "jsonl" | "xml" | "html"
        | "htm" | "css" | "scss" | "js" | "mjs" | "ts" | "tsx" | "jsx" | "rs" | "py" | "rb"
        | "go" | "java" | "kt" | "c" | "h" | "cpp" | "hpp" | "cc" | "cs" | "swift" | "php"
        | "sh" | "ps1" | "bat" | "cmd" | "sql" | "yml" | "yaml" | "toml" | "ini" | "cfg"
        | "conf" | "properties" | "tex" | "srt" | "vtt" | "svg" | "rst" | "lua" | "gradle"
        | "env" | "gitignore" | "nfo" => Some(ContentKind::Text),
        "docx" | "xlsx" | "pptx" | "odt" | "ods" | "odp" => Some(ContentKind::Office),
        _ => None,
    }
}

/// Where in a file the text was found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snippet {
    /// One-based line number in the extracted text.
    pub line: usize,
    pub text: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentMatch {
    pub snippet: Snippet,
    /// How many times the first search word occurs, up to a limit.
    pub occurrences: usize,
}

/// What a query looks for inside files: every word, or a regular expression.
pub struct ContentMatcher {
    terms: Vec<String>,
    regex: Option<Regex>,
}

impl ContentMatcher {
    /// `None` when the query has no text to look for.
    pub fn from_query(query: &ParsedQuery) -> Option<Self> {
        query.has_text().then(|| Self {
            terms: query.content_terms().to_vec(),
            regex: query.content_regex().cloned(),
        })
    }

    pub fn find(&self, text: &str) -> Option<ContentMatch> {
        if let Some(regex) = &self.regex {
            let first = regex.find(text)?;
            return Some(ContentMatch {
                snippet: snippet_at(text, first.start(), first.end()),
                occurrences: regex.find_iter(text).take(20).count(),
            });
        }
        let lower = text.to_lowercase();
        if !self.terms.iter().all(|term| lower.contains(term.as_str())) {
            return None;
        }
        let first_term = self.terms.first()?;
        let occurrences = lower.matches(first_term.as_str()).take(20).count();
        // Lowercasing never changes line breaks, so the line of the first
        // occurrence is found in the lowercase text and cut from the original.
        let position = lower.find(first_term.as_str())?;
        let line_index = lower[..position].matches('\n').count();
        let line = text.lines().nth(line_index).unwrap_or_default();
        let lower_line = line.to_lowercase();
        let column = lower_line.find(first_term.as_str()).unwrap_or_default();
        // Byte offsets only line up when lowercasing kept the line's length.
        let (start, end) = if lower_line.len() == line.len() {
            (column, column + first_term.len())
        } else {
            (0, 0)
        };
        Some(ContentMatch {
            snippet: Snippet {
                line: line_index + 1,
                text: excerpt(line.trim_end_matches('\r'), start, end),
            },
            occurrences,
        })
    }
}

fn snippet_at(text: &str, start: usize, end: usize) -> Snippet {
    let line_start = text[..start].rfind('\n').map_or(0, |index| index + 1);
    let line_end = text[end..]
        .find('\n')
        .map_or(text.len(), |index| end + index);
    Snippet {
        line: text[..start].matches('\n').count() + 1,
        text: excerpt(
            text[line_start..line_end].trim_end_matches('\r'),
            start - line_start,
            end - line_start,
        ),
    }
}

/// Cut a line down to about [`MAX_SNIPPET_CHARS`] around the match.
fn excerpt(line: &str, start: usize, end: usize) -> String {
    let start = floor_boundary(line, start.min(line.len()));
    let end = floor_boundary(line, end.min(line.len())).max(start);
    let before: Vec<char> = line[..start].chars().collect();
    let after: Vec<char> = line[end..].chars().collect();
    let matched = &line[start..end];
    let room = MAX_SNIPPET_CHARS.saturating_sub(matched.chars().count());
    let take_before = before.len().min(room / 2);
    let take_after = after.len().min(room - take_before);
    let mut text = String::new();
    if take_before < before.len() {
        text.push('…');
    }
    text.extend(&before[before.len() - take_before..]);
    text.push_str(matched);
    text.extend(&after[..take_after]);
    if take_after < after.len() {
        text.push('…');
    }
    text.trim().to_owned()
}

fn floor_boundary(text: &str, mut index: usize) -> usize {
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// The searchable text of a file, or `None` when it is binary. Refuses
/// online-only files without opening them.
pub fn read_text(path: &Path, kind: ContentKind) -> io::Result<Option<String>> {
    let metadata = crate::cloud::ensure_local(path)?;
    if !metadata.is_file() {
        return Ok(None);
    }
    match kind {
        ContentKind::Text => read_plain_text(path),
        ContentKind::Office if metadata.len() <= MAX_OFFICE_FILE_BYTES => read_office_text(path),
        ContentKind::Office => Ok(None),
    }
}

fn read_plain_text(path: &Path) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take(MAX_TEXT_BYTES)
        .read_to_end(&mut bytes)?;
    Ok(decode_text(&bytes))
}

/// Decode text, recognizing UTF-16 byte order marks. `None` for binary data.
pub fn decode_text(bytes: &[u8]) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        return Some(String::from_utf16_lossy(&units));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_be_bytes(*pair))
            .collect();
        return Some(String::from_utf16_lossy(&units));
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if bytes[..bytes.len().min(BINARY_SNIFF_BYTES)].contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(bytes).into_owned())
}

fn read_office_text(path: &Path) -> io::Result<Option<String>> {
    let extension = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let mut archive = ZipArchive::new(fs::File::open(path)?).map_err(io::Error::other)?;
    let mut wanted: Vec<String> = match extension.as_str() {
        "docx" => vec!["word/document.xml".into()],
        "xlsx" => vec!["xl/sharedStrings.xml".into()],
        "odt" | "ods" | "odp" => vec!["content.xml".into()],
        "pptx" => archive
            .file_names()
            .filter(|name| name.starts_with("ppt/slides/slide") && name.ends_with(".xml"))
            .map(str::to_owned)
            .collect(),
        _ => return Ok(None),
    };
    wanted.sort();
    wanted.truncate(MAX_SLIDES);
    let mut text = String::new();
    for name in wanted {
        let Ok(entry) = archive.by_name(&name) else {
            continue;
        };
        let mut xml = Vec::new();
        entry.take(MAX_OFFICE_ENTRY_BYTES).read_to_end(&mut xml)?;
        text.push_str(&xml_text(&String::from_utf8_lossy(&xml)));
        text.push('\n');
    }
    Ok(Some(text))
}

/// The text of an XML document: paragraphs become lines, tags disappear and
/// the five predefined entities are decoded.
pub fn xml_text(xml: &str) -> String {
    let mut text = String::with_capacity(xml.len() / 3);
    let mut rest = xml;
    while let Some(open) = rest.find('<') {
        text.push_str(&rest[..open]);
        let Some(close) = rest[open..].find('>') else {
            rest = "";
            break;
        };
        let tag = &rest[open + 1..open + close];
        let name = tag
            .trim_start_matches('/')
            .split([' ', '/'])
            .next()
            .unwrap_or_default();
        let ends_line = matches!(
            name,
            "w:p" | "a:p" | "text:p" | "text:h" | "si" | "w:br" | "text:line-break"
        ) && (tag.starts_with('/') || tag.ends_with('/') || name == "w:br");
        if ends_line || matches!(name, "w:tab" | "text:tab") {
            text.push(if ends_line { '\n' } else { ' ' });
        } else if matches!(name, "c" | "row" | "w:tc" | "table:table-cell") && tag.starts_with('/')
        {
            text.push(' ');
        }
        rest = &rest[open + close + 1..];
    }
    text.push_str(rest);
    decode_entities(&text)
}

fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_owned();
    }
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// A file worth reading for a content search.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Candidate {
    pub path: PathBuf,
    pub kind: ContentKind,
    pub modified: i64,
}

/// The files of `snapshot` that pass the query's filters and whose format can
/// be searched, most recently changed first so useful hits come early.
/// Online-only files are never candidates. `folder_allowed` is asked once per
/// folder (with its path) and `entry_allowed` once per file that would
/// otherwise be a candidate, so the caller can apply what the index cannot
/// know, such as settings that changed since it was built.
pub fn candidates(
    snapshot: &Snapshot,
    query: &ParsedQuery,
    folder_allowed: &mut dyn FnMut(&str) -> bool,
    entry_allowed: &dyn Fn(&IndexedEntry) -> bool,
) -> Vec<Candidate> {
    let mut found = Vec::new();
    for folder in snapshot.folders() {
        if !query.folder_matches(folder.path()) || !folder_allowed(folder.path()) {
            continue;
        }
        for entry in folder.entries() {
            if entry.flags & (flags::FOLDER | flags::LINK | flags::ONLINE_ONLY) != 0 {
                continue;
            }
            let Some(kind) = content_kind(&entry.name) else {
                continue;
            };
            let limit = match kind {
                ContentKind::Text => u64::MAX,
                ContentKind::Office => MAX_OFFICE_FILE_BYTES,
            };
            let reference = EntryRef {
                name: &entry.name,
                flags: entry.flags,
                size: entry.size,
                modified: entry.modified,
            };
            if entry.size <= limit && query.filters.accepts(&reference) && entry_allowed(entry) {
                found.push(Candidate {
                    path: folder.path_of(entry),
                    kind,
                    modified: entry.modified,
                });
            }
        }
    }
    found.sort_by(|left, right| {
        right
            .modified
            .cmp(&left.modified)
            .then_with(|| left.path.cmp(&right.path))
    });
    found
}

/// What a content search found, one file at a time.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentHit {
    pub path: PathBuf,
    pub found: ContentMatch,
}

/// Counts for the status line.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ContentSummary {
    pub files_read: usize,
    pub unreadable: usize,
    pub online_only: usize,
}

/// Read `candidates` with a few worker threads and report every file that
/// matches. Stops early (and returns `Interrupted`) when `cancelled` is true.
/// Runs on the calling thread plus helper threads: call it from a worker.
pub fn search_content(
    candidates: &[Candidate],
    matcher: &ContentMatcher,
    cancelled: &(dyn Fn() -> bool + Sync),
    on_hit: &mut dyn FnMut(ContentHit),
) -> io::Result<ContentSummary> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let workers = std::thread::available_parallelism().map_or(2, |count| {
        count.get().saturating_sub(1).clamp(1, MAX_WORKERS)
    });
    let next = AtomicUsize::new(0);
    // Bounded, so that workers wait for the caller instead of piling up
    // results while it merges and shows them.
    let (sender, receiver) =
        mpsc::sync_channel::<Result<Option<ContentHit>, io::Error>>(workers * RESULTS_PER_WORKER);
    let mut summary = ContentSummary::default();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let sender = sender.clone();
            let next = &next;
            scope.spawn(move || {
                loop {
                    if cancelled() {
                        return;
                    }
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(candidate) = candidates.get(index) else {
                        return;
                    };
                    let outcome = read_text(&candidate.path, candidate.kind).map(|text| {
                        text.and_then(|text| matcher.find(&text))
                            .map(|found| ContentHit {
                                path: candidate.path.clone(),
                                found,
                            })
                    });
                    if sender.send(outcome).is_err() {
                        return;
                    }
                }
            });
        }
        drop(sender);
        for outcome in receiver {
            if cancelled() {
                // Dropping the receiver releases workers waiting to send.
                break;
            }
            match outcome {
                Ok(hit) => {
                    summary.files_read += 1;
                    if let Some(hit) = hit {
                        on_hit(hit);
                    }
                }
                Err(error) if crate::cloud::is_online_only_error(&error) => {
                    summary.online_only += 1;
                }
                Err(_) => summary.unreadable += 1,
            }
        }
    });
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::query::MatchMode;
    use std::io::Write;
    use tempfile::tempdir;

    fn matcher(text: &str) -> ContentMatcher {
        ContentMatcher::from_query(&ParsedQuery::parse(text, MatchMode::Contains, 0).unwrap())
            .unwrap()
    }

    #[test]
    fn matches_report_the_line_and_a_trimmed_excerpt() {
        let found = matcher("budget")
            .find("first line\nThe Quarterly BUDGET is due\nlast")
            .unwrap();
        assert_eq!(found.snippet.line, 2);
        assert_eq!(found.snippet.text, "The Quarterly BUDGET is due");
        let long = format!("{} needle {}", "a".repeat(400), "b".repeat(400));
        let excerpt = matcher("needle").find(&long).unwrap().snippet.text;
        assert!(excerpt.contains("needle") && excerpt.starts_with('…') && excerpt.ends_with('…'));
        assert!(excerpt.chars().count() <= MAX_SNIPPET_CHARS + 4);
    }

    #[test]
    fn every_word_must_appear_anywhere_in_the_file() {
        let words = matcher("alpha omega");
        assert!(words.find("alpha\n\nomega").is_some());
        assert!(words.find("alpha only").is_none());
        let regex = ContentMatcher::from_query(
            &ParsedQuery::parse(r"id-\d{3}", MatchMode::Regex, 0).unwrap(),
        )
        .unwrap();
        assert_eq!(regex.find("x\nref ID-042 y").unwrap().snippet.line, 2);
    }

    #[test]
    fn non_ascii_text_keeps_its_line_and_characters() {
        let found = matcher("straße")
            .find("İstanbul\nDie STRASSE und die Straße\n")
            .unwrap();
        assert_eq!(found.snippet.line, 2);
        assert!(found.snippet.text.contains("Straße"));
    }

    #[test]
    fn utf16_and_utf8_text_decode_and_binary_does_not() {
        assert_eq!(decode_text(b"\xEF\xBB\xBFhello").as_deref(), Some("hello"));
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain("héllo".encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        assert_eq!(decode_text(&utf16).as_deref(), Some("héllo"));
        assert_eq!(decode_text(b"abc\0def"), None);
    }

    #[test]
    fn formats_are_chosen_by_extension() {
        assert_eq!(content_kind("a.RS"), Some(ContentKind::Text));
        assert_eq!(content_kind("deck.pptx"), Some(ContentKind::Office));
        assert_eq!(content_kind("photo.jpg"), None);
        assert_eq!(content_kind("README"), None);
    }

    fn write_zip(path: &Path, entries: &[(&str, &str)]) {
        let file = fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        for (name, content) in entries {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(content.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn office_documents_are_searched_by_their_text() {
        let folder = tempdir().unwrap();
        let docx = folder.path().join("letter.docx");
        write_zip(
            &docx,
            &[(
                "word/document.xml",
                "<w:document><w:body><w:p><w:r><w:t>Dear Ann &amp; Bob</w:t></w:r></w:p>\
                 <w:p><w:r><w:t>Invoice 4711 is overdue</w:t></w:r></w:p></w:body></w:document>",
            )],
        );
        let text = read_text(&docx, ContentKind::Office).unwrap().unwrap();
        assert!(text.contains("Dear Ann & Bob\n"));
        assert_eq!(matcher("invoice 4711").find(&text).unwrap().snippet.line, 2);

        let pptx = folder.path().join("deck.pptx");
        write_zip(
            &pptx,
            &[
                (
                    "ppt/slides/slide1.xml",
                    "<p:sld><a:p><a:t>Welcome</a:t></a:p></p:sld>",
                ),
                (
                    "ppt/slides/slide2.xml",
                    "<p:sld><a:p><a:t>Roadmap</a:t></a:p></p:sld>",
                ),
            ],
        );
        let slides = read_text(&pptx, ContentKind::Office).unwrap().unwrap();
        assert!(slides.contains("Welcome") && slides.contains("Roadmap"));

        fs::write(folder.path().join("broken.docx"), b"not a zip").unwrap();
        assert!(read_text(&folder.path().join("broken.docx"), ContentKind::Office).is_err());
    }

    #[test]
    fn a_content_search_streams_matches_and_counts_what_it_skipped() {
        let folder = tempdir().unwrap();
        for index in 0..30 {
            let text = if index % 10 == 0 {
                "has the needle inside"
            } else {
                "plain"
            };
            fs::write(folder.path().join(format!("f{index}.txt")), text).unwrap();
        }
        fs::write(folder.path().join("blob.txt"), b"needle\0binary").unwrap();
        fs::write(folder.path().join("bad.docx"), b"junk").unwrap();
        let store = crate::search::index::IndexStore::new();
        store
            .scan_tree(
                folder.path(),
                &Default::default(),
                &|| false,
                &|| {},
                &mut |_| {},
            )
            .unwrap();
        let query = ParsedQuery::parse("needle", MatchMode::Contains, 0).unwrap();
        let found = candidates(&store.snapshot(), &query, &mut |_| true, &|_| true);
        assert_eq!(found.len(), 32);
        let mut hits = Vec::new();
        let summary = search_content(&found, &matcher("needle"), &|| false, &mut |hit| {
            hits.push(hit.path)
        })
        .unwrap();
        hits.sort();
        assert_eq!(hits.len(), 3);
        assert!(hits[0].ends_with("f0.txt"));
        assert_eq!(summary.unreadable, 1);
        assert_eq!(summary.files_read, 31);
    }

    #[test]
    fn a_cancelled_content_search_stops() {
        let folder = tempdir().unwrap();
        fs::write(folder.path().join("a.txt"), "needle").unwrap();
        let candidates = vec![Candidate {
            path: folder.path().join("a.txt"),
            kind: ContentKind::Text,
            modified: 0,
        }];
        let result = search_content(&candidates, &matcher("needle"), &|| true, &mut |_| {});
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
    }

    #[cfg(windows)]
    #[test]
    fn online_only_files_are_skipped_and_never_opened() {
        let folder = tempdir().unwrap();
        let remote = folder.path().join("remote.txt");
        fs::write(&remote, "needle").unwrap();
        assert!(
            std::process::Command::new("attrib.exe")
                .arg("+O")
                .arg(&remote)
                .status()
                .unwrap()
                .success()
        );
        let error = read_text(&remote, ContentKind::Text).unwrap_err();
        assert!(crate::cloud::is_online_only_error(&error));
        let summary = search_content(
            &[Candidate {
                path: remote,
                kind: ContentKind::Text,
                modified: 0,
            }],
            &matcher("needle"),
            &|| false,
            &mut |_| panic!("an online-only file must not be searched"),
        )
        .unwrap();
        assert_eq!(summary.online_only, 1);
    }
}
