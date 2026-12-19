use std::{
    ffi::c_void,
    fs, io,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};

use windows_sys::Win32::Storage::FileSystem::{
    COPY_FILE_COPY_SYMLINK, COPY_FILE_FAIL_IF_EXISTS, CopyFileExW, PROGRESS_CANCEL,
    PROGRESS_CONTINUE,
};

mod associations;
mod cloud;
mod com;
mod drag;
mod native_search;
mod network;
mod shell_actions;
mod shell_menu;
mod shell_share;
mod shell_thread;
mod thumbnails;
pub use associations::{default_application_for, list_open_with_apps};
pub(crate) use cloud::classify_cloud_code;
pub use cloud::{
    cloud_free_space, cloud_keep_on_device, cloud_start_download, cloud_state, sync_roots,
};
pub use drag::{prepare_drag, start_drag};
pub use native_search::{native_coverage, native_search};
pub(crate) use network::classify_network_code;
pub use network::{
    connect_share, disconnect_share, discover_servers, is_network_path, list_shares,
};
pub(crate) use shell_actions::{
    platform_action_available, platform_item_action, platform_place, platform_terminal,
};

pub type Recycled = trash::TrashItem;

/// Direct Win32 calls do not apply the standard library's extended path
/// conversion. Preserve the final component, including links, without resolving
/// it through the filesystem or converting a native name to UTF-8.
pub fn extended_path(path: &Path) -> io::Result<std::borrow::Cow<'_, Path>> {
    use std::{
        borrow::Cow,
        ffi::OsString,
        path::{Component, Prefix},
    };
    if path.as_os_str().len() < 260 {
        return Ok(Cow::Borrowed(path));
    }
    let absolute = std::path::absolute(path)?;
    let mut parts = absolute.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let mut result = match prefix.kind() {
        Prefix::Disk(_) => {
            let mut drive = OsString::from(r"\\?\");
            drive.push(prefix.as_os_str());
            drive.push(r"\");
            PathBuf::from(drive)
        }
        Prefix::UNC(server, share) => {
            let mut network = OsString::from(r"\\?\UNC\");
            network.push(server);
            network.push(r"\");
            network.push(share);
            PathBuf::from(network)
        }
        Prefix::VerbatimDisk(_) | Prefix::VerbatimUNC(..) => return Ok(Cow::Owned(absolute)),
        _ => return Err(io::ErrorKind::InvalidInput.into()),
    };
    for component in parts {
        match component {
            Component::Normal(name) => result.push(name),
            Component::RootDir => {}
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        }
    }
    Ok(Cow::Owned(result))
}

pub fn recycle(path: &Path) -> io::Result<Option<Recycled>> {
    // Identify this exact deletion even if earlier items have the same name.
    let previous: std::collections::HashSet<_> = trash::os_limited::list()
        .map_err(io::Error::other)?
        .into_iter()
        .filter(|item| item.original_path() == path)
        .map(|item| item.id)
        .collect();
    trash::delete(path).map_err(io::Error::other)?;
    let Ok(items) = trash::os_limited::list() else {
        return Ok(None);
    };
    let mut matching = items
        .into_iter()
        .filter(|item| item.original_path() == path && !previous.contains(&item.id));
    let first = matching.next();
    Ok(if matching.next().is_none() {
        first
    } else {
        None
    })
}

pub fn restore(item: &Recycled) -> io::Result<()> {
    trash::os_limited::restore_all([item.clone()]).map_err(io::Error::other)
}

struct CopyProgress<'a> {
    cancelled: &'a AtomicBool,
    bytes: &'a AtomicU64,
    initial: u64,
}

unsafe extern "system" fn progress(
    _: i64,
    transferred: i64,
    _: i64,
    _: i64,
    _: u32,
    _: u32,
    _: *mut c_void,
    _: *mut c_void,
    data: *const c_void,
) -> u32 {
    // CopyFileExW invokes this callback only during the synchronous call below.
    let state = unsafe { &*data.cast::<CopyProgress>() };
    state.bytes.store(
        state.initial.saturating_add(transferred as u64),
        Ordering::Relaxed,
    );
    if state.cancelled.load(Ordering::Relaxed) {
        PROGRESS_CANCEL
    } else {
        PROGRESS_CONTINUE
    }
}

fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let mut text: Vec<_> = path.as_os_str().encode_wide().collect();
    if text.contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    text.push(0);
    Ok(text)
}

pub fn copy_file(
    source: &Path,
    target: &Path,
    cancelled: &AtomicBool,
    bytes: &AtomicU64,
) -> io::Result<()> {
    let source = wide(&extended_path(source)?)?;
    let target = wide(&extended_path(target)?)?;
    let state = CopyProgress {
        cancelled,
        bytes,
        initial: bytes.load(Ordering::Relaxed),
    };
    // Preserve native streams and attributes. Both buffers are terminated and
    // all callback data lives until CopyFileExW returns.
    let copied = unsafe {
        CopyFileExW(
            source.as_ptr(),
            target.as_ptr(),
            Some(progress),
            std::ptr::from_ref(&state).cast(),
            std::ptr::null_mut(),
            COPY_FILE_FAIL_IF_EXISTS | COPY_FILE_COPY_SYMLINK,
        )
    };
    if copied == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn copy_folder_metadata(source: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
    };
    let meta = fs::symlink_metadata(source)?;
    let handle = fs::OpenOptions::new()
        .access_mode(FILE_WRITE_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(target)?;
    handle.set_times(
        fs::FileTimes::new()
            .set_modified(meta.modified()?)
            .set_accessed(meta.accessed()?),
    )?;
    fs::set_permissions(target, meta.permissions())
}

fn effect_format() -> io::Result<u32> {
    clipboard_win::register_format("Preferred DropEffect")
        .map(|id| id.get())
        .ok_or_else(|| io::Error::other("Cannot register the file transfer format"))
}

pub fn write_files(paths: &[PathBuf], cut: bool) -> io::Result<()> {
    use clipboard_win::{Clipboard, raw};
    let effect = effect_format()?;
    let paths = paths
        .iter()
        .map(|p| super::checked_text(p))
        .collect::<io::Result<Vec<_>>>()?;
    let _clipboard = Clipboard::new_attempts(10).map_err(io::Error::other)?;
    clipboard_win::empty().map_err(io::Error::other)?;
    raw::set_file_list(&paths).map_err(io::Error::other)?;
    let operation = if cut { 2u32 } else { 1u32 };
    raw::set_without_clear(effect, &operation.to_le_bytes()).map_err(io::Error::other)
}

pub fn read_files() -> io::Result<(Vec<PathBuf>, bool)> {
    use clipboard_win::{Clipboard, raw};
    let _clipboard = Clipboard::new_attempts(10).map_err(io::Error::other)?;
    let mut files = vec![];
    raw::get_file_list_path(&mut files).map_err(io::Error::other)?;
    let mut effect = vec![];
    let cut = raw::get_vec(effect_format()?, &mut effect).is_ok()
        && effect.starts_with(&2u32.to_le_bytes());
    Ok((files, cut))
}

pub fn eject(mount: &Path) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    let drive = super::checked_text(mount)?.trim_end_matches('\\');
    if drive.len() != 2 || !drive.as_bytes()[0].is_ascii_alphabetic() || !drive.ends_with(':') {
        return Err(io::Error::other("Use Windows to eject this volume"));
    }
    let system = std::env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::other("Windows directory unavailable"))?;
    let result = Command::new(PathBuf::from(system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"))
        .creation_flags(0x08000000).env("FOLIO_EJECT_DRIVE",drive)
        .args(["-NoProfile","-NonInteractive","-Command",
            "$ErrorActionPreference='Stop'; (New-Object -ComObject Shell.Application).NameSpace(17).ParseName($env:FOLIO_EJECT_DRIVE).InvokeVerb('Eject')"])
        .status()?;
    if result.success() {
        Ok(())
    } else {
        Err(io::Error::other("Windows could not request safe ejection"))
    }
}

pub fn pdf_page(path: &Path) -> io::Result<Vec<u8>> {
    use ::windows::{
        Data::Pdf::{PdfDocument, PdfPageRenderOptions},
        Storage::{
            StorageFile,
            Streams::{Buffer, DataReader, InMemoryRandomAccessStream, InputStreamOptions},
        },
        core::HSTRING,
    };
    let render = || -> ::windows::core::Result<Vec<u8>> {
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path.as_os_str()))?.join()?;
        let document = PdfDocument::LoadFromFileAsync(&file)?.join()?;
        let page = document.GetPage(0)?;
        let size = page.Size()?;
        let scale = 1024.0 / size.Width.max(size.Height).max(1.0);
        let options = PdfPageRenderOptions::new()?;
        options.SetDestinationWidth((size.Width * scale).max(1.0) as u32)?;
        options.SetDestinationHeight((size.Height * scale).max(1.0) as u32)?;
        let stream = InMemoryRandomAccessStream::new()?;
        page.RenderWithOptionsToStreamAsync(&stream, &options)?
            .join()?;
        let count = stream.Size()?.min(8 * 1024 * 1024) as u32;
        let input = stream.GetInputStreamAt(0)?;
        let buffer = input
            .ReadAsync(&Buffer::Create(count)?, count, InputStreamOptions::None)?
            .join()?;
        let mut bytes = vec![0; buffer.Length()? as usize];
        DataReader::FromBuffer(&buffer)?.ReadBytes(&mut bytes)?;
        Ok(bytes)
    };
    render().map_err(io::Error::other)
}

/// Ask the Shell for a type icon only. Looking up the file itself could launch
/// a thumbnail handler or cause a cloud provider to download the contents.
pub fn icon(path: &Path, folder: bool) -> io::Result<(u32, u32, Vec<u8>)> {
    use windows_sys::Win32::{
        Graphics::Gdi::*,
        Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL},
        UI::{
            Shell::*,
            WindowsAndMessaging::{DI_NORMAL, DestroyIcon, DrawIconEx},
        },
    };
    const EDGE: usize = 32;
    let path = wide(path)?;
    let attributes = if folder {
        FILE_ATTRIBUTE_DIRECTORY
    } else {
        FILE_ATTRIBUTE_NORMAL
    };
    let mut info = SHFILEINFOW::default();
    let mut bitmap = BITMAPINFO::default();
    bitmap.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    bitmap.bmiHeader.biWidth = EDGE as i32;
    bitmap.bmiHeader.biHeight = -(EDGE as i32);
    bitmap.bmiHeader.biPlanes = 1;
    bitmap.bmiHeader.biBitCount = 32;
    let mut pixels = std::ptr::null_mut();
    let mut bytes = vec![0u8; EDGE * EDGE * 4];
    // The DIB is exactly EDGE² BGRA pixels. Restore the selected bitmap before
    // deleting the temporary GDI objects and release the owned Shell icon.
    let drawn = unsafe {
        if SHGetFileInfoW(
            path.as_ptr(),
            attributes,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_USEFILEATTRIBUTES | SHGFI_LARGEICON,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        let image = CreateDIBSection(
            dc,
            &bitmap,
            DIB_RGB_COLORS,
            &mut pixels,
            std::ptr::null_mut(),
            0,
        );
        let mut drawn = false;
        if !dc.is_null() && !image.is_null() && !pixels.is_null() {
            let previous = SelectObject(dc, image);
            std::ptr::write_bytes(pixels.cast::<u8>(), 0, bytes.len());
            drawn = DrawIconEx(
                dc,
                0,
                0,
                info.hIcon,
                EDGE as i32,
                EDGE as i32,
                0,
                std::ptr::null_mut(),
                DI_NORMAL,
            ) != 0;
            GdiFlush();
            std::ptr::copy_nonoverlapping(pixels.cast::<u8>(), bytes.as_mut_ptr(), bytes.len());
            SelectObject(dc, previous);
        }
        if !image.is_null() {
            DeleteObject(image);
        }
        if !dc.is_null() {
            DeleteDC(dc);
        }
        DestroyIcon(info.hIcon);
        drawn
    };
    if !drawn {
        return Err(io::Error::other("No Shell icon"));
    }
    for pixel in bytes.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok((EDGE as u32, EDGE as u32, bytes))
}

pub fn accent_rgb() -> Option<u32> {
    let (mut color, mut opaque) = (0, 0);
    // DWM writes the ARGB value and the opacity flag to these two outputs.
    let result = unsafe {
        windows_sys::Win32::Graphics::Dwm::DwmGetColorizationColor(&mut color, &mut opaque)
    };
    (result >= 0).then_some(color & 0x00ff_ffff)
}

/// A picture of the file from the Shell's thumbnail providers, as encoded image
/// bytes. PDFs are rendered by Windows' own PDF renderer instead, which gives
/// a sharper first page than the Shell thumbnail.
pub fn quick_look_thumbnail(path: &Path, edge: u32) -> io::Result<Vec<u8>> {
    if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
    {
        return pdf_page(path);
    }
    thumbnails::shell_thumbnail(path, edge)
}

pub(crate) fn inspect_platform_link(path: &Path, meta: &fs::Metadata) -> Option<super::LinkInfo> {
    if !meta.is_file()
        || !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
    {
        return None;
    }
    use std::os::windows::process::CommandExt;
    let system = std::env::var_os("SystemRoot")?;
    let output = Command::new(
        PathBuf::from(system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    )
    .creation_flags(0x08000000)
    .env("FOLIO_LNK_PATH", path)
    .args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "(New-Object -ComObject WScript.Shell).CreateShortcut($env:FOLIO_LNK_PATH).TargetPath",
    ])
    .output()
    .ok()?;
    let target_str = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    let target = (!target_str.is_empty()).then(|| PathBuf::from(target_str));
    let broken = target.as_ref().is_none_or(|t| !t.exists());
    Some(super::LinkInfo {
        kind: super::LinkKind::WindowsShortcut,
        target,
        broken,
    })
}

/// Create a Windows `.lnk` shortcut at `link_path` pointing to `target`.
pub fn create_platform_link(target: &Path, link_path: &Path) -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    let system = std::env::var_os("SystemRoot")
        .ok_or_else(|| io::Error::other("Windows directory unavailable"))?;
    let status = Command::new(
        PathBuf::from(system).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
    )
    .creation_flags(0x08000000)
    .env("FOLIO_LNK_TARGET", target)
    .env("FOLIO_LNK_PATH", link_path)
    .args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        "$s=(New-Object -ComObject WScript.Shell).CreateShortcut($env:FOLIO_LNK_PATH);$s.TargetPath=$env:FOLIO_LNK_TARGET;$s.Save()",
    ])
    .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other("Could not create Windows shortcut"))
    }
}

pub fn set_hidden_attribute(path: &Path, hidden: bool) -> io::Result<()> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};
    let meta = fs::symlink_metadata(path)?;
    let mut attrs = meta.file_attributes();
    if hidden {
        attrs |= FILE_ATTRIBUTE_HIDDEN;
    } else {
        attrs &= !FILE_ATTRIBUTE_HIDDEN;
    }
    let wide_path = wide(&extended_path(path)?)?;
    let ok = unsafe { SetFileAttributesW(wide_path.as_ptr(), attrs) };
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub(crate) fn platform_metadata(path: &Path) -> Vec<(String, String)> {
    use std::os::windows::fs::MetadataExt;
    let mut rows = Vec::new();
    if let Ok(meta) = fs::symlink_metadata(path) {
        let attrs = meta.file_attributes();
        let mut flags = Vec::new();
        if attrs & 0x1 != 0 {
            flags.push("Read-only");
        }
        if attrs & 0x2 != 0 {
            flags.push("Hidden");
        }
        if attrs & 0x4 != 0 {
            flags.push("System");
        }
        if attrs & 0x20 != 0 {
            flags.push("Archive");
        }
        if attrs & 0x400 != 0 {
            flags.push("Reparse point");
        }
        rows.push((
            "Windows attributes".into(),
            if flags.is_empty() {
                format!("0x{attrs:X}")
            } else {
                format!("{} (0x{attrs:X})", flags.join(", "))
            },
        ));
    }
    rows
}

/// Open `path` with the application that Windows associates with it. This goes
/// through the Shell instead of `cmd /C start`, which would run characters such
/// as `&` in a file name as commands.
pub fn open_default(path: &Path) -> io::Result<()> {
    shell_actions::open_with_shell(path.as_os_str())
}

pub fn open_with(path: &Path, app: &Path) -> io::Result<()> {
    Command::new(app).arg(path).spawn()?;
    Ok(())
}

pub fn reveal_in_system(path: &Path) -> io::Result<()> {
    let mut arg = std::ffi::OsString::from("/select,");
    arg.push(path);
    Command::new("explorer.exe").arg(arg).spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_a_missing_item_fails_instead_of_running_a_shell_command() {
        // The `&` would end a `cmd /C start` command and run what follows.
        let folder = tempfile::tempdir().unwrap();
        let missing = folder.path().join("notes&echo-injected.txt");
        assert!(open_default(&missing).is_err());
    }
}
