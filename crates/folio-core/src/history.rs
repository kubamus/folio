use std::path::{Path, PathBuf};

/// Navigation state for a single window. Paths retain their original spelling.
pub struct History {
    paths: Vec<PathBuf>,
    current: usize,
}

impl History {
    pub fn new(path: PathBuf) -> Self {
        Self {
            paths: vec![path],
            current: 0,
        }
    }

    pub fn from_parts(paths: Vec<PathBuf>, current: usize) -> Option<Self> {
        if paths.is_empty() {
            return None;
        }
        let current = current.min(paths.len() - 1);
        Some(Self { paths, current })
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    pub fn current_index(&self) -> usize {
        self.current
    }

    pub fn path(&self) -> &Path {
        &self.paths[self.current]
    }

    pub fn visit(&mut self, path: PathBuf) {
        if self.path() != path {
            self.paths.truncate(self.current + 1);
            self.current += 1;
            self.paths.push(path);
        }
    }

    pub fn has_previous(&self) -> bool {
        self.current > 0
    }

    pub fn has_next(&self) -> bool {
        self.current + 1 < self.paths.len()
    }

    pub fn back(&mut self) -> bool {
        if !self.has_previous() {
            return false;
        }
        self.current -= 1;
        true
    }

    pub fn forward(&mut self) -> bool {
        if !self.has_next() {
            return false;
        }
        self.current += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revisiting_current_location_preserves_forward_history() {
        let mut history = History::new("first".into());
        assert!(!history.back());
        history.visit("second".into());
        assert!(history.back());
        history.visit("first".into());
        assert!(history.forward());
        assert_eq!(history.path(), Path::new("second"));
        assert!(!history.forward());
        history.back();
        history.visit("third".into());
        assert!(!history.forward());
        history.back();
        assert_eq!(history.path(), Path::new("first"));
    }
}
