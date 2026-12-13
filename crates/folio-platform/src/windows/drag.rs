use std::{io, path::PathBuf};
use windows::{
    Win32::{
        System::{
            Com::IDataObject,
            Ole::{DROPEFFECT_COPY, OleInitialize, OleUninitialize},
        },
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, GetCapture, ReleaseCapture, VK_LBUTTON},
            Shell::{
                BHID_DataObject, Common::ITEMIDLIST, ILFree, SHCreateShellItemArrayFromIDLists,
                SHDoDragDrop, SHParseDisplayName,
            },
        },
    },
    core::PCWSTR,
};

pub struct ShellItems(Vec<*const ITEMIDLIST>);
// An absolute PIDL is an owned, immutable block of shell allocator memory,
// not a COM interface. Only the owning thread can read or release it.
unsafe impl Send for ShellItems {}
impl Drop for ShellItems {
    fn drop(&mut self) {
        for &item in &self.0 {
            // Every pointer came from one successful SHParseDisplayName call.
            unsafe { ILFree(Some(item)) };
        }
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // Balanced with the successful OleInitialize on this dedicated thread.
        unsafe { OleUninitialize() };
    }
}

/// Resolve paths on a worker. No interface pointer crosses apartments.
pub fn prepare_drag(paths: impl Iterator<Item = PathBuf>) -> io::Result<ShellItems> {
    unsafe { OleInitialize(None) }.map_err(io::Error::other)?;
    let _apartment = Apartment;
    let mut items = ShellItems(vec![]);
    for path in paths {
        let path = super::wide(&path)?;
        let mut item = std::ptr::null_mut();
        // The terminated UTF-16 buffer is valid for this synchronous lookup.
        unsafe { SHParseDisplayName(PCWSTR(path.as_ptr()), None, &mut item, 0, None) }
            .map_err(io::Error::other)?;
        items.0.push(item);
    }
    Ok(items)
}

fn data_object(items: &ShellItems) -> io::Result<IDataObject> {
    // The array borrows the PIDLs for construction and the returned data
    // object owns its Shell references until the end of the drag.
    unsafe {
        let array = SHCreateShellItemArrayFromIDLists(&items.0).map_err(io::Error::other)?;
        array
            .BindToHandler(None, &BHID_DataObject)
            .map_err(io::Error::other)
    }
}

/// OLE needs the window thread's mouse queue for drop and cancellation.
/// The caller runs outside the GPUI update borrow so OLE can pump messages.
pub fn start_drag(items: ShellItems) -> io::Result<()> {
    if items.0.is_empty() {
        return Ok(());
    }
    // Retain capture during path resolution. Losing it or releasing the
    // button cancels the gesture, even if the worker has already finished.
    unsafe {
        let owner = GetCapture();
        if owner.is_invalid() || GetAsyncKeyState(VK_LBUTTON.0.into()) >= 0 {
            return Ok(());
        }
        let data = data_object(&items)?;
        ReleaseCapture().map_err(io::Error::other)?;
        if GetAsyncKeyState(VK_LBUTTON.0.into()) < 0 {
            SHDoDragDrop(Some(owner), &data, None, DROPEFFECT_COPY).map_err(io::Error::other)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};

    #[test]
    fn shell_data_object_offers_file_drop_format() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("Łódź.txt");
        std::fs::write(&path, b"data").unwrap();
        let items = std::thread::spawn(move || prepare_drag([path].into_iter()))
            .join()
            .unwrap()
            .unwrap();
        // Inspect the data format only. Never start an interactive drag in a test.
        unsafe { OleInitialize(None) }.unwrap();
        let _apartment = Apartment;
        let data = data_object(&items).unwrap();
        const CF_HDROP: u16 = 15;
        let format = FORMATETC {
            cfFormat: CF_HDROP,
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
            ..Default::default()
        };
        // The format descriptor is valid for this synchronous query.
        unsafe { data.QueryGetData(&format) }.ok().unwrap();
    }
}
