use objc2::runtime::ProtocolObject;
use objc2_app_kit::{NSPasteboard, NSPasteboardWriting, NSWorkspace};
use objc2_foundation::{NSArray, NSFileManager, NSString, NSURL};
use std::{
    ffi::CString,
    fs,
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering},
};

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

pub fn write_files(paths: &[PathBuf], cut: bool) -> io::Result<()> {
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
    let pasteboard = NSPasteboard::generalPasteboard();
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

pub fn read_files() -> io::Result<(Vec<PathBuf>, bool)> {
    let pasteboard = NSPasteboard::generalPasteboard();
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
