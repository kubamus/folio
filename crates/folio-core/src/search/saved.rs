//! Saved searches ("smart folders") and the search settings.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{
    index::DEFAULT_EXCLUSIONS,
    query::{MAX_QUERY_LENGTH, MatchMode},
};
use crate::store::Document;

pub const MAX_SAVED_SEARCHES: usize = 200;
const MAX_NAME_CHARS: usize = 80;
const MAX_LOCATIONS: usize = 64;
const MAX_EXCLUSIONS: usize = 256;
const MAX_EXCLUSION_CHARS: usize = 512;

/// A search that can be run again from the sidebar. It stores the question,
/// not the answer: opening it searches again.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedSearch {
    pub name: String,
    pub text: String,
    pub mode: MatchMode,
    pub content: bool,
    /// Restrict the search to this folder. `None` searches every location.
    pub scope: Option<PathBuf>,
}

impl Default for SavedSearch {
    fn default() -> Self {
        Self {
            name: String::new(),
            text: String::new(),
            mode: MatchMode::Contains,
            content: false,
            scope: None,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedSearches {
    searches: Vec<SavedSearch>,
}

impl Document for SavedSearches {
    const FILE_NAME: &'static str = "saved-searches.json";
    const DESCRIPTION: &'static str = "Saved searches";
    const VERSION: u32 = 1;
    const MAX_BYTES: u64 = 1024 * 1024;
}

impl SavedSearches {
    pub fn searches(&self) -> &[SavedSearch] {
        &self.searches
    }

    pub fn get(&self, name: &str) -> Option<&SavedSearch> {
        self.searches
            .iter()
            .find(|search| search.name.eq_ignore_ascii_case(name))
    }

    /// Save `search`, replacing one with the same name. Returns `false` when
    /// the name or the text is empty, or the list is full.
    pub fn save(&mut self, mut search: SavedSearch) -> bool {
        search.name = search.name.trim().chars().take(MAX_NAME_CHARS).collect();
        search.text = search.text.chars().take(MAX_QUERY_LENGTH).collect();
        if search.name.is_empty() || search.text.trim().is_empty() {
            return false;
        }
        let existing = self
            .searches
            .iter()
            .position(|existing| existing.name.eq_ignore_ascii_case(&search.name));
        match existing {
            Some(index) => self.searches[index] = search,
            None if self.searches.len() < MAX_SAVED_SEARCHES => self.searches.push(search),
            None => return false,
        }
        true
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.searches.len();
        self.searches
            .retain(|search| !search.name.eq_ignore_ascii_case(name));
        self.searches.len() != before
    }

    /// Drop entries a hand-edited file left unusable.
    pub fn normalized(self) -> Self {
        let mut result = Self::default();
        for search in self.searches {
            result.save(search);
        }
        result
    }
}

/// What and where Folio indexes, and how searching behaves.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchSettings {
    /// Keep the index of filenames up to date in the background.
    pub indexing: bool,
    /// Locations to search. Until the user changes the list, the home folder
    /// is searched.
    pub locations: Vec<PathBuf>,
    pub locations_customized: bool,
    /// Names, `*`-patterns and folder paths that are never indexed.
    pub exclusions: Vec<String>,
    /// Ask Windows Search or Spotlight where they cover a location.
    pub use_system_search: bool,
    pub include_hidden: bool,
    /// Look inside files by default.
    pub search_contents: bool,
    pub default_mode: MatchMode,
}

impl Default for SearchSettings {
    fn default() -> Self {
        Self {
            indexing: true,
            locations: Vec::new(),
            locations_customized: false,
            exclusions: DEFAULT_EXCLUSIONS
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
            use_system_search: true,
            include_hidden: false,
            search_contents: false,
            default_mode: MatchMode::Contains,
        }
    }
}

impl SearchSettings {
    /// The folders to search: the configured ones, or the home folder.
    pub fn effective_locations(&self, home: Option<&Path>) -> Vec<PathBuf> {
        if self.locations_customized {
            self.locations.clone()
        } else {
            home.map(Path::to_path_buf).into_iter().collect()
        }
    }

    /// Replace the location list. The list stays customized even when empty,
    /// so removing every location really means "search nowhere".
    pub fn set_locations(&mut self, locations: Vec<PathBuf>) {
        self.locations = locations;
        self.locations_customized = true;
        self.clean_up();
    }

    pub fn add_location(&mut self, location: PathBuf, home: Option<&Path>) {
        if !self.locations_customized {
            self.locations = self.effective_locations(home);
        }
        self.locations.push(location);
        self.locations_customized = true;
        self.clean_up();
    }

    pub fn remove_location(&mut self, location: &Path, home: Option<&Path>) {
        if !self.locations_customized {
            self.locations = self.effective_locations(home);
        }
        self.locations.retain(|existing| existing != location);
        self.locations_customized = true;
    }

    pub fn add_exclusion(&mut self, entry: &str) {
        self.exclusions.push(entry.to_owned());
        self.clean_up();
    }

    pub fn remove_exclusion(&mut self, entry: &str) {
        self.exclusions.retain(|existing| existing != entry);
    }

    pub fn reset_exclusions(&mut self) {
        self.exclusions = Self::default().exclusions;
    }

    pub fn normalized(mut self) -> Self {
        self.clean_up();
        self
    }

    /// Keep lists tidy and bounded: no blanks, no duplicates, no nested
    /// locations (a folder inside another location is already covered).
    fn clean_up(&mut self) {
        let mut exclusions: Vec<String> = Vec::new();
        for entry in &self.exclusions {
            let entry = entry.trim();
            if entry.is_empty()
                || entry.chars().count() > MAX_EXCLUSION_CHARS
                || exclusions
                    .iter()
                    .any(|kept| kept.eq_ignore_ascii_case(entry))
            {
                continue;
            }
            exclusions.push(entry.to_owned());
        }
        exclusions.truncate(MAX_EXCLUSIONS);
        self.exclusions = exclusions;

        let mut locations: Vec<PathBuf> = Vec::new();
        for location in &self.locations {
            if location.as_os_str().is_empty() || !location.is_absolute() {
                continue;
            }
            if locations.iter().any(|kept| location.starts_with(kept)) {
                continue;
            }
            locations.retain(|kept| !kept.starts_with(location));
            locations.push(location.clone());
        }
        locations.truncate(MAX_LOCATIONS);
        self.locations = locations;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store;
    use tempfile::tempdir;

    fn search(name: &str, text: &str) -> SavedSearch {
        SavedSearch {
            name: name.to_owned(),
            text: text.to_owned(),
            ..SavedSearch::default()
        }
    }

    #[test]
    fn saving_replaces_by_name_and_refuses_empty_entries() {
        let mut saved = SavedSearches::default();
        assert!(saved.save(search("Big videos", "kind:video min:1gb")));
        assert!(saved.save(search("big VIDEOS", "kind:video min:2gb")));
        assert_eq!(saved.searches().len(), 1);
        assert_eq!(saved.searches()[0].text, "kind:video min:2gb");
        assert!(!saved.save(search("  ", "x")));
        assert!(!saved.save(search("Empty", "   ")));
        assert!(saved.remove("BIG videos"));
        assert!(saved.searches().is_empty());
    }

    #[test]
    fn the_list_is_bounded() {
        let mut saved = SavedSearches::default();
        for index in 0..MAX_SAVED_SEARCHES {
            assert!(saved.save(search(&format!("s{index}"), "x")));
        }
        assert!(!saved.save(search("one more", "x")));
    }

    #[test]
    fn saved_searches_round_trip_and_ignore_damaged_entries() {
        let folder = tempdir().unwrap();
        let mut saved = SavedSearches::default();
        let mut tagged = search("Red things", "tag:red");
        tagged.scope = Some(folder.path().to_owned());
        tagged.mode = MatchMode::Regex;
        saved.save(tagged.clone());
        store::save_document(folder.path(), &saved).unwrap();
        let loaded = store::read_document::<SavedSearches>(folder.path()).unwrap();
        assert_eq!(loaded.searches(), [tagged]);

        let damaged = SavedSearches {
            searches: vec![search("", "x"), search("ok", "y")],
        };
        assert_eq!(damaged.normalized().searches().len(), 1);
    }

    #[test]
    fn the_home_folder_is_searched_until_locations_are_customized() {
        let home = std::env::temp_dir();
        let mut settings = SearchSettings::default();
        assert_eq!(
            settings.effective_locations(Some(&home)),
            std::slice::from_ref(&home)
        );
        assert!(settings.effective_locations(None).is_empty());

        let extra = home.join("extra-location");
        settings.add_location(extra.clone(), Some(&home));
        // `extra` is inside the home folder, which is already searched.
        assert_eq!(
            settings.effective_locations(Some(&home)),
            std::slice::from_ref(&home)
        );

        settings.remove_location(&home, Some(&home));
        assert!(settings.effective_locations(Some(&home)).is_empty());
        settings.add_location(extra.clone(), Some(&home));
        assert_eq!(settings.effective_locations(Some(&home)), [extra]);
    }

    #[test]
    fn lists_are_cleaned_when_settings_load() {
        let mut settings = SearchSettings {
            exclusions: vec![" cache ".into(), "CACHE".into(), "".into(), "*.tmp".into()],
            locations: vec![PathBuf::from("relative"), std::env::temp_dir()],
            locations_customized: true,
            ..SearchSettings::default()
        };
        settings = settings.normalized();
        assert_eq!(settings.exclusions, ["cache", "*.tmp"]);
        assert_eq!(settings.locations, [std::env::temp_dir()]);
        settings.reset_exclusions();
        assert!(
            settings
                .exclusions
                .iter()
                .any(|name| name == "node_modules")
        );
    }
}
