use super::Browser;
use folio_core::{Directory, EntryKind};
use gpui_kit::*;
use std::{
    collections::{BTreeSet, HashSet},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Selection {
    // A range and select-all take constant space even for a million entries.
    anchor: Option<usize>,
    range: Option<(usize, usize)>,
    toggled: Arc<BTreeSet<usize>>,
    prefix: String,
    last_key: Option<Instant>,
    type_job: Option<Task<()>>,
}

impl Selection {
    pub(super) fn contains(&self, position: usize) -> bool {
        self.range
            .is_some_and(|(start, end)| (start..=end).contains(&position))
            ^ self.toggled.contains(&position)
    }

    pub(super) fn count(&self) -> usize {
        if self.range.is_none() {
            return self.toggled.len();
        }
        let count = self.range.map_or(0, |(start, end)| end - start + 1);
        let removed = self
            .toggled
            .iter()
            .filter(|&&row| {
                self.range
                    .is_some_and(|(start, end)| (start..=end).contains(&row))
            })
            .count();
        count + self.toggled.len() - 2 * removed
    }

    pub(super) fn reconcile(&mut self, cursor: Option<usize>) {
        self.anchor = cursor;
        self.range = cursor.map(|id| (id, id));
        self.toggled = Arc::default();
    }

    pub(super) fn restore(&mut self, positions: BTreeSet<usize>, cursor: Option<usize>) {
        if let (Some(&first), Some(&last)) = (positions.first(), positions.last())
            && last - first + 1 == positions.len()
        {
            self.range = Some((first, last));
            self.toggled = Arc::default();
        } else {
            self.range = None;
            self.toggled = Arc::new(positions);
        }
        self.anchor = cursor;
    }
}

#[derive(Clone)]
pub(super) struct SelectedFiles {
    pub root: PathBuf,
    directory: Arc<Directory>,
    rows: Arc<Vec<usize>>,
    range: Option<(usize, usize)>,
    toggled: Arc<BTreeSet<usize>>,
}

impl SelectedFiles {
    /// Rebuild sparse selection on the worker when a filter or sort changes
    /// positions. A raw entry ID only lives for the duration of one scan.
    pub fn positions_in(&self, rows: &[usize]) -> BTreeSet<usize> {
        let selected: HashSet<_> = self.indices().map(|position| self.rows[position]).collect();
        rows.iter()
            .enumerate()
            .filter_map(|(position, id)| selected.contains(id).then_some(position))
            .collect()
    }

    fn indices(&self) -> impl Iterator<Item = usize> + '_ {
        let range = self.range.map_or(0..0, |(start, end)| start..end + 1);
        range
            .clone()
            .filter(|index| !self.toggled.contains(index))
            .chain(
                self.toggled
                    .iter()
                    .copied()
                    .filter(move |index| !range.contains(index)),
            )
    }

    pub fn items(&self) -> impl Iterator<Item = (PathBuf, bool)> + '_ {
        self.indices()
            .filter_map(|index| self.rows.get(index))
            .map(|&id| {
                let entry = self.directory.entry(id);
                (
                    self.root.join(entry.name()),
                    entry.kind() == EntryKind::Folder,
                )
            })
    }
}

impl Browser {
    pub(super) fn selected_files(&self) -> SelectedFiles {
        SelectedFiles {
            root: self.path().to_owned(),
            directory: self.directory.clone(),
            rows: self.rows.clone(),
            range: self.selection.range,
            toggled: self.selection.toggled.clone(),
        }
    }

    pub(super) fn select_with(
        &mut self,
        row: usize,
        shift: bool,
        toggle: bool,
        cx: &mut Context<Self>,
    ) {
        if row >= self.rows.len() {
            return;
        }
        self.reselect = None;
        let selection = &mut self.selection;
        if shift {
            let anchor = selection.anchor.unwrap_or(0);
            selection.range = Some((anchor.min(row), anchor.max(row)));
            selection.toggled = Arc::default();
        } else if toggle {
            let toggled = Arc::make_mut(&mut selection.toggled);
            if !toggled.remove(&row) {
                toggled.insert(row);
            }
            selection.anchor = Some(row);
        } else {
            selection.reconcile(Some(row));
        }
        self.cursor = if selection.contains(row) {
            Some(row)
        } else {
            self.selected_files().indices().next()
        };
        self.scroll
            .scroll_to_item(row / self.columns, ScrollStrategy::Nearest);
        self.update_preview(cx);
        if self.options.layout == super::projection::Layout::Columns {
            self.refresh_column_view(cx);
        }
        cx.notify();
    }

    pub(super) fn select_all(&mut self, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        self.selection.range = Some((0, self.rows.len() - 1));
        self.selection.toggled = Arc::default();
        self.cursor = Some(self.cursor.unwrap_or(0));
        cx.notify();
    }

    pub(super) fn step(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        if !self.rows.is_empty() {
            let row = self
                .cursor
                .map_or(0, |row| row.saturating_add_signed(delta))
                .min(self.rows.len() - 1);
            self.select_with(row, extend, false, cx);
        }
    }

    pub(super) fn type_to_select(&mut self, key: &KeyDownEvent, cx: &mut Context<Self>) {
        let modifiers = key.keystroke.modifiers;
        if modifiers.control
            || modifiers.platform
            || modifiers.alt
            || self.commands.editing.is_some()
        {
            return;
        }
        let text = key
            .keystroke
            .key_char
            .as_deref()
            .unwrap_or(&key.keystroke.key);
        if text.chars().count() != 1 || text.chars().any(char::is_control) {
            return;
        }
        let selection = &mut self.selection;
        if selection
            .last_key
            .is_none_or(|last| last.elapsed() > Duration::from_millis(800))
        {
            selection.prefix.clear();
        }
        selection.prefix.push_str(&text.to_lowercase());
        selection.last_key = Some(Instant::now());
        let prefix = selection.prefix.clone();
        let directory = self.directory.clone();
        let rows = self.rows.clone();
        let start = self.cursor.unwrap_or(0);
        let work = cx.background_spawn(async move {
            (start..rows.len()).chain(0..start).find_map(|index| {
                let id = rows[index];
                directory
                    .entry(id)
                    .file_name()
                    .to_string_lossy()
                    .to_lowercase()
                    .starts_with(&prefix)
                    .then_some((index, id))
            })
        });
        selection.type_job = Some(cx.spawn(async move |this, cx| {
            if let Some((index, id)) = work.await {
                let _ = this.update(cx, |this, cx| {
                    if this.rows.get(index) == Some(&id) {
                        this.select(index, cx);
                    }
                });
            }
        }));
    }
}
