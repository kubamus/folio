//! The search query language: plain words, quoted phrases, `-excluded` words
//! and `key:value` filters, matched as substrings, fuzzily, or as regular
//! expressions.
//!
//! | Filter | Meaning |
//! |---|---|
//! | `ext:pdf` | extension (several allowed) |
//! | `type:folder`, `type:file`, `type:link` | what kind of item (an extension name also works) |
//! | `kind:image` | a family: image, audio, video, document, archive, code, text |
//! | `min:1mb` `max:10mb` `size:>5mb` `size:1kb..2kb` | size, bytes or with a unit |
//! | `after:2026-01-01` `before:7d` | modified on/after or before a date, `7d` `2w` `3m` `1y` ago, `today` |
//! | `in:projects` | the folder path contains the text |
//! | `is:hidden` `is:readonly` | attributes |
//! | `tag:red` | a tag, where the platform search supports tags |

use std::{fmt, ops::RangeInclusive};

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};

/// Longest query text accepted.
pub const MAX_QUERY_LENGTH: usize = 512;
/// Memory limit for a compiled regular expression.
const REGEX_SIZE_LIMIT: usize = 1 << 20;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum MatchMode {
    /// Every word appears somewhere in the name.
    #[default]
    Contains,
    /// The letters appear in order, not necessarily next to each other.
    Fuzzy,
    /// The text is a regular expression matched against the name.
    Regex,
}

impl MatchMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Contains => "Contains",
            Self::Fuzzy => "Fuzzy",
            Self::Regex => "Regex",
        }
    }
}

/// A family of file types.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum Category {
    Image,
    Audio,
    Video,
    Document,
    Archive,
    Code,
    Text,
}

impl Category {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "image" | "images" | "picture" | "photo" => Self::Image,
            "audio" | "music" | "sound" => Self::Audio,
            "video" | "movie" => Self::Video,
            "document" | "doc" | "documents" => Self::Document,
            "archive" | "compressed" => Self::Archive,
            "code" | "source" => Self::Code,
            "text" | "plain" => Self::Text,
            _ => return None,
        })
    }

    /// The family a file extension (without the dot, any case) belongs to.
    pub fn of_extension(extension: &str) -> Option<Self> {
        let extension = extension.to_ascii_lowercase();
        Some(match extension.as_str() {
            "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "heic" | "svg"
            | "ico" | "raw" | "cr2" | "nef" | "avif" => Self::Image,
            "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "aiff" | "opus" => Self::Audio,
            "mp4" | "mkv" | "mov" | "avi" | "wmv" | "webm" | "m4v" | "flv" | "mpg" | "mpeg" => {
                Self::Video
            }
            "pdf" | "doc" | "docx" | "odt" | "rtf" | "xls" | "xlsx" | "ods" | "ppt" | "pptx"
            | "odp" | "pages" | "numbers" | "key" | "epub" => Self::Document,
            "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "cab" | "iso"
            | "dmg" => Self::Archive,
            "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "h" | "cpp" | "hpp" | "cc" | "cs"
            | "java" | "kt" | "go" | "rb" | "php" | "swift" | "sh" | "ps1" | "bat" | "lua"
            | "sql" | "html" | "htm" | "css" | "scss" | "json" | "toml" | "yaml" | "yml"
            | "xml" => Self::Code,
            "txt" | "md" | "markdown" | "log" | "csv" | "tsv" | "ini" | "cfg" | "conf" | "nfo"
            | "srt" | "tex" => Self::Text,
            _ => return None,
        })
    }
}

/// The broad class of an indexed item.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum ItemClass {
    Folder,
    File,
    Link,
}

/// Bits in [`EntryRef::flags`].
pub mod flags {
    pub const FOLDER: u8 = 1;
    pub const LINK: u8 = 2;
    pub const HIDDEN: u8 = 4;
    pub const READONLY: u8 = 8;
    /// A cloud placeholder: listed, but never opened.
    pub const ONLINE_ONLY: u8 = 16;
}

/// What the query needs to know about one item.
#[derive(Clone, Copy, Debug)]
pub struct EntryRef<'a> {
    pub name: &'a str,
    pub flags: u8,
    pub size: u64,
    /// Seconds since 1970-01-01 UTC.
    pub modified: i64,
}

impl EntryRef<'_> {
    pub fn class(&self) -> ItemClass {
        if self.flags & flags::LINK != 0 {
            ItemClass::Link
        } else if self.flags & flags::FOLDER != 0 {
            ItemClass::Folder
        } else {
            ItemClass::File
        }
    }

    pub fn extension(&self) -> &str {
        match self.name.rfind('.') {
            Some(dot) if dot > 0 && self.class() != ItemClass::Folder => &self.name[dot + 1..],
            _ => "",
        }
    }
}

/// The filters of a query. Every one that is set must hold.
#[derive(Clone, Debug, Default)]
pub struct Filters {
    pub extensions: Vec<String>,
    pub categories: Vec<Category>,
    pub classes: Vec<ItemClass>,
    pub size: Option<RangeInclusive<u64>>,
    pub after: Option<i64>,
    pub before: Option<i64>,
    /// Lowercase fragments the folder path must contain.
    pub path_contains: Vec<String>,
    pub hidden: Option<bool>,
    pub readonly: Option<bool>,
    pub tags: Vec<String>,
}

impl Filters {
    pub fn is_empty(&self) -> bool {
        self.extensions.is_empty()
            && self.categories.is_empty()
            && self.classes.is_empty()
            && self.size.is_none()
            && self.after.is_none()
            && self.before.is_none()
            && self.path_contains.is_empty()
            && self.hidden.is_none()
            && self.readonly.is_none()
            && self.tags.is_empty()
    }

    /// Whether `entry` passes every filter except the folder path, which
    /// [`ParsedQuery::folder_matches`] checks once per folder.
    pub fn accepts(&self, entry: &EntryRef<'_>) -> bool {
        if !self.classes.is_empty() && !self.classes.contains(&entry.class()) {
            return false;
        }
        if !self.extensions.is_empty()
            && !self
                .extensions
                .iter()
                .any(|name| name.eq_ignore_ascii_case(entry.extension()))
        {
            return false;
        }
        if !self.categories.is_empty()
            && !Category::of_extension(entry.extension())
                .is_some_and(|category| self.categories.contains(&category))
        {
            return false;
        }
        // Size and date filters apply to files. A folder's own size is not
        // meaningful.
        if entry.class() != ItemClass::Folder {
            if let Some(range) = &self.size
                && !range.contains(&entry.size)
            {
                return false;
            }
        } else if self.size.is_some() {
            return false;
        }
        if self.after.is_some_and(|after| entry.modified < after)
            || self.before.is_some_and(|before| entry.modified >= before)
        {
            return false;
        }
        if self
            .hidden
            .is_some_and(|hidden| hidden != (entry.flags & flags::HIDDEN != 0))
            || self
                .readonly
                .is_some_and(|readonly| readonly != (entry.flags & flags::READONLY != 0))
        {
            return false;
        }
        true
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum QueryError {
    TooLong,
    InvalidFilter(String),
    InvalidRegex(String),
}

impl fmt::Display for QueryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLong => write!(
                formatter,
                "Search text is longer than {MAX_QUERY_LENGTH} characters."
            ),
            Self::InvalidFilter(word) => write!(formatter, "Check the filter “{word}”."),
            Self::InvalidRegex(message) => {
                write!(formatter, "Not a valid regular expression. {message}")
            }
        }
    }
}

impl std::error::Error for QueryError {}

/// A query ready to run.
#[derive(Clone, Debug)]
pub struct ParsedQuery {
    mode: MatchMode,
    /// Lowercase words that must all appear (`Contains`), or the letters to
    /// match in order (`Fuzzy`, one entry without spaces).
    terms: Vec<String>,
    excluded: Vec<String>,
    regex: Option<Regex>,
    pub filters: Filters,
}

impl ParsedQuery {
    /// Parse `text`. `now` is the current time in seconds since 1970, used for
    /// relative dates.
    pub fn parse(text: &str, mode: MatchMode, now: i64) -> Result<Self, QueryError> {
        if text.chars().count() > MAX_QUERY_LENGTH {
            return Err(QueryError::TooLong);
        }
        let mut filters = Filters::default();
        let mut terms = Vec::new();
        let mut excluded = Vec::new();
        // A regular expression is one pattern, so its characters (spaces,
        // `-`, `:`) are never read as syntax.
        if mode == MatchMode::Regex {
            let regex = (!text.trim().is_empty())
                .then(|| {
                    RegexBuilder::new(text.trim())
                        .case_insensitive(true)
                        .size_limit(REGEX_SIZE_LIMIT)
                        .build()
                        .map_err(|error| QueryError::InvalidRegex(first_line(&error.to_string())))
                })
                .transpose()?;
            return Ok(Self {
                mode,
                terms,
                excluded,
                regex,
                filters,
            });
        }
        for token in tokenize(text) {
            if token.quoted {
                terms.push(token.text.to_lowercase());
                continue;
            }
            let word = token.text.as_str();
            if let Some(rest) = word.strip_prefix('-')
                && !rest.is_empty()
                && !rest.starts_with('-')
            {
                excluded.push(rest.to_lowercase());
                continue;
            }
            match word.split_once(':') {
                Some((key, value)) if apply_filter(&mut filters, key, value, now)? => {}
                _ => terms.push(word.to_lowercase()),
            }
        }
        if mode == MatchMode::Fuzzy {
            let pattern: String = terms
                .concat()
                .chars()
                .filter(|ch| !ch.is_whitespace())
                .collect();
            terms = if pattern.is_empty() {
                Vec::new()
            } else {
                vec![pattern]
            };
        }
        Ok(Self {
            mode,
            terms,
            excluded,
            regex: None,
            filters,
        })
    }

    pub fn mode(&self) -> MatchMode {
        self.mode
    }

    /// The words to look for inside file content.
    pub fn content_terms(&self) -> &[String] {
        &self.terms
    }

    pub fn content_regex(&self) -> Option<&Regex> {
        self.regex.as_ref()
    }

    /// Whether the query names something to match, not only filters.
    pub fn has_text(&self) -> bool {
        !self.terms.is_empty() || self.regex.is_some()
    }

    pub fn is_empty(&self) -> bool {
        !self.has_text() && self.filters.is_empty()
    }

    /// Whether a folder can hold results. Checked once per folder.
    pub fn folder_matches(&self, folder_path: &str) -> bool {
        self.filters.path_contains.is_empty() || {
            let lower = folder_path.to_lowercase();
            self.filters
                .path_contains
                .iter()
                .all(|fragment| lower.contains(fragment.as_str()))
        }
    }

    /// The filter and name checks together, with a score for ranking. `None`
    /// when `entry` does not match.
    pub fn score(&self, entry: &EntryRef<'_>) -> Option<i32> {
        if !self.filters.accepts(entry) {
            return None;
        }
        self.name_score(entry.name)
    }

    /// Score the name alone. Higher is better. `None` when it does not match.
    pub fn name_score(&self, name: &str) -> Option<i32> {
        if !self.excluded.is_empty()
            && self
                .excluded
                .iter()
                .any(|word| contains_ci(name, word).is_some())
        {
            return None;
        }
        if let Some(regex) = &self.regex {
            let found = regex.find(name)?;
            let whole = found.start() == 0 && found.end() == name.len();
            return Some(
                300 + if whole { 300 } else { 0 } + if found.start() == 0 { 150 } else { 0 }
                    - name.len().min(100) as i32,
            );
        }
        if self.terms.is_empty() {
            return Some(0);
        }
        match self.mode {
            MatchMode::Contains => {
                let mut total = 0;
                for term in &self.terms {
                    total += contains_score(name, term)?;
                }
                Some(total)
            }
            MatchMode::Fuzzy => fuzzy_score(name, &self.terms[0]),
            MatchMode::Regex => Some(0),
        }
    }
}

fn first_line(text: &str) -> String {
    text.lines()
        .rfind(|line| !line.trim().is_empty())
        .unwrap_or_default()
        .trim()
        .to_owned()
}

struct Token {
    text: String,
    quoted: bool,
}

/// Split on whitespace, keeping `"quoted phrases"` together.
fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut in_quotes = false;
    for ch in text.chars() {
        match ch {
            '"' => {
                if in_quotes && !current.is_empty() {
                    tokens.push(Token {
                        text: std::mem::take(&mut current),
                        quoted: true,
                    });
                }
                in_quotes = !in_quotes;
                quoted = in_quotes;
            }
            ch if ch.is_whitespace() && !in_quotes => {
                if !current.is_empty() {
                    tokens.push(Token {
                        text: std::mem::take(&mut current),
                        quoted: false,
                    });
                }
            }
            ch => current.push(ch),
        }
    }
    if !current.is_empty() {
        tokens.push(Token {
            text: current,
            quoted: quoted && in_quotes,
        });
    }
    tokens
}

/// Apply `key:value`. `Ok(false)` means the key is not a filter, so the word
/// is searched for as text.
fn apply_filter(
    filters: &mut Filters,
    key: &str,
    value: &str,
    now: i64,
) -> Result<bool, QueryError> {
    let invalid = || QueryError::InvalidFilter(format!("{key}:{value}"));
    let lower = value.to_lowercase();
    match key.to_lowercase().as_str() {
        "ext" => filters
            .extensions
            .push(lower.trim_start_matches('.').to_owned()),
        "type" => match lower.as_str() {
            "folder" | "dir" | "directory" => filters.classes.push(ItemClass::Folder),
            "file" => filters.classes.push(ItemClass::File),
            "link" | "symlink" => filters.classes.push(ItemClass::Link),
            other => filters
                .extensions
                .push(other.trim_start_matches('.').to_owned()),
        },
        "kind" => match Category::parse(&lower) {
            Some(category) => filters.categories.push(category),
            None if matches!(lower.as_str(), "folder" | "file" | "link") => {
                return apply_filter(filters, "type", value, now);
            }
            None => return Err(invalid()),
        },
        "min" => {
            let min = parse_size(&lower).ok_or_else(invalid)?;
            let range = filters.size.take().unwrap_or(0..=u64::MAX);
            filters.size = Some(min.max(*range.start())..=*range.end());
        }
        "max" => {
            let max = parse_size(&lower).ok_or_else(invalid)?;
            let range = filters.size.take().unwrap_or(0..=u64::MAX);
            filters.size = Some(*range.start()..=max.min(*range.end()));
        }
        "size" => {
            let range = parse_size_expression(&lower).ok_or_else(invalid)?;
            filters.size = Some(range);
        }
        "after" => filters.after = Some(parse_date(&lower, now).ok_or_else(invalid)?),
        "before" => filters.before = Some(parse_date(&lower, now).ok_or_else(invalid)?),
        "in" if !value.is_empty() => filters.path_contains.push(lower.replace('\\', "/")),
        "is" => match lower.as_str() {
            "hidden" => filters.hidden = Some(true),
            "visible" => filters.hidden = Some(false),
            "readonly" => filters.readonly = Some(true),
            "writable" => filters.readonly = Some(false),
            "folder" => filters.classes.push(ItemClass::Folder),
            "file" => filters.classes.push(ItemClass::File),
            "link" => filters.classes.push(ItemClass::Link),
            _ => return Err(invalid()),
        },
        "tag" if !value.is_empty() => filters.tags.push(value.to_owned()),
        _ => return Ok(false),
    }
    Ok(true)
}

/// `1024`, `10kb`, `2.5mb`, `3gib`. Units are powers of 1024.
pub fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let split = text
        .find(|ch: char| !(ch.is_ascii_digit() || ch == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(split);
    let number: f64 = number.parse().ok()?;
    let factor: f64 = match unit.trim() {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    let bytes = number * factor;
    (bytes.is_finite() && bytes >= 0.0 && bytes < u64::MAX as f64).then_some(bytes as u64)
}

fn parse_size_expression(text: &str) -> Option<RangeInclusive<u64>> {
    if let Some((low, high)) = text.split_once("..") {
        let low = if low.is_empty() { 0 } else { parse_size(low)? };
        let high = if high.is_empty() {
            u64::MAX
        } else {
            parse_size(high)?
        };
        return Some(low..=high);
    }
    if let Some(rest) = text.strip_prefix(">=") {
        return Some(parse_size(rest)?..=u64::MAX);
    }
    if let Some(rest) = text.strip_prefix('>') {
        return Some(parse_size(rest)?.checked_add(1)?..=u64::MAX);
    }
    if let Some(rest) = text.strip_prefix("<=") {
        return Some(0..=parse_size(rest)?);
    }
    if let Some(rest) = text.strip_prefix('<') {
        return Some(0..=parse_size(rest)?.checked_sub(1)?);
    }
    let exact = parse_size(text)?;
    Some(exact..=exact)
}

const SECONDS_PER_DAY: i64 = 86_400;

/// Days since 1970-01-01 for a civil date (proleptic Gregorian).
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// `2026-03-14`, `today`, `yesterday`, or an age: `7d`, `2w`, `3m`, `1y`.
fn parse_date(text: &str, now: i64) -> Option<i64> {
    let today = now.div_euclid(SECONDS_PER_DAY) * SECONDS_PER_DAY;
    match text {
        "today" => return Some(today),
        "yesterday" => return Some(today - SECONDS_PER_DAY),
        _ => {}
    }
    if let Some(unit) = text.chars().last().filter(char::is_ascii_alphabetic) {
        let count: i64 = text[..text.len() - 1].parse().ok()?;
        let days = match unit {
            'd' => count,
            'w' => count.checked_mul(7)?,
            'm' => count.checked_mul(30)?,
            'y' => count.checked_mul(365)?,
            _ => return None,
        };
        return today.checked_sub(days.checked_mul(SECONDS_PER_DAY)?);
    }
    let mut parts = text.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some()
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(1..=9999).contains(&year)
    {
        return None;
    }
    Some(days_from_civil(year, month, day) * SECONDS_PER_DAY)
}

/// Case-insensitive substring search. `needle` must already be lowercase.
/// Returns the byte offset in `haystack`.
pub fn contains_ci(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let needle = needle.as_bytes();
        // Compare without allocating a lowercase copy of every name.
        return haystack
            .as_bytes()
            .windows(needle.len())
            .position(|window| window.eq_ignore_ascii_case(needle));
    }
    haystack.to_lowercase().find(needle)
}

fn contains_score(name: &str, term: &str) -> Option<i32> {
    let position = contains_ci(name, term)?;
    let mut score = 100;
    if name.len() == term.len() {
        score += 500;
    } else if position == 0 {
        score += 250;
    } else if name[..position]
        .chars()
        .next_back()
        .is_some_and(|before| !before.is_alphanumeric())
    {
        score += 150;
    }
    // A stem that equals the term (`report` for `report.pdf`) is nearly exact.
    if let Some(dot) = name.rfind('.')
        && dot == term.len()
        && position == 0
    {
        score += 200;
    }
    score -= (name.len().saturating_sub(term.len())).min(60) as i32;
    Some(score)
}

/// Score a subsequence match of `pattern` (lowercase, no spaces) in `name`.
fn fuzzy_score(name: &str, pattern: &str) -> Option<i32> {
    let name_chars: Vec<char> = name.chars().flat_map(char::to_lowercase).collect();
    let mut next = 0usize;
    let mut score = 0i32;
    let mut previous: Option<usize> = None;
    for wanted in pattern.chars() {
        let found = (next..name_chars.len()).find(|&index| name_chars[index] == wanted)?;
        score += 10;
        if previous.is_some_and(|before| before + 1 == found) {
            score += 15;
        }
        let boundary = found == 0
            || !name_chars[found - 1].is_alphanumeric()
            || (name_chars[found - 1].is_lowercase()
                && name.chars().nth(found).is_some_and(char::is_uppercase));
        if boundary {
            score += 12;
        }
        if let Some(before) = previous {
            score -= (found - before - 1).min(8) as i32;
        } else {
            score -= found.min(10) as i32;
        }
        previous = Some(found);
        next = found + 1;
    }
    // Longer names are weaker matches for the same letters.
    Some(score - (name_chars.len() / 4) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn parse(text: &str) -> ParsedQuery {
        ParsedQuery::parse(text, MatchMode::Contains, NOW).unwrap()
    }

    fn file(name: &str, size: u64, modified: i64) -> EntryRef<'_> {
        EntryRef {
            name,
            flags: 0,
            size,
            modified,
        }
    }

    #[test]
    fn words_must_all_appear_and_exact_names_rank_first() {
        let query = parse("annual report");
        assert!(query.score(&file("Annual-Report-2026.pdf", 1, 0)).is_some());
        assert!(query.score(&file("annual.pdf", 1, 0)).is_none());
        let exact = parse("report");
        let best = exact.score(&file("report.pdf", 1, 0)).unwrap();
        let prefix = exact.score(&file("report-final.pdf", 1, 0)).unwrap();
        let inside = exact.score(&file("my_report.pdf", 1, 0)).unwrap();
        let buried = exact.score(&file("xreportx.pdf", 1, 0)).unwrap();
        assert!(best > prefix && prefix > inside && inside > buried);
    }

    #[test]
    fn quoted_phrases_and_exclusions() {
        let query = parse("\"tax return\" -draft");
        assert!(query.score(&file("2025 tax return.pdf", 1, 0)).is_some());
        assert!(query.score(&file("tax return draft.pdf", 1, 0)).is_none());
        assert!(query.score(&file("tax-return.pdf", 1, 0)).is_none());
    }

    #[test]
    fn filters_combine_and_unknown_keys_are_text() {
        let query = parse("ext:pdf min:1kb max:1mb after:2026-01-01");
        let after = days_from_civil(2026, 1, 2) * SECONDS_PER_DAY;
        assert!(query.score(&file("a.PDF", 2048, after)).is_some());
        assert!(query.score(&file("a.pdf", 10, after)).is_none());
        assert!(query.score(&file("a.pdf", 2048, 0)).is_none());
        assert!(query.score(&file("a.txt", 2048, after)).is_none());
        let time = parse("meeting 10:30");
        assert!(time.score(&file("meeting 10:30.txt", 1, 0)).is_some());
    }

    #[test]
    fn size_expressions_and_relative_dates() {
        let query = parse("size:>5mb");
        assert!(query.score(&file("a", 5 * 1024 * 1024 + 1, 0)).is_some());
        assert!(query.score(&file("a", 5 * 1024 * 1024, 0)).is_none());
        let range = parse("size:1kb..2kb");
        assert!(range.score(&file("a", 1500, 0)).is_some());
        assert!(range.score(&file("a", 3000, 0)).is_none());
        let recent = parse("after:7d");
        assert!(
            recent
                .score(&file("a", 1, NOW - 3 * SECONDS_PER_DAY))
                .is_some()
        );
        assert!(
            recent
                .score(&file("a", 1, NOW - 30 * SECONDS_PER_DAY))
                .is_none()
        );
        assert_eq!(parse_size("2.5mb"), Some(2_621_440));
        assert_eq!(parse_size("12x"), None);
        assert_eq!(
            ParsedQuery::parse("min:big", MatchMode::Contains, NOW).unwrap_err(),
            QueryError::InvalidFilter("min:big".into())
        );
    }

    #[test]
    fn types_kinds_and_attributes() {
        let folder = EntryRef {
            name: "Photos",
            flags: flags::FOLDER,
            size: 0,
            modified: 0,
        };
        assert!(parse("type:folder").score(&folder).is_some());
        assert!(parse("type:file").score(&folder).is_none());
        assert!(parse("kind:image").score(&file("a.JPG", 1, 0)).is_some());
        assert!(parse("kind:image").score(&file("a.txt", 1, 0)).is_none());
        assert!(parse("type:png").score(&file("a.png", 1, 0)).is_some());
        let hidden = EntryRef {
            name: ".env",
            flags: flags::HIDDEN,
            size: 1,
            modified: 0,
        };
        assert!(parse("is:hidden").score(&hidden).is_some());
        assert!(parse("is:hidden").score(&file("a", 1, 0)).is_none());
        assert!(parse("size:>1kb").score(&folder).is_none());
        assert_eq!(
            parse("tag:red in:Projects\\2026").filters.path_contains,
            vec!["projects/2026"]
        );
    }

    #[test]
    fn fuzzy_matching_prefers_tight_boundary_matches() {
        let query = ParsedQuery::parse("rpt", MatchMode::Fuzzy, NOW).unwrap();
        let tight = query.name_score("report.txt").unwrap();
        let loose = query
            .name_score("a really long string of random pointless text.txt")
            .unwrap();
        assert!(tight > loose);
        assert!(query.name_score("notes.txt").is_none());
        // Spaces in the query are ignored, so "qtr rpt" finds a title.
        let spaced = ParsedQuery::parse("qtr rpt", MatchMode::Fuzzy, NOW).unwrap();
        assert!(spaced.name_score("Quarterly Report.xlsx").is_some());
        assert!(
            ParsedQuery::parse("xyz", MatchMode::Fuzzy, NOW)
                .unwrap()
                .name_score("abc")
                .is_none()
        );
    }

    #[test]
    fn regular_expressions_match_names_and_report_mistakes() {
        let query = ParsedQuery::parse(r"^IMG_\d{4}\.jpe?g$", MatchMode::Regex, NOW).unwrap();
        assert!(query.name_score("img_0042.JPG").is_some());
        assert!(query.name_score("img_42.jpg").is_none());
        let error = ParsedQuery::parse("(unclosed", MatchMode::Regex, NOW).unwrap_err();
        assert!(matches!(error, QueryError::InvalidRegex(_)), "{error:?}");
        // Spaces and colons belong to the pattern in regex mode.
        let spaced = ParsedQuery::parse("a b:c", MatchMode::Regex, NOW).unwrap();
        assert!(spaced.name_score("xa b:cx").is_some());
    }

    #[test]
    fn a_pattern_that_would_need_huge_memory_is_rejected() {
        let result = ParsedQuery::parse("(a{1000}){1000}", MatchMode::Regex, NOW);
        assert!(matches!(result, Err(QueryError::InvalidRegex(_))));
    }

    #[test]
    fn overlong_queries_are_refused() {
        let text = "a".repeat(MAX_QUERY_LENGTH + 1);
        assert_eq!(
            ParsedQuery::parse(&text, MatchMode::Contains, NOW).unwrap_err(),
            QueryError::TooLong
        );
    }

    #[test]
    fn unicode_names_match_case_insensitively() {
        let query = parse("café");
        assert!(query.name_score("Le CAFÉ.txt").is_some());
        assert_eq!(contains_ci("Straße", "straße"), Some(0));
    }

    #[test]
    fn dates_convert_from_the_calendar() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        assert_eq!(parse_date("2026-13-01", NOW), None);
        assert_eq!(parse_date("today", NOW), Some(NOW - NOW % SECONDS_PER_DAY));
    }
}
