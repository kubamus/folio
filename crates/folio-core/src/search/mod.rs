//! Search: a query language, a filename index for locations the operating
//! system's search does not cover, full-text search of file contents, and
//! saved searches.
//!
//! Search never reads online-only cloud files and never shows a name the
//! current user could not list. See each module for the details.

pub mod content;
pub mod engine;
pub mod index;
pub mod query;
pub mod saved;
#[cfg(test)]
mod test_support;

pub use engine::{
    Hit, HitSource, Outcome, Plan, SearchError, SearchLocation, SearchRequest, Update,
};
pub use index::{
    DEFAULT_EXCLUSIONS, Exclusions, INDEX_FILE_NAME, IndexStore, ScanOptions, ScanSummary,
};
pub use query::{MatchMode, ParsedQuery, QueryError};
pub use saved::{SavedSearch, SavedSearches, SearchSettings};
