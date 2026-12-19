//! iCloud Drive and other File Provider folders on macOS.
//!
//! State comes from file flags and the public ubiquity resource keys. Nothing
//! here opens file content, so asking about an item never downloads it.

use std::{fs, io, os::macos::fs::MetadataExt, path::Path};

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{
    NSArray, NSFileManager, NSNumber, NSString, NSURL, NSURLUbiquitousItemIsDownloadingKey,
    NSURLUbiquitousItemIsUploadingKey,
};

use crate::{CloudAvailability, CloudIssue, CloudState, SyncRoot};

const SF_DATALESS: u32 = 0x4000_0000;

pub(super) fn file_url(path: &Path) -> io::Result<Retained<NSURL>> {
    Ok(NSURL::fileURLWithPath(&NSString::from_str(
        super::super::checked_text(path)?,
    )))
}

pub(super) fn flag(
    values: &objc2_foundation::NSDictionary<objc2_foundation::NSString, AnyObject>,
    key: &NSString,
) -> bool {
    values
        .objectForKey(key)
        .and_then(|value| value.downcast_ref::<NSNumber>().map(NSNumber::boolValue))
        .unwrap_or(false)
}

/// The sync state of `path`, or `None` when no cloud provider manages it.
pub fn cloud_state(path: &Path, metadata: &fs::Metadata) -> Option<CloudState> {
    let stub = path.extension().is_some_and(|ext| ext == "icloud");
    let online_only = metadata.st_flags() & SF_DATALESS != 0 || stub;
    let url = file_url(path).ok()?;
    let ubiquitous = NSFileManager::defaultManager().isUbiquitousItemAtURL(&url);
    if !(online_only || ubiquitous) {
        return None;
    }
    let mut syncing = false;
    if ubiquitous && !online_only {
        let keys = unsafe {
            NSArray::from_slice(&[
                NSURLUbiquitousItemIsUploadingKey,
                NSURLUbiquitousItemIsDownloadingKey,
            ])
        };
        if let Ok(values) = url.resourceValuesForKeys_error(&keys) {
            syncing = unsafe {
                flag(&values, NSURLUbiquitousItemIsUploadingKey)
                    || flag(&values, NSURLUbiquitousItemIsDownloadingKey)
            };
        }
    }
    Some(CloudState {
        availability: if online_only {
            CloudAvailability::OnlineOnly
        } else {
            CloudAvailability::Local
        },
        syncing,
        error: None,
    })
}

/// Downloading an iCloud item does not guarantee permanent local retention.
pub fn cloud_keep_on_device(_path: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Use Finder to manage offline retention.",
    ))
}

/// Remove the local copy of an iCloud Drive item and keep it in iCloud.
pub fn cloud_free_space(path: &Path) -> io::Result<()> {
    let url = file_url(path)?;
    NSFileManager::defaultManager()
        .evictUbiquitousItemAtURL_error(&url)
        .map_err(|error| io::Error::other(error.to_string()))
}

/// Ask iCloud to download the item in the background. Returns `true` when the
/// system took over the download.
pub fn cloud_start_download(path: &Path) -> io::Result<bool> {
    let url = file_url(path)?;
    NSFileManager::defaultManager()
        .startDownloadingUbiquitousItemAtURL_error(&url)
        .map(|()| true)
        .map_err(|error| io::Error::other(error.to_string()))
}

/// iCloud Drive and File Provider folders under `~/Library`.
pub fn sync_roots() -> Vec<SyncRoot> {
    let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        return Vec::new();
    };
    let mut roots = Vec::new();
    let icloud = home.join("Library/Mobile Documents/com~apple~CloudDocs");
    if icloud.is_dir() {
        roots.push(SyncRoot {
            provider: "iCloud Drive".into(),
            path: icloud,
        });
    }
    if let Ok(entries) = fs::read_dir(home.join("Library/CloudStorage")) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Folders read `OneDrive-Personal`, `GoogleDrive-name@example.com`.
            let provider = name.split('-').next().unwrap_or(&name).to_owned();
            roots.push(SyncRoot {
                provider,
                path: entry.path(),
            });
        }
    }
    roots
}

/// Explain a BSD error code raised while a file is materialized.
pub(crate) fn classify_cloud_code(code: i32) -> Option<CloudIssue> {
    Some(match code {
        libc::ENETDOWN | libc::ENETUNREACH | libc::EHOSTUNREACH => CloudIssue::Offline,
        libc::ETIMEDOUT => CloudIssue::TimedOut,
        libc::EDQUOT | libc::ENOSPC => CloudIssue::OutOfSpace,
        libc::EACCES | libc::EPERM => CloudIssue::AccessDenied,
        libc::EBUSY => CloudIssue::InUse,
        libc::EAUTH | libc::ENEEDAUTH => CloudIssue::SignInRequired,
        _ => return None,
    })
}
