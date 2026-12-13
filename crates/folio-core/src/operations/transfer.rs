use super::*;
use folio_platform::{copy_file, copy_folder_metadata, is_placeholder};

pub(super) fn run(
    source: &Path,
    target: PathBuf,
    moving: bool,
    replace: Option<Stamp>,
    progress: &Progress,
) -> io::Result<Outcome> {
    run_transfer(source, target, moving, replace, progress, true)
}

fn run_transfer(
    source: &Path,
    target: PathBuf,
    moving: bool,
    replace: Option<Stamp>,
    progress: &Progress,
    allow_fast_rename: bool,
) -> io::Result<Outcome> {
    let parent = target
        .parent()
        .ok_or_else(|| invalid("No destination folder"))?;
    let source_info = fs::symlink_metadata(source)?;
    if source_info.is_dir() && fs::canonicalize(parent)?.starts_with(fs::canonicalize(source)?) {
        return Err(invalid("A folder cannot be placed inside itself"));
    }

    // Same-volume moves keep the filesystem's identity, streams and metadata.
    if moving && replace.is_none() && allow_fast_rename {
        match rename_exclusive(source, &target) {
            Ok(()) => return Ok(Outcome::created(target, Some(source.to_owned()))),
            Err(error) if error.kind() == io::ErrorKind::CrossesDevices => {}
            Err(error) => return Err(error),
        }
    }
    let staging = tempfile::Builder::new()
        .prefix(".folio-transfer-")
        .tempdir_in(parent)?;
    let staged = staging.path().join("content");
    let mut copied = moving.then(Vec::new);
    copy_tree(source, &staged, 0, progress, &mut copied)?;
    progress.check()?;

    // A replacement is recoverable from the OS trash. Never delete a destination
    // just because a rename failed or a process created a file during the copy.
    let mut backup = None;
    if let Some(original) = &replace {
        original.verify(&target)?;
        backup = folio_platform::recycle(&target)?;
    }
    if let Err(error) = rename_exclusive(&staged, &target) {
        if let Some(item) = &backup
            && let Err(restore_error) = folio_platform::restore(item)
        {
            return Err(io::Error::other(format!(
                "{error}. Previous file is in the system trash. Restore failed. {restore_error}"
            )));
        }
        if replace.is_some() && backup.is_none() {
            return Err(io::Error::other(format!(
                "{error}. Recover the previous file from system trash."
            )));
        }
        return Err(error);
    }

    let mut result = Outcome::created(target.clone(), None);
    if moving {
        // The destination is complete. A cancellation or a concurrent change
        // leaves both copies in place. Never recursively erase the source tree.
        let finish = || -> io::Result<()> {
            for (path, stamp) in copied.into_iter().flatten().rev() {
                progress.check()?;
                stamp.verify(&path)?;
            }
            progress.check()?;
            folio_platform::recycle(source)?;
            Ok(())
        };
        match finish() {
            Ok(()) => result = Outcome::created(target, Some(source.to_owned())),
            Err(error) => {
                result.warning = Some(format!(
                    "Copy completed. Could not retire the source. Check both locations. {error}"
                ))
            }
        }
    }
    if replace.is_some() {
        result.undo = None;
        result.warning = Some(format!(
            "{}Previous destination is in the system trash. Replacement has no automatic undo.",
            result
                .warning
                .map(|message| format!("{message} "))
                .unwrap_or_default()
        ));
    }
    Ok(result)
}

fn copy_tree(
    source: &Path,
    target: &Path,
    depth: usize,
    progress: &Progress,
    copied: &mut Option<Vec<(PathBuf, Stamp)>>,
) -> io::Result<()> {
    progress.check()?;
    if depth > 256 {
        return Err(invalid("Folder nesting exceeds the safe copy limit"));
    }
    let metadata = fs::symlink_metadata(source)?;
    if is_placeholder(source, &metadata) || is_redirect(&metadata) {
        return Err(invalid(&format!(
            "Cannot safely copy a link, reparse point or online-only item. {}",
            source.display()
        )));
    }
    let stamp = Stamp::read(source)?;
    if metadata.is_file() {
        copy_file(source, target, &progress.cancelled, &progress.bytes)?;
        let destination = fs::symlink_metadata(target)?;
        if is_redirect(&destination)
            || !destination.is_file()
            || destination.len() != metadata.len()
        {
            return Err(io::Error::other("Copy did not produce the expected file"));
        }
    } else if metadata.is_dir() {
        fs::create_dir(target)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_tree(
                &entry.path(),
                &target.join(entry.file_name()),
                depth + 1,
                progress,
                copied,
            )?;
        }
        copy_folder_metadata(source, target)?;
    } else {
        return Err(invalid("Special files cannot be copied"));
    }
    stamp.verify(source)?;
    if let Some(paths) = copied {
        paths.push((source.to_owned(), stamp));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn cross_volume_move_publishes_copy_and_keeps_source_if_cancelled_before_retire() {
        let dir = tempdir().unwrap();
        let from = dir.path().join("source.txt");
        let to = dir.path().join("moved.txt");
        fs::write(&from, b"important payload").unwrap();

        let cancelled = Progress::default();
        cancelled.cancel();
        assert_eq!(
            run_transfer(&from, to.clone(), true, None, &cancelled, false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert!(!to.exists());
        assert_eq!(fs::read(&from).unwrap(), b"important payload");
    }
}
