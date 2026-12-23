//! Application bundles, document packages and hidden items.
//!
//! A bundle is a folder that Finder presents as one file. Double-clicking an
//! application launches it and double-clicking a document package opens it in
//! its application, so a file manager must not browse into either unless the
//! user asks for "Show Package Contents".
//!
//! The question is answered by Launch Services (through the URL resource keys
//! `NSURLIsPackageKey` and `NSURLIsApplicationKey`), because a package is
//! defined by its type, not only by an extension such as `.app`.

use std::{fs, io, os::macos::fs::MetadataExt, path::Path};

use objc2::runtime::AnyObject;
use objc2_foundation::{
    NSArray, NSDictionary, NSString, NSURLIsApplicationKey, NSURLIsPackageKey,
    NSURLLocalizedNameKey, NSURLLocalizedTypeDescriptionKey,
};

use super::{
    cloud::{file_url, flag},
    tool,
};

/// `UF_HIDDEN`, the flag that Finder sets on items it hides, such as `~/Library`.
pub(super) const UF_HIDDEN: u32 = 0x8000;

/// What kind of bundle a folder is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PackageKind {
    /// A program that can be launched, such as `Safari.app`.
    Application,
    /// A document or library that Finder shows as one file, such as
    /// `Report.pages` or `Photos Library.photoslibrary`.
    DocumentPackage,
}

/// A folder that Finder treats as a single item.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PackageInfo {
    pub kind: PackageKind,
    /// The name Finder shows. It is localized, and includes `.app` only when
    /// the user turned on "Show all filename extensions" in Finder.
    pub display_name: String,
    /// The system's description of the type, such as `Application`.
    pub type_description: Option<String>,
}

/// Describe `path` if it is an application bundle or a document package.
///
/// Returns `None` for ordinary folders, files and symbolic links. Follow a
/// link with `inspect_link` first to ask about its target. Launch Services does
/// the work, so call this on a worker thread and cache the answer instead of
/// asking for every row of a large folder.
pub fn package_info(path: &Path) -> Option<PackageInfo> {
    // `symlink_metadata` is a directory only for a real folder, never a link.
    if !fs::symlink_metadata(path).ok()?.is_dir() {
        return None;
    }
    let url = file_url(path).ok()?;
    // SAFETY: the keys are immutable statics that Foundation defines.
    let keys = unsafe {
        NSArray::from_slice(&[
            NSURLIsPackageKey,
            NSURLIsApplicationKey,
            NSURLLocalizedNameKey,
            NSURLLocalizedTypeDescriptionKey,
        ])
    };
    let values = url.resourceValuesForKeys_error(&keys).ok()?;
    // SAFETY: as above.
    let (is_package, is_application) = unsafe {
        (
            flag(&values, NSURLIsPackageKey),
            flag(&values, NSURLIsApplicationKey),
        )
    };
    if !is_package {
        return None;
    }
    // SAFETY: as above.
    let (name, description) = unsafe {
        (
            text(&values, NSURLLocalizedNameKey),
            text(&values, NSURLLocalizedTypeDescriptionKey),
        )
    };
    Some(PackageInfo {
        kind: if is_application {
            PackageKind::Application
        } else {
            PackageKind::DocumentPackage
        },
        display_name: name.unwrap_or_else(|| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default()
        }),
        type_description: description,
    })
}

fn text(values: &NSDictionary<NSString, AnyObject>, key: &NSString) -> Option<String> {
    values
        .objectForKey(key)
        .and_then(|value| value.downcast_ref::<NSString>().map(ToString::to_string))
        .filter(|text| !text.is_empty())
}

/// Launch the application bundle at `path`, as a double-click in Finder does.
/// Launch Services asks the user first for an application that was downloaded
/// and has not been opened before. Call on a worker thread.
pub fn launch_application(path: &Path) -> io::Result<()> {
    match package_info(path) {
        Some(PackageInfo {
            kind: PackageKind::Application,
            ..
        }) => tool::run_open(
            &[tool::operand(path).as_os_str()],
            "Could not launch the application",
        ),
        _ => {
            fs::symlink_metadata(path)?;
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "This item is not an application",
            ))
        }
    }
}

/// Whether Finder hides the item by default: its name starts with a dot or it
/// carries the hidden flag. The system hides `/usr`, `/bin`, `/private` and
/// `~/Library` with that flag, not with a dot, so the file name alone is not
/// enough. Takes metadata that the caller already has, so it costs nothing.
pub fn is_hidden_item(path: &Path, metadata: &fs::Metadata) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"."))
        || metadata.st_flags() & UF_HIDDEN != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::fs::symlink, process::Command};
    use tempfile::tempdir;

    #[test]
    fn plain_folders_files_and_links_are_not_packages() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("note.txt");
        fs::write(&file, b"text").unwrap();
        let folder = dir.path().join("Plain folder");
        fs::create_dir(&folder).unwrap();
        let link = dir.path().join("link to folder");
        symlink(&folder, &link).unwrap();
        for path in [
            dir.path(),
            &file,
            &folder,
            &link,
            &dir.path().join("missing"),
        ] {
            assert_eq!(package_info(path), None, "{path:?}");
        }
    }

    #[test]
    fn the_system_calculator_is_an_application() {
        let info = package_info(Path::new("/System/Applications/Calculator.app")).unwrap();
        assert_eq!(info.kind, PackageKind::Application);
        // Finder's "Show all filename extensions" setting decides about `.app`.
        assert!(
            ["Calculator", "Calculator.app"].contains(&info.display_name.as_str()),
            "{}",
            info.display_name
        );
        assert!(info.type_description.is_some());
    }

    #[test]
    fn a_folder_with_a_package_extension_is_a_document_package() {
        let dir = tempdir().unwrap();
        // `.rtfd` is the package type that TextEdit saves rich text with.
        let package = dir.path().join("Letter.rtfd");
        fs::create_dir(&package).unwrap();
        fs::write(package.join("TXT.rtf"), b"{\\rtf1 hello}").unwrap();
        let info = package_info(&package).unwrap();
        assert_eq!(info.kind, PackageKind::DocumentPackage);
        // Only applications can be launched.
        assert_eq!(
            launch_application(&package).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn launching_something_missing_fails_cleanly() {
        let dir = tempdir().unwrap();
        assert_eq!(
            launch_application(&dir.path().join("Nothing.app"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn hidden_means_a_dot_or_the_hidden_flag() {
        let dir = tempdir().unwrap();
        let dotted = dir.path().join(".config");
        let flagged = dir.path().join("Library");
        let shown = dir.path().join("Documents");
        for path in [&dotted, &flagged, &shown] {
            fs::create_dir(path).unwrap();
        }
        let status = Command::new("/usr/bin/chflags")
            .arg("hidden")
            .arg(&flagged)
            .status()
            .unwrap();
        assert!(status.success());
        let hidden = |path: &Path| is_hidden_item(path, &fs::symlink_metadata(path).unwrap());
        assert!(hidden(&dotted));
        assert!(hidden(&flagged));
        assert!(!hidden(&shown));
    }

    #[test]
    fn the_system_hides_its_own_folders_with_the_flag() {
        for path in ["/usr", "/private"] {
            let path = Path::new(path);
            assert!(is_hidden_item(path, &fs::symlink_metadata(path).unwrap()));
        }
    }
}
