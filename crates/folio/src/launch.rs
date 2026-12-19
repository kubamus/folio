//! What Folio is asked to show when it starts or is handed a path: the
//! `--open` and `--reveal` command line options, plain paths, and `file://`
//! URLs from the operating system.
//!
//! Usage:
//!
//! ```text
//! folio [PATH...]
//! folio --open PATH       show the folder; for a file, its folder with the file selected
//! folio --reveal PATH     show the folder that holds PATH with PATH selected
//! folio -- PATH           everything after `--` is a path, even if it starts with `-`
//! ```
//!
//! A path that does not exist is shown as an error in a window (`--open`) or
//! replaced by the closest existing folder with a notice (`--reveal`).

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
};

/// One window Folio was asked to open.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum LaunchRequest {
    Open(PathBuf),
    Reveal(PathBuf),
}

/// The requests found on a command line, and what could not be understood.
/// Problems are shown in the window rather than printed, because a Windows
/// release build has no console.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct LaunchArguments {
    pub requests: Vec<LaunchRequest>,
    pub problems: Vec<String>,
}

/// Reads command line arguments, without the program name. Never fails: an
/// option that cannot be used is reported in [`LaunchArguments::problems`] and
/// the remaining arguments still open.
pub(crate) fn parse_launch_arguments(
    arguments: impl IntoIterator<Item = OsString>,
) -> LaunchArguments {
    let mut parsed = LaunchArguments::default();
    let mut arguments = arguments.into_iter();
    let mut only_paths = false;
    while let Some(argument) = arguments.next() {
        if only_paths {
            parsed.requests.push(LaunchRequest::Open(argument.into()));
            continue;
        }
        let (option, inline_value) = split_option(&argument);
        let request: fn(PathBuf) -> LaunchRequest = match option.as_deref() {
            Some("--open") => LaunchRequest::Open,
            Some("--reveal") => LaunchRequest::Reveal,
            Some("--") => {
                only_paths = true;
                continue;
            }
            Some(other) => {
                parsed
                    .problems
                    .push(format!("Folio doesn’t know the option {other}."));
                continue;
            }
            None => {
                parsed.requests.push(LaunchRequest::Open(argument.into()));
                continue;
            }
        };
        let option_name = option.unwrap_or_default();
        match inline_value.or_else(|| arguments.next()) {
            Some(value) if !value.is_empty() => parsed.requests.push(request(value.into())),
            _ => parsed
                .problems
                .push(format!("{option_name} needs a folder or file path.")),
        }
    }
    parsed
}

/// Splits `--option=value`. Returns `None` for an argument that is not an
/// option (including one that is not valid Unicode, which cannot be one).
fn split_option(argument: &OsStr) -> (Option<String>, Option<OsString>) {
    let Some(text) = argument.to_str() else {
        return (None, None);
    };
    if !text.starts_with("--") {
        return (None, None);
    }
    match text.split_once('=') {
        Some((option, value)) => (Some(option.to_owned()), Some(OsString::from(value))),
        None => (Some(text.to_owned()), None),
    }
}

/// The folder to show for a request, what to select in it, and a notice when
/// the request could not be followed exactly.
#[derive(Debug, Eq, PartialEq)]
pub(crate) struct LaunchTarget {
    pub folder: PathBuf,
    pub select: Option<OsString>,
    pub notice: Option<String>,
}

/// Works out what to show. Reads the file system, so call it on a background
/// thread. `home` is used when nothing about `request` can be shown.
pub(crate) fn resolve_launch_request(request: LaunchRequest, home: &Path) -> LaunchTarget {
    match request {
        LaunchRequest::Open(path) => resolve_open(path, home),
        LaunchRequest::Reveal(path) => resolve_reveal(path, home),
    }
}

fn resolve_open(path: PathBuf, home: &Path) -> LaunchTarget {
    // A file is shown inside its folder. A path that does not exist is passed
    // on as it is, so that the window shows why it cannot be listed.
    if std::fs::symlink_metadata(&path).is_ok_and(|info| !info.is_dir()) {
        return select_in_parent(path, home);
    }
    LaunchTarget {
        folder: path,
        select: None,
        notice: None,
    }
}

fn resolve_reveal(path: PathBuf, home: &Path) -> LaunchTarget {
    if std::fs::symlink_metadata(&path).is_ok() {
        return select_in_parent(path, home);
    }
    // The item is gone: show where it was, as far as that still exists.
    let folder = path
        .ancestors()
        .skip(1)
        .find(|ancestor| ancestor.is_dir())
        .map_or_else(|| home.to_owned(), Path::to_owned);
    LaunchTarget {
        notice: Some(format!("{} no longer exists.", path.display())),
        folder,
        select: None,
    }
}

/// `path` selected in its parent folder. A path without a name, such as a
/// drive root, has no parent to select it in and is shown itself.
fn select_in_parent(path: PathBuf, home: &Path) -> LaunchTarget {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => LaunchTarget {
            folder: if parent.as_os_str().is_empty() {
                home.to_owned()
            } else {
                parent.to_owned()
            },
            select: Some(name.to_owned()),
            notice: None,
        },
        _ => LaunchTarget {
            folder: path,
            select: None,
            notice: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn parse(arguments: &[&str]) -> LaunchArguments {
        parse_launch_arguments(arguments.iter().map(OsString::from))
    }

    #[test]
    fn plain_paths_open_as_before() {
        let parsed = parse(&["one", "two"]);
        assert_eq!(
            parsed.requests,
            [
                LaunchRequest::Open("one".into()),
                LaunchRequest::Open("two".into())
            ]
        );
        assert!(parsed.problems.is_empty());
    }

    #[test]
    fn open_and_reveal_take_a_path_in_either_form() {
        let parsed = parse(&["--open", "a", "--reveal=b", "--reveal", "c"]);
        assert_eq!(
            parsed.requests,
            [
                LaunchRequest::Open("a".into()),
                LaunchRequest::Reveal("b".into()),
                LaunchRequest::Reveal("c".into()),
            ]
        );
        assert!(parsed.problems.is_empty());
    }

    #[test]
    fn a_path_may_contain_spaces_and_equals_signs() {
        let parsed = parse(&["--reveal=C:\\My Files\\a=b.txt"]);
        assert_eq!(
            parsed.requests,
            [LaunchRequest::Reveal("C:\\My Files\\a=b.txt".into())]
        );
    }

    #[test]
    fn a_missing_or_empty_path_is_a_problem_and_later_arguments_still_open() {
        let parsed = parse(&["--open=", "--reveal", "", "--reveal"]);
        assert!(parsed.requests.is_empty());
        assert_eq!(parsed.problems.len(), 3, "{:?}", parsed.problems);
        assert!(parsed.problems[0].starts_with("--open"));
        assert!(parsed.problems[1].starts_with("--reveal"));
        assert!(parsed.problems[2].starts_with("--reveal"));

        let parsed = parse(&["--open=", "kept"]);
        assert_eq!(parsed.requests, [LaunchRequest::Open("kept".into())]);
        assert_eq!(parsed.problems.len(), 1);

        let parsed = parse(&["--open"]);
        assert!(parsed.requests.is_empty());
        assert_eq!(parsed.problems.len(), 1);
    }

    #[test]
    fn an_option_value_is_never_mistaken_for_another_option() {
        // `--reveal --open` takes "--open" as the path, like most tools do.
        let parsed = parse(&["--reveal", "--open"]);
        assert_eq!(parsed.requests, [LaunchRequest::Reveal("--open".into())]);
    }

    #[test]
    fn unknown_options_are_reported_and_double_dash_ends_options() {
        let parsed = parse(&["--bogus", "--", "--open", "x"]);
        assert_eq!(
            parsed.requests,
            [
                LaunchRequest::Open("--open".into()),
                LaunchRequest::Open("x".into())
            ]
        );
        assert_eq!(parsed.problems.len(), 1);
        assert!(parsed.problems[0].contains("--bogus"));
    }

    #[test]
    fn a_single_dash_argument_is_a_path() {
        let parsed = parse(&["-weird"]);
        assert_eq!(parsed.requests, [LaunchRequest::Open("-weird".into())]);
    }

    #[test]
    fn open_shows_folders_and_selects_files_in_their_folder() {
        let root = tempdir().unwrap();
        let file = root.path().join("report.txt");
        std::fs::write(&file, b"ok").unwrap();
        let home = root.path();

        let folder = resolve_launch_request(LaunchRequest::Open(root.path().to_owned()), home);
        assert_eq!(folder.folder, root.path());
        assert!(folder.select.is_none() && folder.notice.is_none());

        let target = resolve_launch_request(LaunchRequest::Open(file), home);
        assert_eq!(target.folder, root.path());
        assert_eq!(target.select.as_deref(), Some(OsStr::new("report.txt")));
    }

    #[test]
    fn open_passes_a_missing_path_on_so_the_window_can_explain() {
        let root = tempdir().unwrap();
        let missing = root.path().join("missing");
        let target = resolve_launch_request(LaunchRequest::Open(missing.clone()), root.path());
        assert_eq!(target.folder, missing);
        assert!(target.select.is_none() && target.notice.is_none());
    }

    #[test]
    fn reveal_selects_a_file_or_a_folder_in_its_parent() {
        let root = tempdir().unwrap();
        let folder = root.path().join("Pictures");
        std::fs::create_dir(&folder).unwrap();
        let file = folder.join("cat.png");
        std::fs::write(&file, b"x").unwrap();

        let target = resolve_launch_request(LaunchRequest::Reveal(file), root.path());
        assert_eq!(target.folder, folder);
        assert_eq!(target.select.as_deref(), Some(OsStr::new("cat.png")));
        assert!(target.notice.is_none());

        let target = resolve_launch_request(LaunchRequest::Reveal(folder), root.path());
        assert_eq!(target.folder, root.path());
        assert_eq!(target.select.as_deref(), Some(OsStr::new("Pictures")));
    }

    #[test]
    fn reveal_of_a_missing_item_shows_the_closest_existing_folder_with_a_notice() {
        let root = tempdir().unwrap();
        let missing = root.path().join("gone").join("deeper").join("file.txt");
        let target = resolve_launch_request(LaunchRequest::Reveal(missing.clone()), root.path());
        assert_eq!(target.folder, root.path());
        assert!(target.select.is_none());
        assert!(
            target.notice.unwrap().contains("no longer exists"),
            "the notice names the missing path"
        );
    }

    #[test]
    fn reveal_of_a_root_shows_the_root_itself() {
        let root = tempdir().unwrap();
        let top = root.path().ancestors().last().unwrap().to_owned();
        let target = resolve_launch_request(LaunchRequest::Reveal(top.clone()), root.path());
        assert_eq!(target.folder, top);
        assert!(target.select.is_none());
    }

    #[test]
    fn a_relative_file_name_is_revealed_next_to_home_when_it_has_no_folder() {
        // `path::absolute` makes paths absolute before they get here, but a
        // bare name must not produce an empty folder if one slips through.
        let root = tempdir().unwrap();
        let target = select_in_parent(PathBuf::from("note.txt"), root.path());
        assert_eq!(target.folder, root.path());
        assert_eq!(target.select.as_deref(), Some(OsStr::new("note.txt")));
    }
}
