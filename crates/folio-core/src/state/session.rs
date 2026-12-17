//! The windows, tabs and panes open when Folio last ran, saved as
//! `session.json`. Locations only: views come from the folder preferences,
//! and selections and scroll positions are not restored.

use std::{
    io,
    ops::Range,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::store::{self, Document};

pub const MAX_WINDOWS: usize = 20;
pub const MAX_TABS_PER_WINDOW: usize = 50;
pub const MAX_HISTORY_PER_PANE: usize = 50;

/// How much of a session is kept, from the normal limits down to the least
/// that still reopens the first window on its current location. Used only
/// when a session is too large to save: each step is tried until the file
/// fits. History goes first, down to the shown location of every pane, because
/// open tabs matter more than Back and Forward entries; then tabs farthest
/// from the active one, down to the active tab alone; and windows last,
/// because losing a whole window loses more than losing its other tabs.
#[derive(Clone, Copy, Debug)]
struct SessionLimits {
    windows: usize,
    tabs_per_window: usize,
    history_per_pane: usize,
}

const SHRINKING_LIMITS: [SessionLimits; 15] = [
    SessionLimits::new(MAX_WINDOWS, MAX_TABS_PER_WINDOW, MAX_HISTORY_PER_PANE),
    SessionLimits::new(MAX_WINDOWS, MAX_TABS_PER_WINDOW, 25),
    SessionLimits::new(MAX_WINDOWS, MAX_TABS_PER_WINDOW, 10),
    SessionLimits::new(MAX_WINDOWS, MAX_TABS_PER_WINDOW, 5),
    SessionLimits::new(MAX_WINDOWS, MAX_TABS_PER_WINDOW, 2),
    SessionLimits::new(MAX_WINDOWS, MAX_TABS_PER_WINDOW, 1),
    SessionLimits::new(MAX_WINDOWS, 25, 1),
    SessionLimits::new(MAX_WINDOWS, 10, 1),
    SessionLimits::new(MAX_WINDOWS, 5, 1),
    SessionLimits::new(MAX_WINDOWS, 2, 1),
    SessionLimits::new(MAX_WINDOWS, 1, 1),
    SessionLimits::new(10, 1, 1),
    SessionLimits::new(5, 1, 1),
    SessionLimits::new(2, 1, 1),
    SessionLimits::new(1, 1, 1),
];

impl SessionLimits {
    const fn new(windows: usize, tabs_per_window: usize, history_per_pane: usize) -> Self {
        Self {
            windows,
            tabs_per_window,
            history_per_pane,
        }
    }
}

/// The `cap` positions of a list of `length` items that surround `center`,
/// so the item at `center` is kept with entries on both sides when possible.
fn window_around(length: usize, center: usize, cap: usize) -> Range<usize> {
    if length <= cap {
        return 0..length;
    }
    let start = center.saturating_sub(cap / 2).min(length - cap);
    start..start + cap
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PaneSession {
    /// Visited locations, oldest first, including forward entries.
    pub history: Vec<PathBuf>,
    /// Position of the displayed location in `history`.
    pub current: usize,
}

impl PaneSession {
    pub fn single(path: PathBuf) -> Self {
        Self {
            history: vec![path],
            current: 0,
        }
    }

    /// Builds the saved form of a live history. At most
    /// `MAX_HISTORY_PER_PANE` entries around the displayed one are copied, so
    /// a very long history is not duplicated just to be cut down.
    pub fn capture(history: &[PathBuf], current: usize) -> Self {
        let kept = window_around(history.len(), current, MAX_HISTORY_PER_PANE);
        Self {
            current: current.saturating_sub(kept.start),
            history: history[kept].to_vec(),
        }
    }

    pub fn active_path(&self) -> Option<&Path> {
        self.history.get(self.current).map(PathBuf::as_path)
    }

    /// Drops entries that cannot be restored (empty, or not valid UTF-8 and so
    /// not writable as JSON), keeps the displayed entry displayed, clamps its
    /// position and applies the history limit. `None` when nothing is left.
    fn sanitized(mut self) -> Option<Self> {
        let usable = |path: &PathBuf| path.to_str().is_some_and(|text| !text.is_empty());
        // The displayed entry stays the same entry when unusable ones before
        // it are removed. If it is unusable itself, the next entry takes over.
        let current = self.current.min(self.history.len().saturating_sub(1));
        let removed_before_current = self.history[..current]
            .iter()
            .filter(|path| !usable(path))
            .count();
        self.history.retain(usable);
        if self.history.is_empty() {
            return None;
        }
        self.current = (current - removed_before_current).min(self.history.len() - 1);
        self.keep_history_around_current(MAX_HISTORY_PER_PANE);
        Some(self)
    }

    /// Keeps at most `cap` entries around the displayed one, so the visible
    /// location stays and some Back and Forward entries remain.
    fn keep_history_around_current(&mut self, cap: usize) {
        let kept = window_around(self.history.len(), self.current, cap);
        if kept.len() < self.history.len() {
            self.history.truncate(kept.end);
            self.history.drain(..kept.start);
            self.current -= kept.start;
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TabSession {
    pub primary: PaneSession,
    pub secondary: Option<PaneSession>,
    pub active_pane: usize,
}

impl TabSession {
    fn sanitized(self) -> Option<Self> {
        let primary = self.primary.sanitized()?;
        let secondary = self.secondary.and_then(PaneSession::sanitized);
        let active_pane = usize::from(secondary.is_some() && self.active_pane == 1);
        Some(Self {
            primary,
            secondary,
            active_pane,
        })
    }

    fn keep_history_around_current(&mut self, cap: usize) {
        self.primary.keep_history_around_current(cap);
        if let Some(secondary) = &mut self.secondary {
            secondary.keep_history_around_current(cap);
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WindowSession {
    pub tabs: Vec<TabSession>,
    pub active_tab: usize,
}

impl WindowSession {
    fn sanitized(self) -> Option<Self> {
        let mut active_tab = None;
        let mut tabs = Vec::new();
        for (position, tab) in self.tabs.into_iter().enumerate() {
            if let Some(tab) = tab.sanitized() {
                if position == self.active_tab {
                    active_tab = Some(tabs.len());
                }
                tabs.push(tab);
            }
        }
        let mut window = Self {
            tabs,
            active_tab: active_tab.unwrap_or(0),
        };
        window.keep_tabs_around_active(MAX_TABS_PER_WINDOW);
        (!window.tabs.is_empty()).then_some(window)
    }

    /// Keeps at most `cap` tabs, those nearest the active one, so the tab the
    /// user was looking at always survives.
    fn keep_tabs_around_active(&mut self, cap: usize) {
        let kept = window_around(self.tabs.len(), self.active_tab, cap);
        if kept.len() < self.tabs.len() {
            self.tabs.truncate(kept.end);
            self.tabs.drain(..kept.start);
            self.active_tab = self.active_tab.saturating_sub(kept.start);
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionState {
    /// `false` while Folio runs and `true` after an orderly exit, so a session
    /// that still says `false` at the next start was cut short.
    pub clean_shutdown: bool,
    pub windows: Vec<WindowSession>,
}

/// With no session file nothing was running, so there was no crash.
impl Default for SessionState {
    fn default() -> Self {
        Self {
            clean_shutdown: true,
            windows: Vec::new(),
        }
    }
}

impl Document for SessionState {
    const FILE_NAME: &'static str = "session.json";
    const DESCRIPTION: &'static str = "The previous session";
    const VERSION: u32 = 1;
    const MAX_BYTES: u64 = 1024 * 1024;
}

impl SessionState {
    pub fn load(config_dir: &Path) -> io::Result<Self> {
        store::read_document::<Self>(config_dir).map(Self::sanitized)
    }

    /// Writes the session within the size limits (see
    /// [`SessionState::encode_within_limit`]).
    pub fn save(&self, config_dir: &Path) -> io::Result<()> {
        let bytes = self.clone().encode_within_limit()?;
        store::write_atomic(config_dir, Self::FILE_NAME, &bytes)
    }

    /// Returns true if a previous session exited uncleanly (crash or kill).
    pub fn crashed_previously(&self) -> bool {
        !self.clean_shutdown && !self.windows.is_empty()
    }

    /// Applies the size limits and drops anything that cannot be restored.
    /// Saved files are not trusted: they may be hand-edited or damaged. Every
    /// position (`current`, `active_tab`, `active_pane`) is valid afterwards.
    pub fn sanitized(self) -> Self {
        Self {
            clean_shutdown: self.clean_shutdown,
            windows: self
                .windows
                .into_iter()
                .take(MAX_WINDOWS)
                .filter_map(WindowSession::sanitized)
                .collect(),
        }
    }

    /// The saved form of this session: within the usual limits, and small
    /// enough that [`SessionState::sanitized`] and the loader accept it again.
    /// A session that is still too large is trimmed further, always keeping
    /// the location each remaining pane shows and the active tab of each
    /// window.
    pub fn encode_within_limit(self) -> io::Result<Vec<u8>> {
        let mut session = self.sanitized();
        for limits in SHRINKING_LIMITS {
            session.shrink_to(limits);
            match store::encode_document(&session) {
                Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {}
                other => return other,
            }
        }
        Err(io::Error::other("The session is too large to save"))
    }

    fn shrink_to(&mut self, limits: SessionLimits) {
        self.windows.truncate(limits.windows);
        for window in &mut self.windows {
            window.keep_tabs_around_active(limits.tabs_per_window);
            for tab in &mut window.tabs {
                tab.keep_history_around_current(limits.history_per_pane);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pane(paths: &[&str], current: usize) -> PaneSession {
        PaneSession {
            history: paths.iter().map(PathBuf::from).collect(),
            current,
        }
    }

    fn tab(paths: &[&str], current: usize) -> TabSession {
        TabSession {
            primary: pane(paths, current),
            secondary: None,
            active_pane: 0,
        }
    }

    fn window(tabs: Vec<TabSession>, active_tab: usize) -> WindowSession {
        WindowSession { tabs, active_tab }
    }

    fn paths(count: usize) -> Vec<String> {
        (0..count).map(|index| format!("/folder-{index}")).collect()
    }

    fn pane_of(paths: &[String], current: usize) -> PaneSession {
        PaneSession {
            history: paths.iter().map(PathBuf::from).collect(),
            current,
        }
    }

    #[test]
    fn long_histories_keep_the_entries_around_the_current_one() {
        let history = paths(200);
        let trimmed = pane_of(&history, 100).sanitized().unwrap();
        assert_eq!(trimmed.history.len(), MAX_HISTORY_PER_PANE);
        assert_eq!(trimmed.active_path(), Some(Path::new("/folder-100")));
        assert!(trimmed.current > 0 && trimmed.current < MAX_HISTORY_PER_PANE - 1);
    }

    #[test]
    fn a_cursor_near_either_end_of_a_long_history_is_rebased() {
        let history = paths(200);
        let start = pane_of(&history, 2).sanitized().unwrap();
        assert_eq!(start.history[0], Path::new("/folder-0"));
        assert_eq!(start.active_path(), Some(Path::new("/folder-2")));

        let end = pane_of(&history, 199).sanitized().unwrap();
        assert_eq!(end.history.len(), MAX_HISTORY_PER_PANE);
        assert_eq!(end.active_path(), Some(Path::new("/folder-199")));
        assert_eq!(end.current, MAX_HISTORY_PER_PANE - 1);
    }

    #[test]
    fn capturing_a_live_history_trims_before_copying() {
        let history: Vec<PathBuf> = paths(5000).into_iter().map(PathBuf::from).collect();
        let captured = PaneSession::capture(&history, 2500);
        assert_eq!(captured.history.len(), MAX_HISTORY_PER_PANE);
        assert_eq!(captured.active_path(), Some(Path::new("/folder-2500")));

        let short = PaneSession::capture(&history[..3], 1);
        assert_eq!(short.history.len(), 3);
        assert_eq!(short.current, 1);
    }

    #[test]
    fn an_out_of_range_current_position_is_clamped_and_empty_panes_dropped() {
        let clamped = pane(&["/a", "/b"], 99).sanitized().unwrap();
        assert_eq!(clamped.current, 1);
        assert!(pane(&[], 0).sanitized().is_none());
        assert!(pane(&[""], 0).sanitized().is_none());
        let huge = pane(&["/a", "/b"], usize::MAX).sanitized().unwrap();
        assert_eq!(huge.current, 1);
    }

    #[test]
    fn removing_empty_entries_keeps_the_same_entry_displayed() {
        let restored = pane(&["", "A", "B"], 1).sanitized().unwrap();
        assert_eq!(restored.history.len(), 2);
        assert_eq!(restored.active_path(), Some(Path::new("A")));

        let later = pane(&["A", "", "B", ""], 2).sanitized().unwrap();
        assert_eq!(later.active_path(), Some(Path::new("B")));

        // An empty displayed entry is replaced by the entry after it.
        let blank = pane(&["A", "", "B"], 1).sanitized().unwrap();
        assert_eq!(blank.active_path(), Some(Path::new("B")));
    }

    #[test]
    fn a_pane_position_past_an_unusable_entry_still_points_at_the_same_entry() {
        // Position 2 is past the end once the empty entries are gone.
        let restored = pane(&["", "A", ""], 2).sanitized().unwrap();
        assert_eq!(restored.history, [PathBuf::from("A")]);
        assert_eq!(restored.current, 0);
    }

    #[test]
    fn a_secondary_pane_without_locations_is_dropped_and_the_active_pane_reset() {
        let broken = TabSession {
            primary: pane(&["/a"], 0),
            secondary: Some(pane(&[], 0)),
            active_pane: 1,
        };
        let restored = broken.sanitized().unwrap();
        assert!(restored.secondary.is_none());
        assert_eq!(restored.active_pane, 0);

        let invalid_pane = TabSession {
            primary: pane(&["/a"], 0),
            secondary: Some(pane(&["/b"], 0)),
            active_pane: 7,
        };
        assert_eq!(invalid_pane.sanitized().unwrap().active_pane, 0);
    }

    #[test]
    fn a_tab_without_a_primary_location_is_dropped() {
        assert!(tab(&[], 0).sanitized().is_none());
    }

    #[test]
    fn a_window_with_many_tabs_keeps_its_active_tab() {
        let tabs: Vec<_> = (0..MAX_TABS_PER_WINDOW + 30)
            .map(|index| tab(&[&format!("/tab-{index}")], 0))
            .collect();
        let last = tabs.len() - 1;
        let restored = window(tabs, last).sanitized().unwrap();
        assert_eq!(restored.tabs.len(), MAX_TABS_PER_WINDOW);
        assert_eq!(
            restored.tabs[restored.active_tab].primary.active_path(),
            Some(Path::new(&format!("/tab-{last}")))
        );
    }

    #[test]
    fn an_active_tab_past_the_end_falls_back_to_the_first() {
        let restored = window(vec![tab(&["/a"], 0), tab(&["/b"], 0)], 9)
            .sanitized()
            .unwrap();
        assert_eq!(restored.active_tab, 0);
    }

    #[test]
    fn removing_a_broken_tab_before_the_active_one_keeps_the_active_tab() {
        let restored = window(vec![tab(&[], 0), tab(&["/a"], 0), tab(&["/b"], 0)], 2)
            .sanitized()
            .unwrap();
        assert_eq!(restored.tabs.len(), 2);
        assert_eq!(
            restored.tabs[restored.active_tab].primary.active_path(),
            Some(Path::new("/b"))
        );
    }

    #[test]
    fn too_many_windows_are_cut_and_empty_windows_dropped() {
        let windows: Vec<_> = (0..MAX_WINDOWS + 5)
            .map(|index| window(vec![tab(&[&format!("/w{index}")], 0)], 0))
            .chain([window(vec![], 0)])
            .collect();
        let session = SessionState {
            clean_shutdown: false,
            windows,
        }
        .sanitized();
        assert_eq!(session.windows.len(), MAX_WINDOWS);
        assert!(!session.clean_shutdown);
    }

    #[cfg(windows)]
    #[test]
    fn locations_that_are_not_valid_unicode_are_dropped_instead_of_breaking_the_file() {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt};
        let unpaired_surrogate = PathBuf::from(OsString::from_wide(&[0x62, 0xD800, 0x63]));
        let restored = PaneSession {
            history: vec![PathBuf::from("/a"), unpaired_surrogate, PathBuf::from("/c")],
            current: 2,
        }
        .sanitized()
        .unwrap();
        assert_eq!(restored.history, [Path::new("/a"), Path::new("/c")]);
        assert_eq!(restored.active_path(), Some(Path::new("/c")));
    }

    #[cfg(unix)]
    #[test]
    fn locations_that_are_not_valid_unicode_are_dropped_instead_of_breaking_the_file() {
        use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
        let invalid = PathBuf::from(OsStr::from_bytes(b"bad-\xff-name"));
        let restored = PaneSession {
            history: vec![PathBuf::from("/a"), invalid, PathBuf::from("/c")],
            current: 2,
        }
        .sanitized()
        .unwrap();
        assert_eq!(restored.history, [Path::new("/a"), Path::new("/c")]);
        assert_eq!(restored.active_path(), Some(Path::new("/c")));
    }

    /// 20 windows of 50 tabs with 50 entries per pane: far more than fits in
    /// the file size limit when written out in full.
    fn largest_session() -> SessionState {
        let windows = (0..MAX_WINDOWS)
            .map(|window_index| {
                let tabs = (0..MAX_TABS_PER_WINDOW)
                    .map(|tab_index| {
                        let history: Vec<_> = (0..MAX_HISTORY_PER_PANE)
                            .map(|entry| {
                                PathBuf::from(format!(
                                    "/Users/someone/Documents/Projects/w{window_index}/t{tab_index}/e{entry}"
                                ))
                            })
                            .collect();
                        TabSession {
                            primary: PaneSession {
                                history: history.clone(),
                                current: 25,
                            },
                            secondary: Some(PaneSession {
                                history,
                                current: 10,
                            }),
                            active_pane: 1,
                        }
                    })
                    .collect();
                WindowSession {
                    tabs,
                    active_tab: 17,
                }
            })
            .collect();
        SessionState {
            clean_shutdown: false,
            windows,
        }
    }

    #[test]
    fn a_session_that_fits_is_saved_without_losing_anything() {
        let session = SessionState {
            clean_shutdown: true,
            windows: vec![
                window(
                    (0..MAX_TABS_PER_WINDOW)
                        .map(|index| tab(&[&format!("/t{index}"), "/x"], 1))
                        .collect(),
                    3,
                ),
                window(vec![tab(&["/other"], 0)], 0),
            ],
        };
        let bytes = session.clone().encode_within_limit().unwrap();
        let decoded: SessionState = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(decoded, session);
    }

    #[test]
    fn an_oversized_session_is_trimmed_to_a_file_the_loader_accepts() {
        let dir = tempfile::tempdir().unwrap();
        let session = largest_session();
        let full_size = store::encode_document(&session).map(|bytes| bytes.len());
        assert!(full_size.is_err(), "the fixture must exceed the limit");

        session.save(dir.path()).unwrap();
        let on_disk = std::fs::metadata(dir.path().join("session.json"))
            .unwrap()
            .len();
        assert!(on_disk <= SessionState::MAX_BYTES);

        let loaded = SessionState::load(dir.path()).unwrap();
        assert!(!loaded.windows.is_empty());
        let first = &loaded.windows[0];
        // History shrinks first: every tab of the first window survives.
        assert_eq!(first.tabs.len(), MAX_TABS_PER_WINDOW);
        let active = &first.tabs[first.active_tab];
        assert_eq!(
            active.primary.active_path(),
            Some(Path::new("/Users/someone/Documents/Projects/w0/t17/e25"))
        );
        assert_eq!(
            active.secondary.as_ref().and_then(PaneSession::active_path),
            Some(Path::new("/Users/someone/Documents/Projects/w0/t17/e10"))
        );
    }

    #[test]
    fn tabs_are_dropped_before_any_window_is() {
        // 20 windows of 10 tabs with very long paths: too large with 10 tabs
        // per window, and also with 5, but 20 windows of one tab fit.
        let long_path = |window: usize, tab: usize| format!("/{window}-{tab}/{}", "x".repeat(6000));
        let session = SessionState {
            clean_shutdown: false,
            windows: (0..MAX_WINDOWS)
                .map(|w| {
                    window(
                        (0..10)
                            .map(|t| tab(&[long_path(w, t).as_str()], 0))
                            .collect(),
                        w % 10,
                    )
                })
                .collect(),
        };
        assert!(
            store::encode_document(&session).is_err(),
            "the fixture must exceed the limit"
        );

        let saved = session.encode_within_limit().unwrap();
        let loaded: SessionState = serde_json::from_slice(&saved).unwrap();

        assert_eq!(loaded.windows.len(), MAX_WINDOWS);
        for (index, window) in loaded.windows.iter().enumerate() {
            let shown = window.tabs[window.active_tab]
                .primary
                .active_path()
                .unwrap();
            assert_eq!(
                shown,
                Path::new(&long_path(index, index % 10)),
                "window {index} keeps its active location"
            );
        }
    }

    #[test]
    fn crash_detection_needs_an_unclean_session_with_windows() {
        let mut session = SessionState::default();
        assert!(!session.crashed_previously());
        session.clean_shutdown = false;
        assert!(!session.crashed_previously(), "no windows to recover");
        session.windows.push(window(vec![tab(&["/a"], 0)], 0));
        assert!(session.crashed_previously());
    }
}
