use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardWriting, NSWorkspace};
use objc2_foundation::{NSArray, NSFileManager, NSString, NSURL};
use std::{
    ffi::{CString, OsStr},
    fs,
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering},
    time::Duration,
};

mod cloud;
mod context_menu;
mod folder_reader;
mod inspect;
mod inspect_text;
mod native_search;
mod network;
mod packages;
mod shell_actions;
mod tag_plist;
mod tags;
mod tool;
mod volumes;
mod xattr;
pub(crate) use cloud::classify_cloud_code;
pub use cloud::{
    cloud_free_space, cloud_keep_on_device, cloud_start_download, cloud_state, sync_roots,
};
pub use folder_reader::{FolderItem, FolderItemKind, FolderReader};
pub use inspect::{ExtendedAttribute, access_control_list, extended_attributes, quarantine_info};
pub use inspect_text::{AclAction, AclEntry, AclPrincipal, QuarantineInfo};
pub use native_search::{native_coverage, native_search};
pub(crate) use network::classify_network_code;
pub use network::{
    connect_share, contact_server, disconnect_share, discover_servers, is_network_path, list_shares,
};
pub use packages::{PackageInfo, PackageKind, is_hidden_item, launch_application, package_info};
pub(crate) use shell_actions::{
    platform_action_available, platform_item_action, platform_place, platform_terminal,
};
pub use tags::{FinderTag, TagColor, finder_tags, set_finder_tags};
pub use volumes::volume_name;

/// `chflags` finishes at once. This only ends a stuck program.
const FLAGS_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Debug)]
pub struct Recycled {
    original: PathBuf,
    trashed: PathBuf,
}

impl Recycled {
    pub fn original_path(&self) -> PathBuf {
        self.original.clone()
    }
}

pub fn recycle(path: &Path) -> io::Result<Option<Recycled>> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(super::checked_text(path)?));
    let mut result = None;
    NSFileManager::defaultManager()
        .trashItemAtURL_resultingItemURL_error(&url, Some(&mut result))
        .map_err(|error| io::Error::other(error.to_string()))?;
    Ok(result.and_then(|url| url.path()).map(|result| Recycled {
        original: path.to_owned(),
        trashed: PathBuf::from(result.to_string()),
    }))
}

pub fn restore(item: &Recycled) -> io::Result<()> {
    renamore::rename_exclusive(&item.trashed, &item.original)
}

pub fn copy_file(
    source: &Path,
    target: &Path,
    cancelled: &AtomicBool,
    bytes: &AtomicU64,
) -> io::Result<()> {
    let mut input = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(source)?;
    let mut output = fs::File::create_new(target)?;
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        output.write_all(&buffer[..count])?;
        bytes.fetch_add(count as u64, Ordering::Relaxed);
    }
    output.sync_all()?;
    copy_folder_metadata(source, target)
}

pub fn copy_folder_metadata(source: &Path, target: &Path) -> io::Result<()> {
    let source = CString::new(source.as_os_str().as_bytes())?;
    let target = CString::new(target.as_os_str().as_bytes())?;
    // Darwin copies permissions, timestamps, ACLs and extended attributes without
    // opening link targets. Both C strings outlive the call.
    let result = unsafe {
        libc::copyfile(
            source.as_ptr(),
            target.as_ptr(),
            std::ptr::null_mut(),
            libc::COPYFILE_METADATA | libc::COPYFILE_NOFOLLOW,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

// Finder publishes file URLs with copy semantics. A cut is specific to Folio
// and is valid only while the same generation of the pasteboard is current.
static CUT_GENERATION: AtomicIsize = AtomicIsize::new(-1);

fn write_files_to(pasteboard: &NSPasteboard, paths: &[PathBuf], cut: bool) -> io::Result<()> {
    let urls = paths
        .iter()
        .map(|path| {
            super::checked_text(path).map(|name| NSURL::fileURLWithPath(&NSString::from_str(name)))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let writers: Vec<_> = urls
        .iter()
        .map(|url| ProtocolObject::<dyn NSPasteboardWriting>::from_ref(&**url))
        .collect();
    pasteboard.clearContents();
    if !pasteboard.writeObjects(&NSArray::from_slice(&writers)) {
        return Err(io::Error::other(
            "Could not write file URLs to the pasteboard",
        ));
    }
    CUT_GENERATION.store(
        if cut { pasteboard.changeCount() } else { -1 },
        Ordering::Relaxed,
    );
    Ok(())
}

fn read_files_from(pasteboard: &NSPasteboard) -> io::Result<(Vec<PathBuf>, bool)> {
    let generation = pasteboard.changeCount();
    let mut paths = Vec::new();
    if let Some(items) = pasteboard.pasteboardItems() {
        for item in items.iter() {
            if let Some(url) = item
                .stringForType(&NSString::from_str("public.file-url"))
                .and_then(|value| NSURL::URLWithString(&value))
                && url.isFileURL()
                && let Some(path) = url.path()
            {
                paths.push(PathBuf::from(path.to_string()));
            }
        }
    }
    if pasteboard.changeCount() != generation {
        return Err(io::Error::other("Pasteboard changed during paste"));
    }
    Ok((paths, CUT_GENERATION.load(Ordering::Relaxed) == generation))
}

pub fn write_files(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    let pasteboard = NSPasteboard::generalPasteboard();
    write_files_to(&pasteboard, paths, cut)
}

pub fn read_files() -> io::Result<(Vec<PathBuf>, bool)> {
    let pasteboard = NSPasteboard::generalPasteboard();
    read_files_from(&pasteboard)
}

pub fn eject(mount: &Path) -> io::Result<()> {
    let output = Command::new("/usr/sbin/diskutil")
        .arg("eject")
        .arg(mount)
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }
}

pub fn pdf_page(path: &Path) -> io::Result<Vec<u8>> {
    let output = tempfile::tempdir()?;
    let status = Command::new("/usr/bin/qlmanage")
        .args(["-t", "-s", "1024", "-o"])
        .arg(output.path())
        .arg(path)
        .output()?;
    if !status.status.success() {
        return Err(io::Error::other("Quick Look could not render this PDF"));
    }
    let rendered = fs::read_dir(output.path())?
        .next()
        .ok_or_else(|| io::Error::other("No PDF thumbnail"))??;
    fs::read(rendered.path())
}

pub fn icon(path: &Path, _folder: bool) -> io::Result<(u32, u32, Vec<u8>)> {
    let metadata = fs::symlink_metadata(path)?;
    if super::is_placeholder(path, &metadata) || super::is_redirect(&metadata) {
        return Err(io::Error::other(
            "Use a generic icon for links and online-only items",
        ));
    }
    let icon =
        NSWorkspace::sharedWorkspace().iconForFile(&NSString::from_str(super::checked_text(path)?));
    let data = icon
        .TIFFRepresentation()
        .ok_or_else(|| io::Error::other("No Finder icon"))?;
    let image = image::load_from_memory(&data.to_vec())
        .map_err(io::Error::other)?
        .thumbnail(64, 64)
        .to_rgba8();
    Ok((image.width(), image.height(), image.into_raw()))
}

pub fn accent_rgb() -> Option<u32> {
    use objc2_app_kit::{NSColor, NSColorSpace};
    let color =
        NSColor::controlAccentColor().colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    let component = |value: f64| (value.clamp(0., 1.) * 255.).round() as u32;
    Some(
        component(color.redComponent()) << 16
            | component(color.greenComponent()) << 8
            | component(color.blueComponent()),
    )
}

pub fn quick_look_thumbnail(path: &Path, edge: u32) -> io::Result<Vec<u8>> {
    // Quick Look reads the file, which would make a cloud provider download it.
    if super::is_placeholder(path, &fs::symlink_metadata(path)?) {
        return Err(io::Error::other(
            "This item is stored online only. Folio does not download files for thumbnails.",
        ));
    }
    let output = tempfile::tempdir()?;
    let size = edge.clamp(64, 2048).to_string();
    let status = Command::new("/usr/bin/qlmanage")
        .args(["-t", "-s", &size, "-o"])
        .arg(output.path())
        .arg(path)
        .output()?;
    if !status.status.success() {
        return Err(io::Error::other("Quick Look could not render this file"));
    }
    let rendered = fs::read_dir(output.path())?
        .next()
        .ok_or_else(|| io::Error::other("No Quick Look thumbnail"))??;
    fs::read(rendered.path())
}

pub(crate) fn inspect_platform_link(path: &Path, meta: &fs::Metadata) -> Option<super::LinkInfo> {
    if !meta.is_file() || meta.len() < 16 || meta.len() > 4 * 1024 * 1024 {
        return None;
    }
    let mut header = [0u8; 12];
    let mut file = fs::File::open(path).ok()?;
    file.read_exact(&mut header).ok()?;
    if &header[..4] != b"book" {
        return None;
    }
    let url = NSURL::fileURLWithPath(&NSString::from_str(super::checked_text(path).ok()?));
    let resolved = NSURL::URLByResolvingAliasFileAtURL_options_error(
        &url,
        objc2_foundation::NSURLBookmarkResolutionOptions::empty(),
    )
    .ok()
    .and_then(|u| u.path())
    .map(|p| PathBuf::from(p.to_string()));
    let broken = resolved.as_ref().is_none_or(|target| !target.exists());
    Some(super::LinkInfo {
        kind: super::LinkKind::MacAlias,
        target: resolved,
        broken,
    })
}

/// Create a native macOS Finder alias at `link_path` pointing to `target`.
pub fn create_platform_link(target: &Path, link_path: &Path) -> io::Result<()> {
    let target_url = NSURL::fileURLWithPath(&NSString::from_str(super::checked_text(target)?));
    let bookmark = target_url
        .bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
            objc2_foundation::NSURLBookmarkCreationOptions::SuitableForBookmarkFile,
            None,
            None,
        )
        .map_err(|err| io::Error::other(err.to_string()))?;
    let link_url = NSURL::fileURLWithPath(&NSString::from_str(super::checked_text(link_path)?));
    NSURL::writeBookmarkData_toURL_options_error(&bookmark, &link_url, 0)
        .map_err(|err| io::Error::other(err.to_string()))
}

pub fn set_hidden_attribute(path: &Path, hidden: bool) -> io::Result<()> {
    let flag = if hidden { "hidden" } else { "nohidden" };
    // `-h` changes a symbolic link itself, never the item it points to. The
    // flag name comes first, so `chflags` cannot read the path as an option.
    let mut command = Command::new("/usr/bin/chflags");
    command.arg("-h").arg(flag).arg(path);
    let outcome = tool::run_tool(command, FLAGS_TIMEOUT)?;
    if outcome.success {
        Ok(())
    } else {
        Err(io::Error::other(outcome.diagnostics.trim().to_owned()))
    }
}

pub(crate) fn platform_metadata(path: &Path) -> Vec<(String, String)> {
    inspect::metadata_rows(path)
}

pub fn default_application_for(path: &Path) -> Option<PathBuf> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(super::checked_text(path).ok()?));
    NSWorkspace::sharedWorkspace()
        .URLForApplicationToOpenURL(&url)?
        .path()
        .map(|p| PathBuf::from(p.to_string()))
}

/// Open `path` as a double-click in Finder does: an application bundle
/// launches, a document package opens in its application and a file opens in
/// its default application. Call on a worker thread.
pub fn open_default(path: &Path) -> io::Result<()> {
    fs::symlink_metadata(path)?;
    tool::run_open(
        &[tool::operand(path).as_os_str()],
        "Could not open the item with its default application",
    )
}

pub fn open_with(path: &Path, app: &Path) -> io::Result<()> {
    fs::symlink_metadata(path)?;
    tool::run_open(
        &[
            OsStr::new("-a"),
            tool::operand(app).as_os_str(),
            tool::operand(path).as_os_str(),
        ],
        &format!("Could not open the item with {}", app.display()),
    )
}

/// Show `path` selected in a Finder window. A package is selected, not opened.
pub fn reveal_in_system(path: &Path) -> io::Result<()> {
    fs::symlink_metadata(path)?;
    tool::run_open(
        &[OsStr::new("-R"), tool::operand(path).as_os_str()],
        "Could not reveal the item in Finder",
    )
}

/// Applications that Launch Services offers for `path`, the default first.
pub fn list_open_with_apps(path: &Path) -> Vec<super::OpenWithApp> {
    let Ok(text) = super::checked_text(path) else {
        return Vec::new();
    };
    let url = NSURL::fileURLWithPath(&NSString::from_str(text));
    let mut apps: Vec<_> = NSWorkspace::sharedWorkspace()
        .URLsForApplicationsToOpenURL(&url)
        .iter()
        .filter_map(|application| application.path())
        .map(|application| PathBuf::from(application.to_string()))
        .filter_map(|application| {
            let name = application.file_stem()?.to_string_lossy().into_owned();
            Some(super::OpenWithApp {
                name,
                path: application,
            })
        })
        .collect();
    let default_program = default_application_for(path);
    // `false` sorts first, which puts the default application on top.
    apps.sort_by_key(|app| {
        (
            Some(&app.path) != default_program.as_ref(),
            app.name.to_lowercase(),
        )
    });
    apps.dedup_by(|later, earlier| later.path == earlier.path);
    apps.truncate(24);
    apps
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn symlink_and_macos_alias_creation_and_inspection() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("target.txt");
        fs::write(&target, b"hello").unwrap();

        let sym = dir.path().join("sym.txt");
        crate::create_symlink(&target, &sym).unwrap();
        let info = crate::inspect_link(&sym).unwrap();
        assert_eq!(info.kind, crate::LinkKind::Symlink);
        assert_eq!(info.target.as_deref(), Some(target.as_path()));
        assert!(!info.broken);

        let alias = dir.path().join("target.alias");
        create_platform_link(&target, &alias).unwrap();
        let alias_info = crate::inspect_link(&alias).unwrap();
        assert_eq!(alias_info.kind, crate::LinkKind::MacAlias);
        assert!(!alias_info.broken);
    }

    #[test]
    fn attributes_and_unix_mode_edit_round_trip() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("script.sh");
        fs::write(&file, b"#!/bin/sh\n").unwrap();

        crate::set_unix_mode(&file, 0o755).unwrap();
        let attrs = crate::read_attributes(&file).unwrap();
        assert_eq!(attrs.unix_mode.map(|m| m & 0o777), Some(0o755));

        crate::set_readonly(&file, true).unwrap();
        assert!(crate::read_attributes(&file).unwrap().readonly);
        crate::set_readonly(&file, false).unwrap();
        assert!(!crate::read_attributes(&file).unwrap().readonly);
    }

    #[test]
    fn private_pasteboard_round_trips_unicode_files_and_cut_state() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("Łódź 2026.txt");
        let folder = dir.path().join("Sample folder");
        fs::write(&file, b"fixture").unwrap();
        fs::create_dir(&folder).unwrap();
        let paths = vec![file, folder];

        let pasteboard = NSPasteboard::pasteboardWithUniqueName();
        for cut in [false, true] {
            write_files_to(&pasteboard, &paths, cut).unwrap();
            let (received, received_cut) = read_files_from(&pasteboard).unwrap();
            assert_eq!(received_cut, cut);
            assert_eq!(received.len(), paths.len());
            for (orig, got) in paths.iter().zip(received) {
                assert_eq!(
                    fs::canonicalize(orig).unwrap(),
                    fs::canonicalize(got).unwrap()
                );
            }
        }
    }

    #[test]
    fn default_application_resolves_for_text_file_and_folder() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("note.txt");
        fs::write(&file, b"hello").unwrap();
        assert!(default_application_for(&file).is_some());
        assert!(default_application_for(dir.path()).is_some());
    }

    #[test]
    #[ignore = "Mounts and ejects a temporary macOS disk image via hdiutil"]
    fn eject_unmounts_real_macos_disk_image() {
        let dir = tempdir().unwrap();
        let dmg = dir.path().join("folio-test.dmg");
        let mount_dir = dir.path().join("mount");
        fs::create_dir(&mount_dir).unwrap();

        let create = Command::new("/usr/bin/hdiutil")
            .args([
                "create",
                "-size",
                "2m",
                "-fs",
                "HFS+",
                "-volname",
                "FolioTest",
            ])
            .arg(&dmg)
            .output()
            .unwrap();
        assert!(
            create.status.success(),
            "hdiutil create failed: {}",
            String::from_utf8_lossy(&create.stderr)
        );

        let attach = Command::new("/usr/bin/hdiutil")
            .args(["attach", "-nobrowse", "-mountpoint"])
            .arg(&mount_dir)
            .arg(&dmg)
            .output()
            .unwrap();
        assert!(
            attach.status.success(),
            "hdiutil attach failed: {}",
            String::from_utf8_lossy(&attach.stderr)
        );

        // Verify the volume is mounted and readable, then eject via folio_platform::eject.
        let marker = mount_dir.join("probe.txt");
        fs::write(&marker, b"ok").unwrap();
        assert!(marker.exists());

        eject(&mount_dir).unwrap();
        assert!(!marker.exists());
    }
}
