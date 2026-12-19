//! The Windows Shell context menu for one item, including commands that other
//! applications add through shell extensions.
//!
//! Windows 11 shows a reduced menu first and puts the remaining commands behind
//! "Show more options". The reduced menu is built from packaged extensions that
//! only Explorer can host, so this shows the complete classic menu instead.

use std::{io, path::Path, sync::Once};

use ::windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT},
            Shell::{
                CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFO,
                CMINVOKECOMMANDINFOEX, Common::ITEMIDLIST, IContextMenu, IContextMenu2,
                IContextMenu3, IShellFolder, SHBindToParent, SHParseDisplayName,
            },
            WindowsAndMessaging::*,
        },
    },
    core::{Interface, PCSTR, PCWSTR, PSTR, w},
};

use super::com::ComApartment;

/// Command identifiers handed to the Shell. The Shell offsets its own
/// identifiers from the first one and never goes past the last one.
const FIRST_COMMAND: u32 = 1;
const LAST_COMMAND: u32 = 0x7FFF;
const GET_VERB_UNICODE: u32 = 0x0004;
/// The invoke structure carries Unicode strings (`CMIC_MASK_UNICODE`).
const INVOKE_UNICODE: u32 = 0x0000_4000;
const WINDOW_CLASS: PCWSTR = w!("FolioContextMenuOwner");

/// Commands that change the folder behind Folio's back or need an Explorer
/// window to show their result. Folio offers these itself.
const FOLIO_OWNED_VERBS: [&str; 4] = ["delete", "rename", "paste", "pastelink"];

/// Show the context menu for `path` at the mouse pointer and run the chosen
/// command. Returns when the menu closes, so call it on a worker thread.
pub(super) fn show_context_menu(path: &Path) -> io::Result<()> {
    let path = path.to_owned();
    // A fresh thread guarantees a single-threaded apartment and a message queue
    // for the menu, whatever model the calling worker uses.
    std::thread::Builder::new()
        .name("folio-context-menu".into())
        .spawn(move || run_menu(&path))?
        .join()
        .map_err(|_| io::Error::other("The system context menu stopped unexpectedly"))?
}

fn run_menu(path: &Path) -> io::Result<()> {
    let _apartment = ComApartment::enter();
    let owner = OwnerWindow::create()?;
    let item = ItemIdList::parse(path)?;

    let (folder, child) = item.parent_folder()?;
    // The menu object only borrows `child`, which `item` keeps alive.
    let menu: IContextMenu =
        unsafe { folder.GetUIObjectOf(owner.handle, &[child], None) }.map_err(io::Error::other)?;

    let popup = PopupMenu::create()?;
    let mut flags = CMF_NORMAL;
    // Shift reveals the extended commands, as in Explorer.
    if unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0 {
        flags |= CMF_EXTENDEDVERBS;
    }
    unsafe { menu.QueryContextMenu(popup.handle, 0, FIRST_COMMAND, LAST_COMMAND, flags) }
        .ok()
        .map_err(io::Error::other)?;
    remove_folio_owned_commands(&menu, popup.handle);

    // Owner-drawn and dynamic submenus, such as Send to, rely on the owner
    // window forwarding menu messages to these interfaces.
    owner.forward_menu_messages_to(
        menu.cast::<IContextMenu2>().ok(),
        menu.cast::<IContextMenu3>().ok(),
    );

    let mut pointer = POINT::default();
    unsafe { GetCursorPos(&mut pointer) }.map_err(io::Error::other)?;
    // The menu closes when the user clicks elsewhere only if its owner is the
    // foreground window.
    unsafe {
        let _ = SetForegroundWindow(owner.handle);
    }
    let chosen = unsafe {
        TrackPopupMenuEx(
            popup.handle,
            (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
            pointer.x,
            pointer.y,
            owner.handle,
            None,
        )
    }
    .0 as u32;
    // Documented workaround so the menu does not reopen on the next click.
    unsafe {
        let _ = PostMessageW(Some(owner.handle), WM_NULL, WPARAM(0), LPARAM(0));
    }
    if chosen == 0 {
        return Ok(());
    }

    let verb_offset = (chosen - FIRST_COMMAND) as usize;
    let mut invoke = CMINVOKECOMMANDINFOEX {
        cbSize: size_of::<CMINVOKECOMMANDINFOEX>() as u32,
        fMask: INVOKE_UNICODE | CMIC_MASK_PTINVOKE,
        hwnd: owner.handle,
        // An identifier offset in place of a verb name, as the Shell expects.
        lpVerb: PCSTR(verb_offset as *const u8),
        lpVerbW: PCWSTR(verb_offset as *const u16),
        nShow: SW_SHOWNORMAL.0,
        ptInvoke: pointer,
        ..Default::default()
    };
    invoke.cbSize = size_of::<CMINVOKECOMMANDINFOEX>() as u32;
    // The structure is complete and outlives the call.
    unsafe { menu.InvokeCommand(std::ptr::from_ref(&invoke).cast::<CMINVOKECOMMANDINFO>()) }
        .map_err(io::Error::other)
}

/// Remove the commands in [`FOLIO_OWNED_VERBS`], then any separators left at
/// the ends or doubled up.
fn remove_folio_owned_commands(menu: &IContextMenu, popup: HMENU) {
    for position in (0..unsafe { GetMenuItemCount(Some(popup)) }.max(0) as u32).rev() {
        let Some(info) = menu_item(popup, position) else {
            continue;
        };
        let is_shell_command = (FIRST_COMMAND..=LAST_COMMAND).contains(&info.wID);
        if is_shell_command
            && info.hSubMenu.is_invalid()
            && command_verb(menu, info.wID - FIRST_COMMAND)
                .is_some_and(|verb| FOLIO_OWNED_VERBS.contains(&verb.to_ascii_lowercase().as_str()))
        {
            unsafe {
                let _ = DeleteMenu(popup, position, MF_BYPOSITION);
            }
        }
    }
    remove_stray_separators(popup);
}

fn remove_stray_separators(popup: HMENU) {
    let mut previous_was_separator = true;
    let mut position = 0;
    while let Some(info) = menu_item(popup, position) {
        let is_separator = info.fType.0 & MFT_SEPARATOR.0 != 0;
        if is_separator && previous_was_separator {
            unsafe {
                let _ = DeleteMenu(popup, position, MF_BYPOSITION);
            }
            continue;
        }
        previous_was_separator = is_separator;
        position += 1;
    }
    // A separator can no longer lead, so only a trailing one remains.
    let count = unsafe { GetMenuItemCount(Some(popup)) };
    if count > 0
        && menu_item(popup, count as u32 - 1)
            .is_some_and(|info| info.fType.0 & MFT_SEPARATOR.0 != 0)
    {
        unsafe {
            let _ = DeleteMenu(popup, count as u32 - 1, MF_BYPOSITION);
        }
    }
}

fn menu_item(popup: HMENU, position: u32) -> Option<MENUITEMINFOW> {
    let mut info = MENUITEMINFOW {
        cbSize: size_of::<MENUITEMINFOW>() as u32,
        fMask: MIIM_ID | MIIM_FTYPE | MIIM_SUBMENU,
        ..Default::default()
    };
    // `info` is initialized with its size and only receives fixed-size fields.
    unsafe { GetMenuItemInfoW(popup, position, true, &mut info) }
        .ok()
        .map(|()| info)
}

/// The language-neutral name of a command, when it has one.
fn command_verb(menu: &IContextMenu, offset: u32) -> Option<String> {
    let mut buffer = [0u16; 128];
    // The Shell writes at most `buffer.len()` UTF-16 units when asked for a
    // Unicode verb, despite the narrow pointer type.
    unsafe {
        menu.GetCommandString(
            offset as usize,
            GET_VERB_UNICODE,
            None,
            PSTR(buffer.as_mut_ptr().cast()),
            buffer.len() as u32,
        )
    }
    .ok()?;
    let length = buffer.iter().position(|&unit| unit == 0)?;
    String::from_utf16(&buffer[..length]).ok()
}

/// A Shell identifier list, the Shell's own name for one item.
struct ItemIdList(*mut ITEMIDLIST);

impl ItemIdList {
    fn parse(path: &Path) -> io::Result<Self> {
        let name = ::windows::core::HSTRING::from(path.as_os_str());
        let mut list = std::ptr::null_mut();
        // On success the Shell allocates the list, which `Drop` frees.
        unsafe { SHParseDisplayName(&name, None, &mut list, 0, None) }.map_err(io::Error::other)?;
        Ok(Self(list))
    }

    /// The folder holding the item and the item's identifier inside it. The
    /// returned identifier points into `self`.
    fn parent_folder(&self) -> io::Result<(IShellFolder, *const ITEMIDLIST)> {
        let mut child = std::ptr::null_mut();
        let folder = unsafe { SHBindToParent::<IShellFolder>(self.0, Some(&mut child)) }
            .map_err(io::Error::other)?;
        Ok((folder, child.cast_const()))
    }
}

impl Drop for ItemIdList {
    fn drop(&mut self) {
        // Allocated by the Shell with the COM task allocator.
        unsafe { ::windows::Win32::System::Com::CoTaskMemFree(Some(self.0.cast())) };
    }
}

struct PopupMenu {
    handle: HMENU,
}

impl PopupMenu {
    fn create() -> io::Result<Self> {
        let handle = unsafe { CreatePopupMenu() }.map_err(io::Error::other)?;
        Ok(Self { handle })
    }
}

impl Drop for PopupMenu {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyMenu(self.handle);
        }
    }
}

/// The interfaces that receive the menu messages of the owner window.
#[derive(Default)]
struct MenuMessageTargets {
    menu2: Option<IContextMenu2>,
    menu3: Option<IContextMenu3>,
}

/// An invisible window that owns the popup menu and passes menu messages to
/// the Shell extensions that draw their own items.
struct OwnerWindow {
    handle: HWND,
    targets: Box<MenuMessageTargets>,
}

impl OwnerWindow {
    fn create() -> io::Result<Self> {
        static REGISTER_CLASS: Once = Once::new();
        let instance = unsafe { GetModuleHandleW(None) }.map_err(io::Error::other)?;
        REGISTER_CLASS.call_once(|| {
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(owner_window_procedure),
                hInstance: instance.into(),
                lpszClassName: WINDOW_CLASS,
                ..Default::default()
            };
            // Registration fails only if the class exists, which is harmless.
            unsafe { RegisterClassExW(&class) };
        });
        let handle = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                WINDOW_CLASS,
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance.into()),
                None,
            )
        }
        .map_err(io::Error::other)?;
        Ok(Self {
            handle,
            targets: Box::default(),
        })
    }

    fn forward_menu_messages_to(&self, menu2: Option<IContextMenu2>, menu3: Option<IContextMenu3>) {
        let targets = std::ptr::from_ref::<MenuMessageTargets>(&self.targets).cast_mut();
        // The window procedure runs on this thread only while the menu is
        // tracked, after this assignment and before `self` is dropped.
        unsafe {
            (*targets).menu2 = menu2;
            (*targets).menu3 = menu3;
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, targets as isize);
        }
    }
}

impl Drop for OwnerWindow {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.handle);
        }
    }
}

unsafe extern "system" fn owner_window_procedure(
    window: HWND,
    message: u32,
    first: WPARAM,
    second: LPARAM,
) -> LRESULT {
    if matches!(
        message,
        WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR
    ) {
        // Set by `forward_menu_messages_to` and cleared before the box is freed.
        let targets =
            unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const MenuMessageTargets;
        if let Some(targets) = unsafe { targets.as_ref() } {
            let mut result = LRESULT(0);
            if let Some(menu3) = &targets.menu3 {
                if unsafe { menu3.HandleMenuMsg2(message, first, second, Some(&mut result)) }
                    .is_ok()
                {
                    return result;
                }
            } else if let Some(menu2) = &targets.menu2
                && unsafe { menu2.HandleMenuMsg(message, first, second) }.is_ok()
            {
                return LRESULT(0);
            }
        }
    }
    unsafe { DefWindowProcW(window, message, first, second) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu_layout(popup: HMENU) -> Vec<&'static str> {
        (0..unsafe { GetMenuItemCount(Some(popup)) }.max(0) as u32)
            .map(|position| {
                if menu_item(popup, position).unwrap().fType.0 & MFT_SEPARATOR.0 != 0 {
                    "-"
                } else {
                    "item"
                }
            })
            .collect()
    }

    fn build_menu(layout: &[&str]) -> PopupMenu {
        let popup = PopupMenu::create().unwrap();
        for (index, entry) in layout.iter().enumerate() {
            let (flags, id) = if *entry == "-" {
                (MF_SEPARATOR, 0)
            } else {
                (MF_STRING, index + 1)
            };
            unsafe { AppendMenuW(popup.handle, flags, id, w!("Command")) }.unwrap();
        }
        popup
    }

    #[test]
    fn stray_separators_are_removed_from_the_ends_and_between_groups() {
        let popup = build_menu(&["-", "item", "-", "-", "item", "-"]);
        remove_stray_separators(popup.handle);
        assert_eq!(menu_layout(popup.handle), ["item", "-", "item"]);
    }

    #[test]
    fn a_menu_of_only_separators_becomes_empty() {
        let popup = build_menu(&["-", "-"]);
        remove_stray_separators(popup.handle);
        assert!(menu_layout(popup.handle).is_empty());
    }

    #[test]
    fn the_shell_builds_a_menu_for_a_real_file() {
        let _apartment = ComApartment::enter();
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("report.txt");
        std::fs::write(&file, b"text").unwrap();
        let owner = OwnerWindow::create().unwrap();
        let item = ItemIdList::parse(&file).unwrap();
        let (parent, child) = item.parent_folder().unwrap();
        let menu: IContextMenu =
            unsafe { parent.GetUIObjectOf(owner.handle, &[child], None) }.unwrap();
        let popup = PopupMenu::create().unwrap();
        unsafe { menu.QueryContextMenu(popup.handle, 0, FIRST_COMMAND, LAST_COMMAND, CMF_NORMAL) }
            .ok()
            .unwrap();
        let before = unsafe { GetMenuItemCount(Some(popup.handle)) };
        assert!(before > 0, "Windows offers commands for a text file");

        remove_folio_owned_commands(&menu, popup.handle);

        for position in 0..unsafe { GetMenuItemCount(Some(popup.handle)) } as u32 {
            let info = menu_item(popup.handle, position).unwrap();
            if info.hSubMenu.is_invalid() && (FIRST_COMMAND..=LAST_COMMAND).contains(&info.wID) {
                let verb = command_verb(&menu, info.wID - FIRST_COMMAND).unwrap_or_default();
                assert!(
                    !FOLIO_OWNED_VERBS.contains(&verb.to_ascii_lowercase().as_str()),
                    "{verb} should have been removed"
                );
            }
        }
    }
}
