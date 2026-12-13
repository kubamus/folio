//! Blocking filesystem transactions. The desktop runs them on a worker and
//! decides how to present collisions, partial successes and irreversible actions.
mod transfer;

use std::{
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
    sync::{
        Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::SystemTime,
};

use folio_platform::{Recycled, is_redirect};
#[cfg(not(windows))]
use renamore::rename_exclusive;

#[cfg(windows)]
fn rename_exclusive(from: &Path, to: &Path) -> io::Result<()> {
    renamore::rename_exclusive(
        folio_platform::extended_path(from)?,
        folio_platform::extended_path(to)?,
    )
}

#[derive(Default)]
pub struct Progress {
    cancelled: AtomicBool,
    paused: Mutex<bool>,
    pause_signal: Condvar,
    bytes: AtomicU64,
}

impl Progress {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Ok(mut paused) = self.paused.lock() {
            *paused = false;
            self.pause_signal.notify_all();
        }
    }
    pub fn pause(&self) {
        if let Ok(mut paused) = self.paused.lock() {
            *paused = true;
        }
    }
    pub fn resume(&self) {
        if let Ok(mut paused) = self.paused.lock() {
            *paused = false;
            self.pause_signal.notify_all();
        }
    }
    pub fn is_paused(&self) -> bool {
        self.paused.lock().is_ok_and(|paused| *paused)
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
    pub fn wait_if_paused(&self) -> io::Result<()> {
        let mut paused = self.paused.lock().unwrap_or_else(|e| e.into_inner());
        while *paused && !self.is_cancelled() {
            paused = self
                .pause_signal
                .wait(paused)
                .unwrap_or_else(|e| e.into_inner());
        }
        self.check()
    }
    fn check(&self) -> io::Result<()> {
        if self.is_cancelled() {
            Err(io::ErrorKind::Interrupted.into())
        } else {
            Ok(())
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Conflict {
    Ask,
    Skip,
    KeepBoth,
    Replace,
}

#[derive(Debug, Clone)]
pub enum Operation {
    CreateFile(PathBuf),
    CreateFolder(PathBuf),
    Copy { from: PathBuf, to: PathBuf },
    Move { from: PathBuf, to: PathBuf },
    Recycle(PathBuf),
    DeletePermanently(PathBuf),
    Restore(Recycled),
    RemoveConfirmed(Removal),
}

/// Capture the item before presenting a deletion prompt. Refuse to act on a
/// replacement that appeared at the same path while the prompt was open.
#[derive(Debug, Clone)]
pub struct Removal {
    path: PathBuf,
    stamp: Stamp,
    permanent: bool,
}

impl Removal {
    pub fn prepare(path: PathBuf, permanent: bool) -> io::Result<Self> {
        check_path(&path)?;
        let stamp = Stamp::read(&path)?;
        Ok(Self {
            path,
            stamp,
            permanent,
        })
    }
}

#[derive(Debug)]
pub struct Outcome {
    path: PathBuf,
    undo: Option<Undo>,
    warning: Option<String>,
}

impl Outcome {
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }
    pub fn into_undo(self) -> Option<Undo> {
        self.undo
    }

    fn created(path: PathBuf, previous: Option<PathBuf>) -> Self {
        let inverse = match previous {
            Some(original) => Operation::Move {
                from: path.clone(),
                to: original,
            },
            None => Operation::Recycle(path.clone()),
        };
        let stamp = Stamp::read(&path).ok();
        let undo = stamp.map(|stamp| Undo {
            action: inverse,
            stamp: Some(stamp),
        });
        let warning = undo
            .is_none()
            .then(|| "The item changed before it could be recorded for undo.".into());
        Self {
            path,
            undo,
            warning,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Undo {
    action: Operation,
    stamp: Option<Stamp>,
}

impl Undo {
    pub(crate) fn from_operation(action: Operation) -> Option<Self> {
        let stamp = Stamp::read(&action.source()).ok()?;
        Some(Self {
            action,
            stamp: Some(stamp),
        })
    }

    pub fn path(&self) -> PathBuf {
        self.action.source()
    }
    pub fn is_restore(&self) -> bool {
        matches!(self.action, Operation::Restore(_))
    }

    /// The returned inverse is the redo record. Never resolve a collision
    /// automatically during undo, even if the original command used Replace.
    pub fn apply(&self, progress: &Progress) -> io::Result<Outcome> {
        if let Some(expected) = &self.stamp {
            expected.verify(&self.path())?;
        }
        self.action
            .run(Conflict::Ask, progress)?
            .ok_or_else(|| io::Error::other("Undo was skipped"))
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Stamp {
    kind: fs::FileType,
    length: u64,
    created: Option<SystemTime>,
    modified: SystemTime,
}

impl Stamp {
    fn read(path: &Path) -> io::Result<Self> {
        let info = fs::symlink_metadata(path)?;
        Ok(Self {
            kind: info.file_type(),
            length: info.len(),
            created: info.created().ok(),
            modified: info.modified()?,
        })
    }

    fn verify(&self, path: &Path) -> io::Result<()> {
        if *self == Self::read(path)? {
            Ok(())
        } else {
            Err(io::Error::other(format!(
                "{} changed during the operation",
                path.display()
            )))
        }
    }
}

/// Names supplied by an editor must designate exactly one child. Never trim a
/// name silently or let a paste become an absolute path or a parent traversal.
pub fn child(parent: &Path, name: &OsStr) -> io::Result<PathBuf> {
    let candidate = Path::new(name);
    let valid = matches!(candidate.components().next(), Some(Component::Normal(part)) if part == name)
        && !name.as_encoded_bytes().contains(&0);
    if !valid {
        return Err(invalid("Enter a single file or folder name"));
    }
    #[cfg(windows)]
    {
        let text = name.to_string_lossy();
        let stem = text
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        let numbered = stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"));
        if text.ends_with([' ', '.'])
            || text.chars().any(|c| c < ' ' || r#"<>:"/\|?*"#.contains(c))
            || matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            || numbered.is_some_and(|suffix| {
                suffix.chars().count() == 1 && "123456789¹²³".contains(suffix)
            })
        {
            return Err(invalid("That name is reserved or invalid on Windows"));
        }
    }
    Ok(parent.join(name))
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn check_path(path: &Path) -> io::Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(invalid("Choose an absolute path without parent traversal"));
    }
    let Some(name) = path.file_name() else {
        return Err(invalid("A volume root cannot be modified"));
    };
    child(
        path.parent()
            .ok_or_else(|| invalid("Missing parent folder"))?,
        name,
    )?;
    Ok(())
}

pub fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn available_name(path: &Path, folder: bool) -> io::Result<PathBuf> {
    let file_name = path
        .file_name()
        .ok_or_else(|| invalid("Missing file name"))?;
    let stem = if folder {
        file_name
    } else {
        path.file_stem().unwrap_or(file_name)
    };
    for number in 2u32.. {
        let mut name = stem.to_os_string();
        name.push(format!(" ({number})"));
        if !folder && let Some(extension) = path.extension() {
            name.push(".");
            name.push(extension);
        }
        let next = path.with_file_name(name);
        if !exists(&next)? {
            return Ok(next);
        }
    }
    Err(io::Error::other("No available name"))
}

impl Operation {
    pub fn source(&self) -> PathBuf {
        match self {
            Self::CreateFile(path)
            | Self::CreateFolder(path)
            | Self::Recycle(path)
            | Self::DeletePermanently(path) => path.clone(),
            Self::Copy { from, .. } | Self::Move { from, .. } => from.clone(),
            Self::Restore(item) => item.original_path(),
            Self::RemoveConfirmed(removal) => removal.path.clone(),
        }
    }

    pub fn destination(&self) -> PathBuf {
        match self {
            Self::Copy { to, .. } | Self::Move { to, .. } => to.clone(),
            _ => self.source(),
        }
    }

    pub fn run(&self, policy: Conflict, progress: &Progress) -> io::Result<Option<Outcome>> {
        progress.wait_if_paused()?;
        let source = self.source();
        check_path(&source)?;
        let mut destination = self.destination();
        check_path(&destination)?;
        let folder = match self {
            Self::RemoveConfirmed(removal) => {
                removal.stamp.verify(&source)?;
                let action = if removal.permanent {
                    Self::DeletePermanently(source)
                } else {
                    Self::Recycle(source)
                };
                return action.run(policy, progress);
            }
            Self::Recycle(_) => {
                let ticket = folio_platform::recycle(&source)?;
                let undo = ticket.map(|item| Undo {
                    action: Self::Restore(item),
                    stamp: None,
                });
                let warning = undo
                    .is_none()
                    .then(|| "Use the system Trash or Recycle Bin to restore this item.".into());
                return Ok(Some(Outcome {
                    path: source,
                    undo,
                    warning,
                }));
            }
            Self::Restore(item) => {
                if exists(&source)? {
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                folio_platform::restore(item)?;
                return Ok(Some(Outcome::created(source, None)));
            }
            Self::DeletePermanently(_) => {
                let meta = fs::symlink_metadata(&source)?;
                if meta.is_dir() && !is_redirect(&meta) {
                    fs::remove_dir_all(&source)?;
                } else {
                    remove_leaf(&source, &meta)?;
                }
                return Ok(Some(Outcome {
                    path: source,
                    undo: None,
                    warning: Some("Permanently deleted. This cannot be undone.".into()),
                }));
            }
            Self::CreateFolder(_) => true,
            Self::CreateFile(_) => false,
            Self::Copy { .. } | Self::Move { .. } => fs::symlink_metadata(&source)?.is_dir(),
        };

        let mut replace = None;
        if exists(&destination)? {
            match policy {
                Conflict::Ask => return Err(io::ErrorKind::AlreadyExists.into()),
                Conflict::Skip => return Ok(None),
                Conflict::KeepBoth => destination = available_name(&destination, folder)?,
                Conflict::Replace => {
                    if !matches!(self, Self::Copy { .. } | Self::Move { .. }) {
                        return Err(invalid("Creation cannot replace an existing item"));
                    }
                    let target = fs::symlink_metadata(&destination)?;
                    if target.is_dir() || is_redirect(&target) || folder {
                        return Err(invalid("Choose Keep both or Skip for folders and links"));
                    }
                    if fs::canonicalize(&source)? == fs::canonicalize(&destination)? {
                        return Err(invalid("An item cannot replace itself"));
                    }
                    replace = Some(Stamp::read(&destination)?);
                }
            }
        }
        let outcome = match self {
            Self::CreateFolder(_) => {
                fs::create_dir(&destination)?;
                Outcome::created(destination, None)
            }
            Self::CreateFile(_) => {
                fs::File::create_new(&destination)?;
                Outcome::created(destination, None)
            }
            Self::Copy { .. } | Self::Move { .. } => transfer::run(
                &source,
                destination,
                matches!(self, Self::Move { .. }),
                replace,
                progress,
            )?,
            _ => unreachable!("deletions and restorations return before collision handling"),
        };
        Ok(Some(outcome))
    }
}

fn remove_leaf(path: &Path, metadata: &fs::Metadata) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const DIRECTORY: u32 = 0x10;
        if metadata.file_attributes() & DIRECTORY != 0 {
            return fs::remove_dir(path);
        }
    }
    #[cfg(not(windows))]
    let _ = metadata;
    fs::remove_file(path)
}
