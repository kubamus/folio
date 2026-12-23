//! Permissions, access control lists and extended attributes.
//!
//! macOS items carry three layers of access information: the POSIX owner, group
//! and mode bits, an optional access control list (ACL) and BSD flags such as
//! "locked". Extended attributes hold the rest: tags, quarantine marks,
//! comments and similar. All of it is read through system calls that never open
//! the file, never follow a link and so never download an online-only item.
//!
//! Folio shows these and edits the mode bits (`set_unix_mode`) and Finder tags.
//! ACLs and flags are read-only here: changing them wrongly can lock the user
//! out of their own files, so editing goes through Get Info
//! (`NativeAction::Properties`), which Finder presents with its own safeguards.

use std::{
    ffi::{CStr, c_char, c_int, c_void},
    fs, io,
    os::macos::fs::MetadataExt,
    path::Path,
};

use super::{
    inspect_text::{
        AclEntry, QuarantineInfo, byte_count, describe_attribute, flag_names, parse_acl_text,
        parse_quarantine, permission_string,
    },
    packages::{self, PackageKind},
    tags::{self, FinderTag},
    xattr,
};

const QUARANTINE_ATTRIBUTE: &CStr = c"com.apple.quarantine";
/// `ACL_TYPE_EXTENDED` from `<sys/acl.h>`: the access control lists that
/// Finder and `chmod +a` use.
const ACL_TYPE_EXTENDED: c_int = 0x100;

unsafe extern "C" {
    fn acl_get_link_np(path: *const c_char, acl_type: c_int) -> *mut c_void;
    fn acl_to_text(acl: *mut c_void, length: *mut isize) -> *mut c_char;
    fn acl_free(object: *mut c_void) -> c_int;
}

/// One extended attribute of an item.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtendedAttribute {
    pub name: String,
    /// The value size in bytes, or `None` when the system refused to say.
    pub size: Option<u64>,
    /// What the attribute is for, for the attributes that macOS defines.
    pub description: Option<&'static str>,
}

/// The extended attributes of `path`. Lists names and sizes only; values can be
/// large and private, so they are not read except by the specific functions
/// below.
pub fn extended_attributes(path: &Path) -> io::Result<Vec<ExtendedAttribute>> {
    let path = xattr::c_path(path)?;
    let names = match xattr::list_names(&path) {
        Ok(names) => names,
        Err(error) if xattr::is_missing(&error) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    Ok(names
        .iter()
        .map(|name| {
            let name_text = name.to_string_lossy().into_owned();
            ExtendedAttribute {
                size: xattr::value_size(&path, name).ok(),
                description: describe_attribute(&name_text),
                name: name_text,
            }
        })
        .collect())
}

/// The access control list of `path`, in the order the system evaluates it.
/// Empty when the item has no ACL, which is the usual case.
pub fn access_control_list(path: &Path) -> io::Result<Vec<AclEntry>> {
    let c_path = xattr::c_path(path)?;
    // SAFETY: `c_path` is NUL terminated and outlives the call.
    let acl = unsafe { acl_get_link_np(c_path.as_ptr(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let error = io::Error::last_os_error();
        // ENOENT also means that the item has no ACL, so check the item itself.
        return match error.raw_os_error() {
            Some(libc::ENOENT) => fs::symlink_metadata(path).map(|_| Vec::new()),
            _ if xattr::is_missing(&error) => Ok(Vec::new()),
            _ => Err(error),
        };
    }
    // SAFETY: `acl` came from `acl_get_link_np`; a null length pointer is allowed.
    let text = unsafe { acl_to_text(acl, std::ptr::null_mut()) };
    let result = if text.is_null() {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: `acl_to_text` returns a NUL terminated string that stays valid
        // until `acl_free`.
        let owned = unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: `text` came from `acl_to_text`.
        unsafe { acl_free(text.cast()) };
        Ok(parse_acl_text(&owned))
    };
    // SAFETY: `acl` came from `acl_get_link_np` and is not used again.
    unsafe { acl_free(acl) };
    result
}

/// Where a downloaded file came from, or `None` for a file that was never
/// quarantined. Gatekeeper uses this mark to ask before an app opens for the
/// first time.
pub fn quarantine_info(path: &Path) -> io::Result<Option<QuarantineInfo>> {
    let path = xattr::c_path(path)?;
    match xattr::read_value(&path, QUARANTINE_ATTRIBUTE) {
        Ok(value) => Ok(parse_quarantine(&String::from_utf8_lossy(&value))),
        Err(error) if xattr::is_missing(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// The rows that Properties shows for `path` in addition to the common ones.
/// Each source that fails is left out; a missing row is better than an error
/// in a window that mostly works.
pub(super) fn metadata_rows(path: &Path) -> Vec<(String, String)> {
    let mut rows = Vec::new();
    if let Ok(meta) = fs::symlink_metadata(path) {
        rows.push(("Inode".into(), meta.st_ino().to_string()));
        rows.push(("Hard links".into(), meta.st_nlink().to_string()));
        rows.push(("Owner".into(), account(meta.st_uid(), user_name)));
        rows.push(("Group".into(), account(meta.st_gid(), group_name)));
        rows.push((
            "Permissions".into(),
            format!(
                "{} ({:04o})",
                permission_string(meta.st_mode()),
                meta.st_mode() & 0o7777
            ),
        ));
        let flags = flag_names(meta.st_flags());
        if !flags.is_empty() {
            rows.push(("BSD flags".into(), flags.join(", ")));
        }
    }
    if let Some(package) = packages::package_info(path) {
        let kind = package
            .type_description
            .unwrap_or_else(|| match package.kind {
                PackageKind::Application => "Application".to_owned(),
                PackageKind::DocumentPackage => "Package".to_owned(),
            });
        rows.push(("Bundle".into(), format!("{kind}, opens as one item")));
    }
    if let Ok(tags) = tags::finder_tags(path)
        && !tags.is_empty()
    {
        rows.push(("Finder tags".into(), tag_summary(&tags)));
    }
    if let Ok(Some(quarantine)) = quarantine_info(path) {
        rows.push(("Quarantine".into(), quarantine_summary(&quarantine)));
    }
    if let Ok(entries) = access_control_list(path) {
        for (index, entry) in entries.iter().enumerate() {
            rows.push((format!("ACL {}", index + 1), entry.summary()));
        }
    }
    if let Ok(attributes) = extended_attributes(path)
        && !attributes.is_empty()
    {
        let names: Vec<String> = attributes
            .iter()
            .map(|attribute| match attribute.size {
                Some(size) => format!("{} ({})", attribute.name, byte_count(size)),
                None => attribute.name.clone(),
            })
            .collect();
        rows.push(("Extended attributes".into(), names.join(", ")));
    }
    rows
}

fn tag_summary(tags: &[FinderTag]) -> String {
    tags.iter()
        .map(|tag| {
            let color = tag.color.standard_name();
            if color.is_empty() || color.eq_ignore_ascii_case(&tag.name) {
                tag.name.clone()
            } else {
                format!("{} ({})", tag.name, color.to_lowercase())
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn quarantine_summary(quarantine: &QuarantineInfo) -> String {
    match &quarantine.agent {
        Some(agent) => format!("Downloaded with {agent}; macOS checks it before first open"),
        None => "Downloaded; macOS checks it before first open".to_owned(),
    }
}

/// `name (id)`, or just the id when the account has no name on this Mac.
fn account(id: u32, name_of: fn(u32) -> Option<String>) -> String {
    match name_of(id) {
        Some(name) => format!("{name} ({id})"),
        None => id.to_string(),
    }
}

fn user_name(uid: u32) -> Option<String> {
    let mut buffer = vec![0u8; 1024];
    loop {
        // SAFETY: an all-zero `passwd` is a valid value to overwrite.
        let mut record: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: the record, the buffer and the result pointer are valid for the
        // call; the name points into `buffer`, which lives until this returns.
        let code = unsafe {
            libc::getpwuid_r(
                uid,
                &mut record,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut found,
            )
        };
        if code == libc::ERANGE && buffer.len() < 1 << 20 {
            buffer.resize(buffer.len() * 4, 0);
            continue;
        }
        if code != 0 || found.is_null() {
            return None;
        }
        // SAFETY: a successful lookup sets `pw_name` to a NUL terminated string.
        return Some(
            unsafe { CStr::from_ptr(record.pw_name) }
                .to_string_lossy()
                .into_owned(),
        );
    }
}

fn group_name(gid: u32) -> Option<String> {
    let mut buffer = vec![0u8; 1024];
    loop {
        // SAFETY: an all-zero `group` is a valid value to overwrite.
        let mut record: libc::group = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::group = std::ptr::null_mut();
        // SAFETY: as in `user_name`.
        let code = unsafe {
            libc::getgrgid_r(
                gid,
                &mut record,
                buffer.as_mut_ptr().cast(),
                buffer.len(),
                &mut found,
            )
        };
        if code == libc::ERANGE && buffer.len() < 1 << 20 {
            buffer.resize(buffer.len() * 4, 0);
            continue;
        }
        if code != 0 || found.is_null() {
            return None;
        }
        // SAFETY: a successful lookup sets `gr_name` to a NUL terminated string.
        return Some(
            unsafe { CStr::from_ptr(record.gr_name) }
                .to_string_lossy()
                .into_owned(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::macos::{AclAction, AclPrincipal, TagColor, set_finder_tags};
    use std::process::Command;
    use tempfile::tempdir;

    fn row<'a>(rows: &'a [(String, String)], label: &str) -> Option<&'a str> {
        rows.iter()
            .find(|(name, _)| name == label)
            .map(|(_, value)| value.as_str())
    }

    /// The names of the attributes of `path`, without the provenance mark that
    /// macOS itself adds to files created by some applications. Whether a test
    /// file gets one depends on the program that started the tests.
    fn attribute_names(path: &Path) -> Vec<String> {
        extended_attributes(path)
            .unwrap()
            .into_iter()
            .map(|attribute| attribute.name)
            .filter(|name| name != "com.apple.provenance")
            .collect()
    }

    #[test]
    fn owner_group_and_permissions_describe_the_item() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("script.sh");
        fs::write(&file, b"#!/bin/sh\n").unwrap();
        crate::set_unix_mode(&file, 0o750).unwrap();
        let rows = metadata_rows(&file);
        assert_eq!(row(&rows, "Permissions"), Some("rwxr-x--- (0750)"));
        let uid = fs::metadata(&file).unwrap().st_uid();
        assert!(row(&rows, "Owner").unwrap().ends_with(&format!("({uid})")));
        assert!(row(&rows, "Group").is_some());
    }

    #[test]
    fn extended_attributes_list_names_and_sizes_without_values() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("note.txt");
        fs::write(&file, b"fixture").unwrap();
        assert!(attribute_names(&file).is_empty());

        let path = xattr::c_path(&file).unwrap();
        xattr::write_value(&path, c"user.folio.test", b"secret value").unwrap();
        let quarantine = b"0083;5f3d6c4a;Safari;1A2B3C4D-0000-1111-2222-333344445555";
        xattr::write_value(&path, QUARANTINE_ATTRIBUTE, quarantine).unwrap();

        let attributes = extended_attributes(&file).unwrap();
        let custom = attributes
            .iter()
            .find(|attribute| attribute.name == "user.folio.test")
            .unwrap();
        assert_eq!(custom.size, Some(12));
        assert_eq!(custom.description, None);
        assert!(
            attributes
                .iter()
                .any(|attribute| attribute.description.is_some())
        );

        let rows = metadata_rows(&file);
        let summary = row(&rows, "Extended attributes").unwrap();
        assert!(summary.contains("user.folio.test (12 bytes)"));
        assert!(!summary.contains("secret value"));
        assert!(row(&rows, "Quarantine").unwrap().contains("Safari"));
        assert_eq!(
            quarantine_info(&file).unwrap().unwrap().agent.as_deref(),
            Some("Safari")
        );
    }

    #[test]
    fn a_file_without_quarantine_or_acl_reports_nothing() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("plain.txt");
        fs::write(&file, b"fixture").unwrap();
        assert_eq!(quarantine_info(&file).unwrap(), None);
        assert!(access_control_list(&file).unwrap().is_empty());
        let rows = metadata_rows(&file);
        assert!(row(&rows, "Quarantine").is_none());
        assert!(rows.iter().all(|(label, _)| !label.starts_with("ACL")));
        assert_eq!(
            access_control_list(&dir.path().join("missing"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn an_acl_added_with_chmod_is_read_back() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("shared.txt");
        fs::write(&file, b"fixture").unwrap();
        // `everyone` exists on every Mac, so the entry needs no extra account.
        let added = Command::new("/bin/chmod")
            .args(["+a", "everyone deny delete"])
            .arg(&file)
            .output()
            .unwrap();
        assert!(
            added.status.success(),
            "{}",
            String::from_utf8_lossy(&added.stderr)
        );

        let entries = access_control_list(&file).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].principal, AclPrincipal::Group);
        assert_eq!(entries[0].name, "everyone");
        assert_eq!(entries[0].action, AclAction::Deny);
        assert_eq!(entries[0].rights, ["delete"]);
        let rows = metadata_rows(&file);
        // Remove the entry so that the temporary directory can delete the file.
        Command::new("/bin/chmod")
            .arg("-N")
            .arg(&file)
            .status()
            .unwrap();
        assert_eq!(row(&rows, "ACL 1"), Some("group everyone: deny delete"));
    }

    #[test]
    fn a_symbolic_link_reports_itself_not_its_target() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target.txt");
        let link = dir.path().join("link.txt");
        fs::write(&target, b"fixture").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let path = xattr::c_path(&target).unwrap();
        xattr::write_value(&path, c"user.folio.test", b"x").unwrap();
        assert!(attribute_names(&link).is_empty());
        assert_eq!(attribute_names(&target), ["user.folio.test"]);
    }

    #[test]
    fn tags_appear_with_their_colors() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("report.txt");
        fs::write(&file, b"fixture").unwrap();
        set_finder_tags(
            &file,
            &[
                FinderTag::standard(TagColor::Red),
                FinderTag {
                    name: "Budget".into(),
                    color: TagColor::Blue,
                },
                FinderTag {
                    name: "Later".into(),
                    color: TagColor::None,
                },
            ],
        )
        .unwrap();
        let rows = metadata_rows(&file);
        assert_eq!(row(&rows, "Finder tags"), Some("Red, Budget (blue), Later"));
    }

    #[test]
    fn locked_and_hidden_flags_have_names() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("locked.txt");
        fs::write(&file, b"fixture").unwrap();
        let flagged = Command::new("/usr/bin/chflags")
            .args(["uchg,hidden"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(flagged.success());
        let rows = metadata_rows(&file);
        // Unlock before the temporary directory is removed.
        Command::new("/usr/bin/chflags")
            .args(["nouchg"])
            .arg(&file)
            .status()
            .unwrap();
        assert_eq!(row(&rows, "BSD flags"), Some("locked (uchg), hidden"));
    }
}
