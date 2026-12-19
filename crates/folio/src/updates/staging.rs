//! The private update directory: streaming a download into it, proving the
//! file is the one the signed manifest approved, and remembering the newest
//! version staged so far.

use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};

use super::{
    UpdateError,
    manifest::{Artifact, Version},
};

const NEWEST_STAGED_FILE: &str = "newest-staged-version.json";
const DOWNLOAD_PREFIX: &str = "download-";
const STAGED_PREFIX: &str = "Folio-";
const READ_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Serialize, Deserialize)]
struct NewestStaged {
    version: String,
}

/// A directory only the current user may write to. Installers are launched
/// from here, so it must not be something another account can modify.
pub(super) struct UpdateDirectory {
    path: PathBuf,
}

impl UpdateDirectory {
    /// External folder requests can start several Folio processes. Only one
    /// may download, update the version record or prune staged files at once.
    pub(super) fn lock_for_check(&self) -> io::Result<File> {
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.path.join("update.lock"))?;
        lock.try_lock()?;
        Ok(lock)
    }

    pub(super) fn open(path: PathBuf) -> Result<Self, UpdateError> {
        create_private_directory(&path)
            .map_err(|error| storage("create the update folder", &error))?;
        let metadata = fs::symlink_metadata(&path)
            .map_err(|error| storage("inspect the update folder", &error))?;
        if !metadata.is_dir() {
            return Err(UpdateError::Storage(format!(
                "{} is not a plain folder",
                path.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o022 != 0 {
                return Err(UpdateError::Storage(format!(
                    "{} is writable by other users",
                    path.display()
                )));
            }
        }
        Ok(Self { path })
    }

    /// Where the file for `version` is kept once staged. The name is built
    /// here from verified values, never from the URL.
    pub(super) fn staged_path(&self, version: Version, platform: &str, extension: &str) -> PathBuf {
        self.path
            .join(format!("{STAGED_PREFIX}{version}-{platform}.{extension}"))
    }

    /// The newest version staged on this machine, or 0.0.0 when none is known.
    /// A damaged record is ignored: the running version is a floor of its own.
    pub(super) fn newest_staged_version(&self) -> Version {
        fs::read(self.path.join(NEWEST_STAGED_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<NewestStaged>(&bytes).ok())
            .and_then(|record| record.version.parse().ok())
            .unwrap_or_default()
    }

    pub(super) fn record_staged_version(&self, version: Version) -> Result<(), UpdateError> {
        let record = NewestStaged {
            version: version.to_string(),
        };
        let bytes =
            serde_json::to_vec(&record).map_err(|error| UpdateError::Storage(error.to_string()))?;
        let mut file = tempfile::NamedTempFile::new_in(&self.path)
            .map_err(|error| storage("record the staged version", &error))?;
        file.write_all(&bytes)
            .and_then(|()| file.as_file().sync_all())
            .map_err(|error| storage("record the staged version", &error))?;
        file.persist(self.path.join(NEWEST_STAGED_FILE))
            .map_err(|error| storage("record the staged version", &error.error))?;
        Ok(())
    }

    /// Streams `source` into a private temporary file, enforcing the signed
    /// size while reading, and moves it to `final_path` only if the SHA-256
    /// matches. Nothing else opens the file before it has been proven.
    pub(super) fn stage(
        &self,
        source: impl Read,
        artifact: &Artifact,
        final_path: &Path,
    ) -> Result<(), UpdateError> {
        let mut file = tempfile::Builder::new()
            .prefix(DOWNLOAD_PREFIX)
            .suffix(".part")
            .tempfile_in(&self.path)
            .map_err(|error| storage("create the download file", &error))?;

        let mut digest = Context::new(&SHA256);
        let mut received: u64 = 0;
        let mut chunk = vec![0; READ_CHUNK_BYTES];
        // One byte more than approved is enough to know the download is too big.
        let mut source = source.take(artifact.size.saturating_add(1));
        loop {
            let length = source
                .read(&mut chunk)
                .map_err(|error| UpdateError::Network(format!("the download failed: {error}")))?;
            if length == 0 {
                break;
            }
            received += length as u64;
            if received > artifact.size {
                return Err(UpdateError::Untrusted(format!(
                    "the download is larger than the {} bytes in the manifest",
                    artifact.size
                )));
            }
            digest.update(&chunk[..length]);
            file.write_all(&chunk[..length])
                .map_err(|error| storage("write the download", &error))?;
        }
        if received != artifact.size {
            return Err(UpdateError::Untrusted(format!(
                "the download is {received} bytes but the manifest says {}",
                artifact.size
            )));
        }
        if hex_lowercase(digest.finish().as_ref()) != artifact.sha256 {
            return Err(UpdateError::Untrusted(
                "the download's SHA-256 does not match the manifest".to_owned(),
            ));
        }
        file.as_file()
            .sync_all()
            .map_err(|error| storage("write the download", &error))?;
        file.persist(final_path)
            .map_err(|error| storage("move the download into place", &error.error))?;
        Ok(())
    }

    /// Deletes interrupted downloads and staged installers other than `keep`.
    /// Failures are ignored: leftovers are only clutter.
    pub(super) fn remove_stale_files(&self, keep: &Path) {
        let Ok(entries) = fs::read_dir(&self.path) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let installer = name.strip_prefix(STAGED_PREFIX).is_some_and(|rest| {
                rest.strip_suffix("-windows-x86_64.exe")
                    .or_else(|| rest.strip_suffix("-macos-universal.dmg"))
                    .is_some_and(|version| version.parse::<Version>().is_ok())
            });
            let is_ours =
                installer || (name.starts_with(DOWNLOAD_PREFIX) && name.ends_with(".part"));
            if is_ours && entry.path() != keep {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

/// Re-checks a staged file against the signed manifest's size and SHA-256.
/// Used before reusing a file from an earlier run and again right before
/// handing it to the operating system.
pub(super) fn verify_staged_file(path: &Path, artifact: &Artifact) -> Result<(), UpdateError> {
    let metadata =
        fs::symlink_metadata(path).map_err(|error| storage("find the staged file", &error))?;
    if !metadata.is_file() {
        return Err(UpdateError::Untrusted(
            "the staged update is not a regular file".to_owned(),
        ));
    }
    if metadata.len() != artifact.size {
        return Err(UpdateError::Untrusted(
            "the staged update has the wrong size".to_owned(),
        ));
    }
    let mut file = File::open(path).map_err(|error| storage("open the staged file", &error))?;
    let mut digest = Context::new(&SHA256);
    let mut chunk = vec![0; READ_CHUNK_BYTES];
    loop {
        let length = file
            .read(&mut chunk)
            .map_err(|error| storage("read the staged file", &error))?;
        if length == 0 {
            break;
        }
        digest.update(&chunk[..length]);
    }
    if hex_lowercase(digest.finish().as_ref()) == artifact.sha256 {
        Ok(())
    } else {
        Err(UpdateError::Untrusted(
            "the staged update does not match the manifest".to_owned(),
        ))
    }
}

fn hex_lowercase(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn create_private_directory(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

fn storage(action: &str, error: &io::Error) -> UpdateError {
    UpdateError::Storage(format!("could not {action}: {error}"))
}

#[cfg(test)]
mod tests;
