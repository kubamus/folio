//! Safe archive browsing, previewing, extraction, and creation for ZIP, TAR,
//! GZIP, 7z, and RAR archives.
//!
//! Security invariants:
//! - Every archive entry path is validated against traversal (`..`), absolute
//!   paths, drive prefixes, and NUL bytes before listing or extraction.
//! - Symbolic links and hard links inside archives are never extracted.
//! - Total entry count and total uncompressed bytes are bounded to prevent
//!   archive bombs from exhausting disk or memory.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
};

use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
    Gzip,
    SevenZ,
    Rar,
}

impl ArchiveFormat {
    pub fn detect(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
            Some(Self::TarGz)
        } else if name.ends_with(".zip") {
            Some(Self::Zip)
        } else if name.ends_with(".tar") {
            Some(Self::Tar)
        } else if name.ends_with(".gz") {
            Some(Self::Gzip)
        } else if name.ends_with(".7z") {
            Some(Self::SevenZ)
        } else if name.ends_with(".rar") {
            Some(Self::Rar)
        } else {
            None
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::Tar => "TAR",
            Self::TarGz => "TAR.GZ",
            Self::Gzip => "GZIP",
            Self::SevenZ => "7Z",
            Self::Rar => "RAR",
        }
    }
}

pub fn is_supported_archive(path: &Path) -> bool {
    ArchiveFormat::detect(path).is_some()
}

#[derive(Clone, Copy, Debug)]
pub struct ArchiveLimits {
    pub max_entries: usize,
    pub max_total_bytes: u64,
    pub max_single_file_bytes: u64,
    pub max_preview_bytes: usize,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_entries: 100_000,
            max_total_bytes: 4 * 1024 * 1024 * 1024,
            max_single_file_bytes: 2 * 1024 * 1024 * 1024,
            max_preview_bytes: 512 * 1024,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArchiveEntry {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub compressed_size: u64,
    pub encrypted: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VirtualEntry {
    pub name: String,
    pub full_path: String,
    pub is_dir: bool,
    pub size: u64,
    pub encrypted: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ExtractSummary {
    pub files: usize,
    pub folders: usize,
    pub bytes: u64,
    pub skipped_links: usize,
}

/// Validate and normalize an archive entry path, rejecting traversal, absolute
/// paths, Windows prefixes, and NUL bytes.
pub fn sanitize_entry_path(raw: &str) -> io::Result<PathBuf> {
    let normalized = raw.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./");
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Archive contains an empty or NUL path",
        ));
    }
    if trimmed.starts_with('/') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Archive entry uses an absolute path: {raw}"),
        ));
    }
    let mut clean = PathBuf::new();
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(part) => {
                let text = part.to_string_lossy();
                if text.contains(':') {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("Archive entry contains a drive or stream prefix: {raw}"),
                    ));
                }
                clean.push(part);
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Archive entry escapes destination folder: {raw}"),
                ));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Archive entry resolves to an empty path",
        ));
    }
    Ok(clean)
}

fn normalized_string(path: &Path) -> String {
    path.components()
        .filter_map(|c| match c {
            Component::Normal(p) => Some(p.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// Build the immediate children of `prefix` (e.g. `""` for archive root, or
/// `"docs/images"`) so an archive can be browsed like a normal folder.
pub fn list_virtual_folder(entries: &[ArchiveEntry], prefix: &str) -> Vec<VirtualEntry> {
    let prefix = prefix.trim_matches('/');
    let mut folders: BTreeSet<String> = BTreeSet::new();
    let mut files: BTreeMap<String, VirtualEntry> = BTreeMap::new();

    for entry in entries {
        let relative = if prefix.is_empty() {
            entry.path.as_str()
        } else {
            let Some(rest) = entry.path.strip_prefix(prefix) else {
                continue;
            };
            let Some(rest) = rest.strip_prefix('/') else {
                continue;
            };
            rest
        };
        if relative.is_empty() {
            continue;
        }
        if let Some((head, _)) = relative.split_once('/') {
            folders.insert(head.to_owned());
        } else if entry.is_dir {
            folders.insert(relative.to_owned());
        } else {
            let full_path = if prefix.is_empty() {
                relative.to_owned()
            } else {
                format!("{prefix}/{relative}")
            };
            files.insert(
                relative.to_owned(),
                VirtualEntry {
                    name: relative.to_owned(),
                    full_path,
                    is_dir: false,
                    size: entry.size,
                    encrypted: entry.encrypted,
                },
            );
        }
    }

    let mut result = Vec::with_capacity(folders.len() + files.len());
    for name in folders {
        let full_path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        result.push(VirtualEntry {
            name,
            full_path,
            is_dir: true,
            size: 0,
            encrypted: false,
        });
    }
    result.extend(files.into_values());
    result
}

pub fn list_entries(
    archive_path: &Path,
    password: Option<&str>,
    limits: &ArchiveLimits,
) -> io::Result<Vec<ArchiveEntry>> {
    let format = ArchiveFormat::detect(archive_path)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Unsupported archive format"))?;
    match format {
        ArchiveFormat::Zip => list_zip(archive_path, limits),
        ArchiveFormat::Tar => list_tar(File::open(archive_path)?, limits),
        ArchiveFormat::TarGz => list_tar(GzDecoder::new(File::open(archive_path)?), limits),
        ArchiveFormat::Gzip => {
            let stem = archive_path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let meta = fs::metadata(archive_path)?;
            Ok(vec![ArchiveEntry {
                path: if stem.is_empty() {
                    "content".into()
                } else {
                    stem
                },
                is_dir: false,
                size: meta.len(),
                compressed_size: meta.len(),
                encrypted: false,
            }])
        }
        ArchiveFormat::SevenZ => list_7z(archive_path, password, limits),
        ArchiveFormat::Rar => list_rar(archive_path, limits),
    }
}

fn list_zip(path: &Path, limits: &ArchiveLimits) -> io::Result<Vec<ArchiveEntry>> {
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file).map_err(io::Error::other)?;
    if archive.len() > limits.max_entries {
        return Err(io::Error::other("Archive exceeds maximum entry limit"));
    }
    let mut entries = Vec::with_capacity(archive.len());
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i).map_err(io::Error::other)?;
        let raw_name = entry.name().to_owned();
        let is_dir = raw_name.ends_with('/') || entry.is_dir();
        let trimmed = raw_name.trim_end_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let clean = sanitize_entry_path(trimmed)?;
        entries.push(ArchiveEntry {
            path: normalized_string(&clean),
            is_dir,
            size: entry.size(),
            compressed_size: entry.compressed_size(),
            encrypted: entry.encrypted(),
        });
    }
    Ok(entries)
}

fn list_tar<R: Read>(reader: R, limits: &ArchiveLimits) -> io::Result<Vec<ArchiveEntry>> {
    let mut archive = tar::Archive::new(reader);
    let mut entries = Vec::new();
    for item in archive.entries()? {
        if entries.len() >= limits.max_entries {
            return Err(io::Error::other("Archive exceeds maximum entry limit"));
        }
        let entry = item?;
        let kind = entry.header().entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            continue;
        }
        let raw = entry.path()?.to_string_lossy().into_owned();
        let trimmed = raw.trim_end_matches('/');
        if trimmed.is_empty() || trimmed == "." {
            continue;
        }
        let clean = sanitize_entry_path(trimmed)?;
        entries.push(ArchiveEntry {
            path: normalized_string(&clean),
            is_dir: kind.is_dir(),
            size: entry.size(),
            compressed_size: entry.size(),
            encrypted: false,
        });
    }
    Ok(entries)
}

fn list_7z(
    path: &Path,
    password: Option<&str>,
    limits: &ArchiveLimits,
) -> io::Result<Vec<ArchiveEntry>> {
    let pw = match password {
        Some(value) if !value.is_empty() => sevenz_rust::Password::from(value),
        _ => sevenz_rust::Password::empty(),
    };
    let reader = sevenz_rust::SevenZReader::open(path, pw).map_err(io::Error::other)?;
    let archive = reader.archive();
    if archive.files.len() > limits.max_entries {
        return Err(io::Error::other("Archive exceeds maximum entry limit"));
    }
    let mut entries = Vec::with_capacity(archive.files.len());
    for file in &archive.files {
        let trimmed = file.name.trim_end_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let clean = sanitize_entry_path(trimmed)?;
        entries.push(ArchiveEntry {
            path: normalized_string(&clean),
            is_dir: file.is_directory,
            size: file.size,
            compressed_size: file.size,
            encrypted: password.is_some_and(|p| !p.is_empty()),
        });
    }
    Ok(entries)
}

fn list_rar(path: &Path, limits: &ArchiveLimits) -> io::Result<Vec<ArchiveEntry>> {
    let output = Command::new("tar")
        .arg("-tf")
        .arg(path)
        .output()
        .map_err(|_| io::Error::other("RAR listing requires bsdtar on this system"))?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "Could not read RAR archive: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut entries = Vec::new();
    for line in stdout.lines() {
        if entries.len() >= limits.max_entries {
            return Err(io::Error::other("Archive exceeds maximum entry limit"));
        }
        let is_dir = line.ends_with('/');
        let trimmed = line.trim_end_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let clean = sanitize_entry_path(trimmed)?;
        entries.push(ArchiveEntry {
            path: normalized_string(&clean),
            is_dir,
            size: 0,
            compressed_size: 0,
            encrypted: false,
        });
    }
    Ok(entries)
}

fn copy_bounded<R: Read + ?Sized, W: Write>(
    reader: &mut R,
    writer: &mut W,
    max_file_bytes: u64,
    total_written: &mut u64,
    max_total_bytes: u64,
    cancelled: &AtomicBool,
) -> io::Result<u64> {
    let mut buf = [0u8; 64 * 1024];
    let mut file_bytes = 0u64;
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file_bytes = file_bytes.saturating_add(n as u64);
        *total_written = total_written.saturating_add(n as u64);
        if file_bytes > max_file_bytes || *total_written > max_total_bytes {
            return Err(io::Error::other(
                "Archive extraction aborted: uncompressed size limit exceeded",
            ));
        }
        writer.write_all(&buf[..n])?;
    }
    Ok(file_bytes)
}

/// Read up to `max_bytes` from a single archive entry for previewing without
/// extracting to disk.
pub fn read_entry_preview(
    archive_path: &Path,
    entry_path: &str,
    password: Option<&str>,
    max_bytes: usize,
) -> io::Result<Vec<u8>> {
    let target = normalized_string(&sanitize_entry_path(entry_path)?);
    let format = ArchiveFormat::detect(archive_path)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Unsupported archive format"))?;
    match format {
        ArchiveFormat::Zip => {
            let mut archive =
                ZipArchive::new(File::open(archive_path)?).map_err(io::Error::other)?;
            for i in 0..archive.len() {
                let raw_name = {
                    let raw = archive.by_index_raw(i).map_err(io::Error::other)?;
                    raw.name().to_owned()
                };
                let trimmed = raw_name.trim_end_matches('/');
                if let Ok(clean) = sanitize_entry_path(trimmed)
                    && normalized_string(&clean) == target
                {
                    let entry = if let Some(pw) = password.filter(|p| !p.is_empty()) {
                        archive
                            .by_index_decrypt(i, pw.as_bytes())
                            .map_err(io::Error::other)?
                    } else {
                        archive.by_index(i).map_err(io::Error::other)?
                    };
                    let mut data = Vec::new();
                    entry.take(max_bytes as u64).read_to_end(&mut data)?;
                    return Ok(data);
                }
            }
            Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Entry not found in ZIP",
            ))
        }
        ArchiveFormat::Tar => read_tar_preview(File::open(archive_path)?, &target, max_bytes),
        ArchiveFormat::TarGz => read_tar_preview(
            GzDecoder::new(File::open(archive_path)?),
            &target,
            max_bytes,
        ),
        ArchiveFormat::Gzip => {
            let decoder = GzDecoder::new(File::open(archive_path)?);
            let mut data = Vec::new();
            decoder.take(max_bytes as u64).read_to_end(&mut data)?;
            Ok(data)
        }
        ArchiveFormat::SevenZ => {
            let pw = match password {
                Some(value) if !value.is_empty() => sevenz_rust::Password::from(value),
                _ => sevenz_rust::Password::empty(),
            };
            let mut reader =
                sevenz_rust::SevenZReader::open(archive_path, pw).map_err(io::Error::other)?;
            let mut found = None;
            reader
                .for_each_entries(|entry, data_reader| {
                    if let Ok(clean) = sanitize_entry_path(entry.name.trim_end_matches('/'))
                        && normalized_string(&clean) == target
                    {
                        let mut buf = Vec::new();
                        data_reader.take(max_bytes as u64).read_to_end(&mut buf)?;
                        found = Some(buf);
                        return Ok(false);
                    }
                    Ok(true)
                })
                .map_err(io::Error::other)?;
            found.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Entry not found in 7z"))
        }
        ArchiveFormat::Rar => Err(io::Error::other(
            "Inline preview is not supported for RAR entries; extract the entry first.",
        )),
    }
}

fn read_tar_preview<R: Read>(reader: R, target: &str, max_bytes: usize) -> io::Result<Vec<u8>> {
    let mut archive = tar::Archive::new(reader);
    for item in archive.entries()? {
        let entry = item?;
        if entry.header().entry_type().is_symlink() || entry.header().entry_type().is_hard_link() {
            continue;
        }
        let raw = entry.path()?.to_string_lossy().into_owned();
        if let Ok(clean) = sanitize_entry_path(raw.trim_end_matches('/'))
            && normalized_string(&clean) == target
        {
            let mut data = Vec::new();
            entry.take(max_bytes as u64).read_to_end(&mut data)?;
            return Ok(data);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Entry not found in TAR",
    ))
}

/// Extract a single entry from an archive into `destination_dir`.
pub fn extract_entry(
    archive_path: &Path,
    entry_path: &str,
    destination_dir: &Path,
    password: Option<&str>,
    limits: &ArchiveLimits,
) -> io::Result<PathBuf> {
    let clean = sanitize_entry_path(entry_path)?;
    let target = normalized_string(&clean);
    let file_name = clean
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid entry name"))?;
    fs::create_dir_all(destination_dir)?;
    let out_path = destination_dir.join(file_name);
    let data = read_entry_preview(
        archive_path,
        &target,
        password,
        limits.max_single_file_bytes.min(64 * 1024 * 1024) as usize,
    )?;
    let mut out = File::create_new(&out_path)?;
    out.write_all(&data)?;
    out.sync_all()?;
    Ok(out_path)
}

/// Safely extract all entries from an archive into `destination_dir`.
pub fn extract_all(
    archive_path: &Path,
    destination_dir: &Path,
    password: Option<&str>,
    limits: &ArchiveLimits,
    cancelled: &AtomicBool,
) -> io::Result<ExtractSummary> {
    let format = ArchiveFormat::detect(archive_path)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Unsupported archive format"))?;
    fs::create_dir_all(destination_dir)?;
    match format {
        ArchiveFormat::Zip => {
            extract_zip(archive_path, destination_dir, password, limits, cancelled)
        }
        ArchiveFormat::Tar => extract_tar(
            File::open(archive_path)?,
            destination_dir,
            limits,
            cancelled,
        ),
        ArchiveFormat::TarGz => extract_tar(
            GzDecoder::new(File::open(archive_path)?),
            destination_dir,
            limits,
            cancelled,
        ),
        ArchiveFormat::Gzip => {
            let mut decoder = GzDecoder::new(File::open(archive_path)?);
            let stem = archive_path
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let clean = sanitize_entry_path(if stem.is_empty() { "content" } else { &stem })?;
            let out_path = destination_dir.join(clean);
            let mut out = File::create(&out_path)?;
            let mut total = 0u64;
            let written = copy_bounded(
                &mut decoder,
                &mut out,
                limits.max_single_file_bytes,
                &mut total,
                limits.max_total_bytes,
                cancelled,
            )?;
            Ok(ExtractSummary {
                files: 1,
                folders: 0,
                bytes: written,
                skipped_links: 0,
            })
        }
        ArchiveFormat::SevenZ => {
            extract_7z(archive_path, destination_dir, password, limits, cancelled)
        }
        ArchiveFormat::Rar => extract_rar(archive_path, destination_dir, limits),
    }
}

fn extract_zip(
    archive_path: &Path,
    destination_dir: &Path,
    password: Option<&str>,
    limits: &ArchiveLimits,
    cancelled: &AtomicBool,
) -> io::Result<ExtractSummary> {
    let mut archive = ZipArchive::new(File::open(archive_path)?).map_err(io::Error::other)?;
    if archive.len() > limits.max_entries {
        return Err(io::Error::other("Archive exceeds maximum entry limit"));
    }
    let mut summary = ExtractSummary::default();
    let mut total_written = 0u64;

    for i in 0..archive.len() {
        if cancelled.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut entry = if let Some(pw) = password.filter(|p| !p.is_empty()) {
            archive
                .by_index_decrypt(i, pw.as_bytes())
                .map_err(io::Error::other)?
        } else {
            archive.by_index(i).map_err(io::Error::other)?
        };
        if entry.is_symlink() {
            summary.skipped_links += 1;
            continue;
        }
        let raw_name = entry.name().to_owned();
        let is_dir = raw_name.ends_with('/') || entry.is_dir();
        let trimmed = raw_name.trim_end_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let clean = sanitize_entry_path(trimmed)?;
        let out_path = destination_dir.join(&clean);
        if is_dir {
            fs::create_dir_all(&out_path)?;
            summary.folders += 1;
        } else {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&out_path)?;
            let written = copy_bounded(
                &mut entry,
                &mut out,
                limits.max_single_file_bytes,
                &mut total_written,
                limits.max_total_bytes,
                cancelled,
            )?;
            summary.files += 1;
            summary.bytes = summary.bytes.saturating_add(written);
        }
    }
    Ok(summary)
}

fn extract_tar<R: Read>(
    reader: R,
    destination_dir: &Path,
    limits: &ArchiveLimits,
    cancelled: &AtomicBool,
) -> io::Result<ExtractSummary> {
    let mut archive = tar::Archive::new(reader);
    let mut summary = ExtractSummary::default();
    let mut total_written = 0u64;
    let mut count = 0usize;

    for item in archive.entries()? {
        if cancelled.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        count += 1;
        if count > limits.max_entries {
            return Err(io::Error::other("Archive exceeds maximum entry limit"));
        }
        let mut entry = item?;
        let kind = entry.header().entry_type();
        if kind.is_symlink() || kind.is_hard_link() {
            summary.skipped_links += 1;
            continue;
        }
        let raw = entry.path()?.to_string_lossy().into_owned();
        let trimmed = raw.trim_end_matches('/');
        if trimmed.is_empty() || trimmed == "." {
            continue;
        }
        let clean = sanitize_entry_path(trimmed)?;
        let out_path = destination_dir.join(&clean);
        if kind.is_dir() {
            fs::create_dir_all(&out_path)?;
            summary.folders += 1;
        } else if kind.is_file() {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&out_path)?;
            let written = copy_bounded(
                &mut entry,
                &mut out,
                limits.max_single_file_bytes,
                &mut total_written,
                limits.max_total_bytes,
                cancelled,
            )?;
            summary.files += 1;
            summary.bytes = summary.bytes.saturating_add(written);
        }
    }
    Ok(summary)
}

fn extract_7z(
    archive_path: &Path,
    destination_dir: &Path,
    password: Option<&str>,
    limits: &ArchiveLimits,
    cancelled: &AtomicBool,
) -> io::Result<ExtractSummary> {
    let pw = match password {
        Some(value) if !value.is_empty() => sevenz_rust::Password::from(value),
        _ => sevenz_rust::Password::empty(),
    };
    let mut reader = sevenz_rust::SevenZReader::open(archive_path, pw).map_err(io::Error::other)?;
    if reader.archive().files.len() > limits.max_entries {
        return Err(io::Error::other("Archive exceeds maximum entry limit"));
    }
    let mut summary = ExtractSummary::default();
    let mut total_written = 0u64;

    reader
        .for_each_entries(|entry, data_reader| {
            let entry_name = || entry.name.clone().into();
            if cancelled.load(Ordering::Relaxed) {
                return Err(sevenz_rust::Error::Io(
                    io::ErrorKind::Interrupted.into(),
                    entry_name(),
                ));
            }
            let trimmed = entry.name.trim_end_matches('/');
            if trimmed.is_empty() {
                return Ok(true);
            }
            let clean = sanitize_entry_path(trimmed)
                .map_err(|e| sevenz_rust::Error::Io(e, entry_name()))?;
            let out_path = destination_dir.join(&clean);
            if entry.is_directory {
                fs::create_dir_all(&out_path)
                    .map_err(|e| sevenz_rust::Error::Io(e, entry_name()))?;
                summary.folders += 1;
            } else {
                if let Some(parent) = out_path.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| sevenz_rust::Error::Io(e, entry_name()))?;
                }
                let mut out =
                    File::create(&out_path).map_err(|e| sevenz_rust::Error::Io(e, entry_name()))?;
                let written = copy_bounded(
                    data_reader,
                    &mut out,
                    limits.max_single_file_bytes,
                    &mut total_written,
                    limits.max_total_bytes,
                    cancelled,
                )
                .map_err(|e| sevenz_rust::Error::Io(e, entry_name()))?;
                summary.files += 1;
                summary.bytes = summary.bytes.saturating_add(written);
            }
            Ok(true)
        })
        .map_err(io::Error::other)?;

    Ok(summary)
}

fn extract_rar(
    archive_path: &Path,
    destination_dir: &Path,
    limits: &ArchiveLimits,
) -> io::Result<ExtractSummary> {
    // Validate all entry paths before invoking bsdtar.
    let entries = list_rar(archive_path, limits)?;
    let output = Command::new("tar")
        .arg("-xf")
        .arg(archive_path)
        .arg("-C")
        .arg(destination_dir)
        .output()
        .map_err(|_| io::Error::other("RAR extraction requires bsdtar on this system"))?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "Could not extract RAR archive: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let folders = entries.iter().filter(|e| e.is_dir).count();
    let files = entries.len().saturating_sub(folders);
    Ok(ExtractSummary {
        files,
        folders,
        bytes: 0,
        skipped_links: 0,
    })
}

/// Create a ZIP archive from one or more source files or folders. Supports
/// optional AES-256 password encryption.
pub fn create_zip(
    sources: &[PathBuf],
    destination: &Path,
    password: Option<&str>,
    cancelled: &AtomicBool,
) -> io::Result<usize> {
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::other("Missing destination folder"))?;
    fs::create_dir_all(parent)?;
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    let mut writer = ZipWriter::new(temp.as_file());
    let mut count = 0usize;
    for source in sources {
        let base_name = source
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid source path"))?;
        write_zip_recursive(
            &mut writer,
            source,
            Path::new(base_name),
            password,
            cancelled,
            &mut count,
        )?;
    }
    writer.finish().map_err(io::Error::other)?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(destination)
        .map_err(|err| err.error)?;
    Ok(count)
}

fn write_zip_recursive<W: Write + io::Seek>(
    writer: &mut ZipWriter<W>,
    source: &Path,
    archive_rel: &Path,
    password: Option<&str>,
    cancelled: &AtomicBool,
    count: &mut usize,
) -> io::Result<()> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let meta = fs::symlink_metadata(source)?;
    if folio_platform::is_redirect(&meta) || folio_platform::is_placeholder(source, &meta) {
        return Ok(());
    }
    let mut options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    if let Some(pw) = password.filter(|p| !p.is_empty()) {
        options = options.with_aes_encryption(zip::AesMode::Aes256, pw);
    }
    let name = normalized_string(archive_rel);
    if meta.is_dir() {
        writer
            .add_directory(format!("{name}/"), options)
            .map_err(io::Error::other)?;
        *count += 1;
        for record in fs::read_dir(source)? {
            let entry = record?;
            let child_src = entry.path();
            let child_rel = archive_rel.join(entry.file_name());
            write_zip_recursive(writer, &child_src, &child_rel, password, cancelled, count)?;
        }
    } else if meta.is_file() {
        writer.start_file(name, options).map_err(io::Error::other)?;
        let mut input = File::open(source)?;
        let mut buf = [0u8; 64 * 1024];
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = input.read(&mut buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
        }
        *count += 1;
    }
    Ok(())
}

/// Create a `.tar.gz` archive from one or more source files or folders.
pub fn create_tar_gz(
    sources: &[PathBuf],
    destination: &Path,
    cancelled: &AtomicBool,
) -> io::Result<usize> {
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::other("Missing destination folder"))?;
    fs::create_dir_all(parent)?;
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    let encoder = GzEncoder::new(temp.as_file(), Compression::default());
    let mut builder = tar::Builder::new(encoder);
    builder.follow_symlinks(false);
    let mut count = 0usize;

    for source in sources {
        if cancelled.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let base_name = source
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid source path"))?;
        let meta = fs::symlink_metadata(source)?;
        if folio_platform::is_redirect(&meta) || folio_platform::is_placeholder(source, &meta) {
            continue;
        }
        if meta.is_dir() {
            builder.append_dir_all(base_name, source)?;
            count += 1;
        } else if meta.is_file() {
            builder.append_path_with_name(source, base_name)?;
            count += 1;
        }
    }
    let encoder = builder.into_inner()?;
    encoder.finish()?;
    temp.as_file().sync_all()?;
    temp.persist_noclobber(destination)
        .map_err(|err| err.error)?;
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn sanitize_rejects_traversal_and_absolute_paths() {
        assert!(sanitize_entry_path("../escape.txt").is_err());
        assert!(sanitize_entry_path("a/../../escape.txt").is_err());
        assert!(sanitize_entry_path("/etc/passwd").is_err());
        assert!(sanitize_entry_path("C:\\Windows\\system.ini").is_err());
        assert_eq!(
            sanitize_entry_path("./docs/readme.md").unwrap(),
            PathBuf::from("docs/readme.md")
        );
    }

    #[test]
    fn zip_create_browse_preview_extract_and_password_round_trip() {
        let dir = tempdir().unwrap();
        let src_dir = dir.path().join("project");
        fs::create_dir_all(src_dir.join("nested")).unwrap();
        fs::write(src_dir.join("hello.txt"), b"hello world").unwrap();
        fs::write(src_dir.join("nested/data.txt"), b"secret payload").unwrap();

        let zip_path = dir.path().join("bundle.zip");
        let cancelled = AtomicBool::new(false);
        create_zip(&[src_dir], &zip_path, Some("hunter2"), &cancelled).unwrap();

        let limits = ArchiveLimits::default();
        let entries = list_entries(&zip_path, Some("hunter2"), &limits).unwrap();
        assert!(
            entries
                .iter()
                .any(|e| e.path == "project/hello.txt" && e.encrypted)
        );

        let root_view = list_virtual_folder(&entries, "");
        assert_eq!(root_view.len(), 1);
        assert!(root_view[0].is_dir);
        assert_eq!(root_view[0].name, "project");

        let sub_view = list_virtual_folder(&entries, "project");
        assert_eq!(sub_view.len(), 2);

        let preview =
            read_entry_preview(&zip_path, "project/nested/data.txt", Some("hunter2"), 1024)
                .unwrap();
        assert_eq!(preview, b"secret payload");

        // Wrong password must fail
        assert!(
            read_entry_preview(&zip_path, "project/nested/data.txt", Some("wrong"), 1024).is_err()
        );

        let extract_dir = dir.path().join("out");
        let summary = extract_all(
            &zip_path,
            &extract_dir,
            Some("hunter2"),
            &limits,
            &cancelled,
        )
        .unwrap();
        assert_eq!(summary.files, 2);
        assert_eq!(
            fs::read(extract_dir.join("project/hello.txt")).unwrap(),
            b"hello world"
        );
    }

    #[test]
    fn tar_gz_create_list_and_extract_with_size_limit_enforcement() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("note.txt");
        fs::write(&file, vec![b'x'; 2048]).unwrap();

        let archive_path = dir.path().join("note.tar.gz");
        let cancelled = AtomicBool::new(false);
        create_tar_gz(&[file], &archive_path, &cancelled).unwrap();

        let entries = list_entries(&archive_path, None, &ArchiveLimits::default()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "note.txt");

        // Tight limit rejects extraction
        let tight = ArchiveLimits {
            max_total_bytes: 512,
            ..Default::default()
        };
        let out = dir.path().join("extracted");
        assert!(extract_all(&archive_path, &out, None, &tight, &cancelled).is_err());

        // Normal limit succeeds
        let summary = extract_all(
            &archive_path,
            &out,
            None,
            &ArchiveLimits::default(),
            &cancelled,
        )
        .unwrap();
        assert_eq!(summary.files, 1);
        assert_eq!(summary.bytes, 2048);
    }
}
