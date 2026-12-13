use folio_core::{
    Directory, Entry, EntryKind,
    state::{FolderPreferences, LayoutMode, SortField},
};
use std::{
    fs, io,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use time::{Date, Month, OffsetDateTime};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Layout {
    #[default]
    List,
    Details,
    Grid,
    Columns,
    Gallery,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Sort {
    #[default]
    Name,
    Type,
    Size,
    Modified,
}

#[derive(Clone, Copy)]
pub(super) struct ViewOptions {
    pub layout: Layout,
    pub sort: Sort,
    pub descending: bool,
    pub grouped: bool,
    pub extensions: bool,
    pub size_column: bool,
    pub date_column: bool,
    pub large_icons: bool,
}

impl From<FolderPreferences> for ViewOptions {
    fn from(prefs: FolderPreferences) -> Self {
        Self {
            layout: match prefs.layout {
                LayoutMode::List => Layout::List,
                LayoutMode::Details => Layout::Details,
                LayoutMode::Grid => Layout::Grid,
                LayoutMode::Columns => Layout::Columns,
                LayoutMode::Gallery => Layout::Gallery,
            },
            sort: match prefs.sort {
                SortField::Name => Sort::Name,
                SortField::Type => Sort::Type,
                SortField::Size => Sort::Size,
                SortField::Modified => Sort::Modified,
            },
            descending: prefs.descending,
            grouped: prefs.grouped,
            extensions: prefs.extensions,
            size_column: prefs.size_column,
            date_column: prefs.date_column,
            large_icons: prefs.large_icons,
        }
    }
}

impl From<ViewOptions> for FolderPreferences {
    fn from(opts: ViewOptions) -> Self {
        Self {
            layout: match opts.layout {
                Layout::List => LayoutMode::List,
                Layout::Details => LayoutMode::Details,
                Layout::Grid => LayoutMode::Grid,
                Layout::Columns => LayoutMode::Columns,
                Layout::Gallery => LayoutMode::Gallery,
            },
            sort: match opts.sort {
                Sort::Name => SortField::Name,
                Sort::Type => SortField::Type,
                Sort::Size => SortField::Size,
                Sort::Modified => SortField::Modified,
            },
            descending: opts.descending,
            grouped: opts.grouped,
            extensions: opts.extensions,
            size_column: opts.size_column,
            date_column: opts.date_column,
            large_icons: opts.large_icons,
        }
    }
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            layout: Layout::List,
            sort: Sort::Name,
            descending: false,
            grouped: false,
            extensions: true,
            size_column: true,
            date_column: true,
            large_icons: false,
        }
    }
}

pub(super) fn type_name(entry: &Entry) -> String {
    match entry.kind() {
        EntryKind::File if !entry.extension().is_empty() => {
            entry.extension().to_string_lossy().to_uppercase()
        }
        EntryKind::File => "File".into(),
        EntryKind::Link => "Link".into(),
        EntryKind::Folder => "Folder".into(),
        EntryKind::Other => "Other".into(),
    }
}

pub(super) fn bytes(size: u64) -> String {
    let mut value = size as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB"] {
        if value < 1024. || unit == "TiB" {
            return if unit == "B" {
                format!("{size} B")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.;
    }
    unreachable!()
}

pub(super) fn timestamp(value: SystemTime) -> String {
    let date = OffsetDateTime::from(value);
    format!(
        "{} {:02}:{:02} UTC",
        date.date(),
        date.hour(),
        date.minute()
    )
}

#[derive(Default)]
struct Query {
    name: String,
    extension: Option<String>,
    kind: Option<String>,
    min: Option<u64>,
    max: Option<u64>,
    after: Option<SystemTime>,
    before: Option<SystemTime>,
}

fn date(text: &str) -> Option<SystemTime> {
    let mut parts = text.split('-');
    let year = parts.next()?.parse().ok()?;
    let month = Month::try_from(parts.next()?.parse::<u8>().ok()?).ok()?;
    let day = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(
        Date::from_calendar_date(year, month, day)
            .ok()?
            .midnight()
            .assume_utc()
            .into(),
    )
}

impl Query {
    fn parse(value: &str) -> io::Result<Self> {
        if !value.contains(':') {
            return Ok(Self {
                name: value.to_owned(),
                ..Default::default()
            });
        }
        let mut query = Self::default();
        let mut words = vec![];
        for word in value.split_whitespace() {
            let Some((key, value)) = word.split_once(':') else {
                words.push(word);
                continue;
            };
            let invalid = || io::Error::other(format!("Check the filter “{word}”"));
            match key {
                "ext" => query.extension = Some(value.trim_start_matches('.').to_lowercase()),
                "type" => query.kind = Some(value.to_lowercase()),
                "min" => query.min = Some(value.parse().map_err(|_| invalid())?),
                "max" => query.max = Some(value.parse().map_err(|_| invalid())?),
                "after" => query.after = Some(date(value).ok_or_else(invalid)?),
                "before" => query.before = Some(date(value).ok_or_else(invalid)?),
                _ => words.push(word),
            }
        }
        query.name = words.join(" ");
        Ok(query)
    }
}

/// Keep disk metadata off the ordinary name filter. A size/date sort needs one
/// lookup per candidate, never one per comparison.
pub(super) fn project(
    directory: &Directory,
    root: &Path,
    input: &str,
    hidden: bool,
    options: ViewOptions,
    cancelled: impl Fn() -> bool,
) -> io::Result<Vec<usize>> {
    let query = Query::parse(input)?;
    let mut rows = directory.rows(&query.name, hidden, &cancelled)?;
    if query.kind.is_some() || query.extension.is_some() {
        rows.retain(|&id| {
            let entry = directory.entry(id);
            query.kind.as_ref().is_none_or(|kind| {
                type_name(entry).to_lowercase() == *kind
                    || (kind == "file" && entry.kind() == EntryKind::File)
            }) && query.extension.as_ref().is_none_or(|extension| {
                entry.kind() == EntryKind::File
                    && entry.extension().to_string_lossy().to_lowercase() == *extension
            })
        });
    }
    let metadata_filter = query.min.is_some()
        || query.max.is_some()
        || query.after.is_some()
        || query.before.is_some();
    if metadata_filter || matches!(options.sort, Sort::Size | Sort::Modified) {
        let mut keys = Vec::with_capacity(rows.len());
        for id in rows {
            if cancelled() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let entry = directory.entry(id);
            let metadata = match fs::symlink_metadata(root.join(entry.name())) {
                Ok(metadata) => Some(metadata),
                Err(_) if metadata_filter => continue,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(_) => None,
            };
            let size = metadata.as_ref().map_or(0, fs::Metadata::len);
            let modified = metadata
                .as_ref()
                .and_then(|meta| meta.modified().ok())
                .unwrap_or(UNIX_EPOCH);
            if query.min.is_some_and(|min| size < min)
                || query.max.is_some_and(|max| size > max)
                || query.after.is_some_and(|after| modified < after)
                || query.before.is_some_and(|before| modified >= before)
            {
                continue;
            }
            keys.push((id, size, modified));
        }
        match options.sort {
            Sort::Size => keys.sort_by_key(|key| key.1),
            Sort::Modified => keys.sort_by_key(|key| key.2),
            _ => {}
        }
        rows = keys.into_iter().map(|key| key.0).collect();
    }
    if options.descending && options.sort != Sort::Type {
        rows.reverse();
    }
    if options.sort == Sort::Type || options.grouped {
        rows.sort_by_cached_key(|&id| type_name(directory.entry(id)));
        if options.sort == Sort::Type && options.descending {
            rows.reverse();
        }
    }
    Ok(rows)
}
