//! Cloud-backed folders on Windows (OneDrive and other Cloud Files providers).
//!
//! Everything here reads attributes only. Nothing opens file content, so
//! asking about an item never downloads it.

use std::{fs, io, os::windows::fs::MetadataExt, path::Path};

use windows_sys::Win32::{
    Foundation::INVALID_HANDLE_VALUE,
    Storage::{
        CloudFilters::{
            CF_PLACEHOLDER_STATE_IN_SYNC, CF_PLACEHOLDER_STATE_INVALID,
            CF_PLACEHOLDER_STATE_PLACEHOLDER, CfGetPlaceholderStateFromFindData,
        },
        FileSystem::{
            FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_UNPINNED, FindClose, FindFirstFileW,
            SetFileAttributesW, WIN32_FIND_DATAA, WIN32_FIND_DATAW,
        },
    },
};

use crate::{CloudAvailability, CloudIssue, CloudState, SyncRoot};

/// `FILE_ATTRIBUTE_OFFLINE`, `RECALL_ON_OPEN` and `RECALL_ON_DATA_ACCESS`:
/// reading the content makes the provider download it first.
const ONLINE_ONLY_ATTRIBUTES: u32 = 0x1000 | 0x40000 | 0x400000;

/// The sync state of `path`, or `None` when no cloud provider manages it.
/// Pass the item's own metadata (not the target of a link).
pub fn cloud_state(path: &Path, metadata: &fs::Metadata) -> Option<CloudState> {
    let attributes = metadata.file_attributes();
    let online_only = attributes & ONLINE_ONLY_ATTRIBUTES != 0;
    let pinned = attributes & FILE_ATTRIBUTE_PINNED != 0;
    let unpinned = attributes & FILE_ATTRIBUTE_UNPINNED != 0;
    // Only items that look like placeholders are worth the extra lookup.
    let reparse = attributes & 0x400 != 0;
    let placeholder = if online_only || pinned || unpinned || reparse {
        placeholder_state(path)
    } else {
        None
    };
    let is_placeholder = placeholder.is_some_and(|state| {
        state != CF_PLACEHOLDER_STATE_INVALID && state & CF_PLACEHOLDER_STATE_PLACEHOLDER != 0
    });
    if !(online_only || pinned || unpinned || is_placeholder) {
        return None;
    }
    let availability = if online_only {
        CloudAvailability::OnlineOnly
    } else if pinned {
        CloudAvailability::AlwaysKeep
    } else {
        CloudAvailability::Local
    };
    // A placeholder that is not "in sync" has changes the provider has not
    // finished exchanging with the cloud.
    let syncing = is_placeholder
        && placeholder.is_some_and(|state| state & CF_PLACEHOLDER_STATE_IN_SYNC == 0);
    Some(CloudState {
        availability,
        syncing,
        error: None,
    })
}

/// Ask the Cloud Files platform about an item using only its directory entry.
fn placeholder_state(path: &Path) -> Option<u32> {
    let wide = super::wide(&super::extended_path(path).ok()?).ok()?;
    let mut data = unsafe { std::mem::zeroed::<WIN32_FIND_DATAW>() };
    // `wide` is terminated and `data` is a writable record of the right type.
    let handle = unsafe { FindFirstFileW(wide.as_ptr(), &mut data) };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // The handle came from a successful search. The function reads only the
    // attributes and reparse tag, which have the same layout in the narrow and
    // wide records.
    let state = unsafe {
        FindClose(handle);
        CfGetPlaceholderStateFromFindData(std::ptr::from_ref(&data).cast::<WIN32_FIND_DATAA>())
    };
    Some(state)
}

fn change_attributes(path: &Path, set: u32, clear: u32) -> io::Result<()> {
    let current = fs::symlink_metadata(path)?;
    if cloud_state(path, &current).is_none() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "No cloud provider manages this item",
        ));
    }
    let attributes = (current.file_attributes() | set) & !clear;
    let wide = super::wide(&super::extended_path(path)?)?;
    // The path is terminated and outlives the call.
    if unsafe { SetFileAttributesW(wide.as_ptr(), attributes) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Ask the provider to keep the content on this device (`attrib +P -U`).
pub fn cloud_keep_on_device(path: &Path) -> io::Result<()> {
    change_attributes(path, FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_UNPINNED)
}

/// Ask the provider to remove the local content and keep it online only
/// (`attrib +U -P`).
pub fn cloud_free_space(path: &Path) -> io::Result<()> {
    change_attributes(path, FILE_ATTRIBUTE_UNPINNED, FILE_ATTRIBUTE_PINNED)
}

/// Windows providers download when the content is read, so there is nothing
/// to start here. The caller reads the file to make it local.
pub fn cloud_start_download(_path: &Path) -> io::Result<bool> {
    Ok(false)
}

/// The sync roots registered with Windows, with the provider's name.
pub fn sync_roots() -> Vec<SyncRoot> {
    use ::windows::{
        Storage::{IStorageItem, Provider::StorageProviderSyncRootManager},
        core::Interface,
    };
    let read = || -> ::windows::core::Result<Vec<SyncRoot>> {
        let mut roots = Vec::new();
        for info in StorageProviderSyncRootManager::GetCurrentSyncRoots()? {
            let identifier = info.Id()?.to_string();
            // Identifiers read `Provider!SecurityId!AccountId`. Only the
            // provider is of interest; the rest names the signed-in account.
            let provider = identifier.split('!').next().unwrap_or_default().to_owned();
            let folder = info.Path()?;
            let item: IStorageItem = folder.cast()?;
            let path = item.Path()?.to_string();
            if !provider.is_empty() && !path.is_empty() {
                roots.push(SyncRoot {
                    provider,
                    path: path.into(),
                });
            }
        }
        Ok(roots)
    };
    read().unwrap_or_default()
}

/// Explain a Windows error code raised by the Cloud Files platform.
pub(crate) fn classify_cloud_code(code: i32) -> Option<CloudIssue> {
    use windows_sys::Win32::Foundation::*;
    Some(match code as u32 {
        ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING | ERROR_CLOUD_FILE_PROVIDER_TERMINATED => {
            CloudIssue::ProviderNotRunning
        }
        ERROR_CLOUD_FILE_NETWORK_UNAVAILABLE => CloudIssue::Offline,
        ERROR_CLOUD_FILE_AUTHENTICATION_FAILED => CloudIssue::SignInRequired,
        ERROR_CLOUD_FILE_REQUEST_TIMEOUT
        | ERROR_CLOUD_FILE_US_MESSAGE_TIMEOUT
        | ERROR_CLOUD_FILE_REQUEST_ABORTED
        | ERROR_CLOUD_FILE_REQUEST_CANCELED => CloudIssue::TimedOut,
        ERROR_CLOUD_FILE_IN_USE | ERROR_CLOUD_FILE_PROPERTY_LOCK_CONFLICT => CloudIssue::InUse,
        ERROR_CLOUD_FILE_INSUFFICIENT_RESOURCES => CloudIssue::OutOfSpace,
        ERROR_CLOUD_FILE_ACCESS_DENIED | ERROR_CLOUD_FILE_DEHYDRATION_DISALLOWED => {
            CloudIssue::AccessDenied
        }
        ERROR_CLOUD_FILE_NOT_IN_SYNC
        | ERROR_CLOUD_FILE_NOT_SUPPORTED
        | ERROR_CLOUD_FILE_INVALID_REQUEST
        | ERROR_CLOUD_FILE_READ_ONLY_VOLUME
        | ERROR_CLOUD_FILE_PINNED
        | ERROR_CLOUD_FILE_NOT_UNDER_SYNC_ROOT
        | ERROR_CLOUD_FILE_UNSUCCESSFUL
        | ERROR_CLOUD_FILE_METADATA_CORRUPT => CloudIssue::NotAvailable,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_errors_have_plain_explanations() {
        assert_eq!(
            classify_cloud_code(362),
            Some(CloudIssue::ProviderNotRunning)
        );
        assert_eq!(classify_cloud_code(388), Some(CloudIssue::Offline));
        assert_eq!(classify_cloud_code(5), None);
    }

    #[test]
    fn pinning_and_freeing_change_the_provider_attributes() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("report.docx");
        fs::write(&file, b"content").unwrap();
        // An ordinary file belongs to no provider, so nothing may change.
        assert!(cloud_keep_on_device(&file).is_err());
        assert_eq!(
            fs::symlink_metadata(&file).unwrap().file_attributes() & FILE_ATTRIBUTE_PINNED,
            0
        );
        // Mark it as a provider would, then use the public actions.
        let status = std::process::Command::new("attrib.exe")
            .arg("+U")
            .arg(&file)
            .status()
            .unwrap();
        assert!(status.success());
        let metadata = fs::symlink_metadata(&file).unwrap();
        assert_eq!(
            cloud_state(&file, &metadata).map(|state| state.availability),
            Some(CloudAvailability::Local)
        );
        cloud_keep_on_device(&file).unwrap();
        let metadata = fs::symlink_metadata(&file).unwrap();
        assert_eq!(
            cloud_state(&file, &metadata).map(|state| state.availability),
            Some(CloudAvailability::AlwaysKeep)
        );
        cloud_free_space(&file).unwrap();
        let attributes = fs::symlink_metadata(&file).unwrap().file_attributes();
        assert_eq!(attributes & FILE_ATTRIBUTE_PINNED, 0);
        assert_ne!(attributes & FILE_ATTRIBUTE_UNPINNED, 0);
    }

    #[test]
    fn offline_attribute_reports_an_online_only_item() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("photo.jpg");
        fs::write(&file, b"placeholder").unwrap();
        assert!(
            std::process::Command::new("attrib.exe")
                .arg("+O")
                .arg(&file)
                .status()
                .unwrap()
                .success()
        );
        let metadata = fs::symlink_metadata(&file).unwrap();
        let state = cloud_state(&file, &metadata).unwrap();
        assert_eq!(state.availability, CloudAvailability::OnlineOnly);
    }
}
