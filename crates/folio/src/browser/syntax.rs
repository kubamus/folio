//! Lightweight syntax highlighting, Office document text extraction, and font
//! metadata parsing for Phase 2 previews. Runs exclusively on background
//! threads with strict byte limits.

use std::{
    fs,
    io::{self, Read},
    path::Path,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TokenKind {
    Plain,
    Keyword,
    StringLit,
    Comment,
    Number,
}

#[derive(Clone, Debug)]
pub(super) struct CodeLine {
    pub number: usize,
    pub tokens: Vec<(TokenKind, String)>,
}

pub(super) fn detect_code_language(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some("Rust"),
        "js" | "mjs" | "cjs" | "jsx" => Some("JavaScript"),
        "ts" | "tsx" => Some("TypeScript"),
        "py" => Some("Python"),
        "c" | "h" => Some("C"),
        "cc" | "cpp" | "cxx" | "hpp" => Some("C++"),
        "go" => Some("Go"),
        "java" => Some("Java"),
        "swift" => Some("Swift"),
        "json" => Some("JSON"),
        "toml" => Some("TOML"),
        "yaml" | "yml" => Some("YAML"),
        "html" | "htm" | "xml" => Some("Markup"),
        "css" | "scss" => Some("CSS"),
        "sh" | "bash" | "zsh" => Some("Shell"),
        "sql" => Some("SQL"),
        _ => None,
    }
}

fn is_keyword(word: &str) -> bool {
    matches!(
        word,
        "fn" | "let"
            | "mut"
            | "pub"
            | "struct"
            | "enum"
            | "impl"
            | "trait"
            | "use"
            | "mod"
            | "match"
            | "if"
            | "else"
            | "for"
            | "while"
            | "loop"
            | "return"
            | "async"
            | "await"
            | "const"
            | "static"
            | "type"
            | "where"
            | "true"
            | "false"
            | "None"
            | "Some"
            | "Ok"
            | "Err"
            | "function"
            | "class"
            | "import"
            | "export"
            | "from"
            | "def"
            | "pass"
            | "with"
            | "try"
            | "catch"
            | "switch"
            | "case"
            | "break"
            | "continue"
            | "package"
            | "func"
            | "var"
            | "SELECT"
            | "FROM"
            | "WHERE"
    )
}

pub(super) fn highlight_code(source: &str, max_lines: usize) -> Vec<CodeLine> {
    source
        .lines()
        .take(max_lines)
        .enumerate()
        .map(|(index, line)| CodeLine {
            number: index + 1,
            tokens: tokenize_line(line),
        })
        .collect()
}

fn tokenize_line(line: &str) -> Vec<(TokenKind, String)> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        // Line comments: // or #
        if (chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '/')
            || (chars[i] == '#' && (i == 0 || chars[i - 1].is_whitespace()))
        {
            let rest: String = chars[i..].iter().collect();
            tokens.push((TokenKind::Comment, rest));
            break;
        }
        // Quoted strings
        if chars[i] == '"' || chars[i] == '\'' {
            let quote = chars[i];
            let start = i;
            i += 1;
            while i < chars.len() {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 2;
                    continue;
                }
                if chars[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let text: String = chars[start..i].iter().collect();
            tokens.push((TokenKind::StringLit, text));
            continue;
        }
        // Numbers
        if chars[i].is_ascii_digit()
            && (i == 0 || (!chars[i - 1].is_alphanumeric() && chars[i - 1] != '_'))
        {
            let start = i;
            while i < chars.len()
                && (chars[i].is_ascii_alphanumeric() || chars[i] == '.' || chars[i] == '_')
            {
                i += 1;
            }
            let text: String = chars[start..i].iter().collect();
            tokens.push((TokenKind::Number, text));
            continue;
        }
        // Identifiers / keywords
        if chars[i].is_alphabetic() || chars[i] == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            let kind = if is_keyword(&word) {
                TokenKind::Keyword
            } else {
                TokenKind::Plain
            };
            tokens.push((kind, word));
            continue;
        }
        // Plain punctuation / whitespace run
        let start = i;
        i += 1;
        while i < chars.len()
            && !chars[i].is_alphanumeric()
            && chars[i] != '_'
            && chars[i] != '"'
            && chars[i] != '\''
            && chars[i] != '/'
            && chars[i] != '#'
        {
            i += 1;
        }
        let text: String = chars[start..i].iter().collect();
        tokens.push((TokenKind::Plain, text));
    }
    tokens
}

pub(super) fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "md" | "markdown" | "mdx"))
}

pub(super) fn is_font(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "ttf" => Some("TrueType Font"),
        "otf" => Some("OpenType Font"),
        "woff" => Some("WOFF Font"),
        "woff2" => Some("WOFF2 Font"),
        _ => None,
    }
}

pub(super) fn is_audio(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp3" => Some("MP3 Audio"),
        "wav" => Some("WAV Audio"),
        "flac" => Some("FLAC Audio"),
        "aac" | "m4a" => Some("AAC Audio"),
        "ogg" | "opus" => Some("Ogg Audio"),
        "aiff" | "aif" => Some("AIFF Audio"),
        _ => None,
    }
}

pub(super) fn is_video(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "mp4" | "m4v" => Some("MP4 Video"),
        "mov" => Some("QuickTime Video"),
        "mkv" => Some("Matroska Video"),
        "webm" => Some("WebM Video"),
        "avi" => Some("AVI Video"),
        _ => None,
    }
}

pub(super) fn is_office(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "docx" => Some("Word Document"),
        "xlsx" => Some("Excel Spreadsheet"),
        "pptx" => Some("PowerPoint Presentation"),
        "odt" => Some("OpenDocument Text"),
        "ods" => Some("OpenDocument Spreadsheet"),
        "odp" => Some("OpenDocument Presentation"),
        _ => None,
    }
}

/// Extract a bounded readable text excerpt from OpenXML / ODF Office documents
/// (`.docx`, `.xlsx`, `.pptx`, `.odt`, etc.) which are ZIP containers of XML.
pub(super) fn extract_office_excerpt(path: &Path, max_chars: usize) -> io::Result<String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let candidate_entries: &[&str] = match ext.as_str() {
        "docx" => &["word/document.xml"],
        "xlsx" => &["xl/sharedStrings.xml", "xl/worksheets/sheet1.xml"],
        "pptx" => &["ppt/slides/slide1.xml", "ppt/slides/slide2.xml"],
        "odt" | "ods" | "odp" => &["content.xml"],
        _ => &[],
    };
    let mut combined = String::new();
    for entry in candidate_entries {
        if let Ok(bytes) = folio_core::archive::read_entry_preview(path, entry, None, 256 * 1024) {
            let xml = String::from_utf8_lossy(&bytes);
            let stripped = strip_xml_tags(&xml);
            if !stripped.is_empty() {
                if !combined.is_empty() {
                    combined.push_str("\n\n");
                }
                combined.push_str(&stripped);
            }
        }
    }
    if combined.is_empty() {
        return Ok("No readable text content found in this document.".into());
    }
    if combined.chars().count() > max_chars {
        let truncated: String = combined.chars().take(max_chars).collect();
        Ok(format!("{truncated}\n… Document preview truncated."))
    } else {
        Ok(combined)
    }
}

fn strip_xml_tags(xml: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    let mut last_was_space = true;
    for ch in xml.chars() {
        match ch {
            '<' => {
                in_tag = true;
                if !last_was_space {
                    out.push(' ');
                    last_was_space = true;
                }
            }
            '>' => in_tag = false,
            _ if !in_tag => {
                if ch.is_whitespace() {
                    if !last_was_space {
                        out.push(' ');
                        last_was_space = true;
                    }
                } else {
                    out.push(ch);
                    last_was_space = false;
                }
            }
            _ => {}
        }
    }
    out.trim().to_owned()
}

/// Inspect basic font header info without external font parser crates.
pub(super) fn inspect_font_summary(path: &Path) -> io::Result<String> {
    let mut header = [0u8; 12];
    let mut file = fs::File::open(path)?;
    let n = file.read(&mut header)?;
    let magic = if n >= 4 { &header[..4] } else { &[] };
    let sfnt = match magic {
        b"\x00\x01\x00\x00" | b"true" => "TrueType outlines (SFNT)",
        b"OTTO" => "CFF / OpenType outlines",
        b"wOFF" => "Web Open Font Format 1.0",
        b"wOF2" => "Web Open Font Format 2.0",
        _ => "Font container",
    };
    Ok(sfnt.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syntax_highlighter_classifies_keywords_strings_and_comments() {
        let lines = highlight_code("fn main() { let s = \"hi\"; // note\n}", 20);
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0]
                .tokens
                .iter()
                .any(|(k, t)| *k == TokenKind::Keyword && t == "fn")
        );
        assert!(
            lines[0]
                .tokens
                .iter()
                .any(|(k, t)| *k == TokenKind::StringLit && t == "\"hi\"")
        );
        assert!(
            lines[0]
                .tokens
                .iter()
                .any(|(k, _)| *k == TokenKind::Comment)
        );
    }
}
