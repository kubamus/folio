//! The macOS context menu and Share menu for one item.
//!
//! Menus belong to the main thread, so they are built and tracked there while
//! the calling worker thread waits. The choice then comes back to the worker,
//! which does the actual work off the main thread.

use std::{cell::Cell, io, path::Path};

use dispatch2::run_on_main;
use objc2::{
    DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, rc::Retained, sel,
};
use objc2_app_kit::{NSEvent, NSMenu, NSMenuItem, NSSharingServicePicker};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSString, NSURL};

use crate::{NativeAction, OpenWithApp};

const OPEN_TAG: isize = 1;
const QUICK_LOOK_TAG: isize = 2;
const GET_INFO_TAG: isize = 3;
const TERMINAL_TAG: isize = 4;
/// Open With applications are numbered from here, in list order.
const FIRST_APPLICATION_TAG: isize = 100;

define_class!(
    // SAFETY: NSObject has no subclassing requirements and this class does not
    // implement `Drop`.
    #[unsafe(super = NSObject)]
    #[thread_kind = MainThreadOnly]
    #[ivars = Cell<isize>]
    struct ChoiceTarget;

    // SAFETY: `NSObjectProtocol` has no safety requirements.
    unsafe impl NSObjectProtocol for ChoiceTarget {}

    impl ChoiceTarget {
        // SAFETY: The signature matches an action method that receives its menu item.
        #[unsafe(method(choose:))]
        fn choose(&self, sender: &NSMenuItem) {
            self.ivars().set(sender.tag());
        }
    }
);

impl ChoiceTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Cell::new(0));
        // SAFETY: The signature of `NSObject`'s `init` method is correct.
        unsafe { msg_send![super(this), init] }
    }
}

/// Show Open, Open With, Quick Look, Get Info, Share and Terminal for `path`
/// at the mouse pointer, then carry out the choice.
pub(super) fn show_item_menu(path: &Path) -> io::Result<()> {
    let is_folder = std::fs::metadata(path).is_ok_and(|metadata| metadata.is_dir());
    // Asking Launch Services for the applications is slow, so it happens here
    // and not while the main thread is busy.
    let applications = if is_folder {
        Vec::new()
    } else {
        crate::list_open_with_apps(path)
    };
    let application_names: Vec<String> = applications.iter().map(|app| app.name.clone()).collect();
    let item_path = path.to_owned();
    let choice =
        run_on_main(move |mtm| track_item_menu(mtm, &item_path, is_folder, &application_names));
    carry_out(choice, path, &applications)
}

fn carry_out(choice: isize, path: &Path, applications: &[OpenWithApp]) -> io::Result<()> {
    match choice {
        0 => Ok(()),
        OPEN_TAG => crate::open_default(path),
        QUICK_LOOK_TAG => crate::native_action(NativeAction::Preview, path),
        GET_INFO_TAG => crate::native_action(NativeAction::Properties, path),
        TERMINAL_TAG => crate::native_action(NativeAction::Terminal, path),
        tag => {
            let index = usize::try_from(tag - FIRST_APPLICATION_TAG).ok();
            let app = index
                .and_then(|index| applications.get(index))
                .ok_or_else(|| {
                    io::Error::other("The chosen application is no longer in the list")
                })?;
            crate::open_with(path, &app.path)
        }
    }
}

fn track_item_menu(
    mtm: MainThreadMarker,
    path: &Path,
    is_folder: bool,
    application_names: &[String],
) -> isize {
    let target = ChoiceTarget::new(mtm);
    let menu = new_menu(mtm);
    add_choice(mtm, &menu, &target, "Open", OPEN_TAG);
    if !application_names.is_empty() {
        let submenu = new_menu(mtm);
        for (index, name) in application_names.iter().enumerate() {
            add_choice(
                mtm,
                &submenu,
                &target,
                name,
                FIRST_APPLICATION_TAG + index as isize,
            );
        }
        let parent = new_item(mtm, "Open With", None);
        parent.setSubmenu(Some(&submenu));
        menu.addItem(&parent);
    }
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add_choice(mtm, &menu, &target, "Quick Look", QUICK_LOOK_TAG);
    add_choice(mtm, &menu, &target, "Get Info", GET_INFO_TAG);
    // The picker performs a sharing choice itself, so it must stay alive while
    // the menu is open.
    let picker = share_picker(mtm, path);
    if let Some(picker) = &picker {
        menu.addItem(&picker.standardShareMenuItem(mtm));
    }
    if is_folder {
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        add_choice(mtm, &menu, &target, "Open in Terminal", TERMINAL_TAG);
    }
    pop_up_at_pointer(&menu);
    target.ivars().get()
}

/// A menu whose only entry is the system Share menu, which lists AirDrop, Mail,
/// Messages and every other sharing service that is installed.
pub(super) fn show_share_menu(path: &Path) -> io::Result<()> {
    let item_path = path.to_owned();
    let shown = run_on_main(move |mtm| {
        let picker = share_picker(mtm, &item_path)?;
        let menu = new_menu(mtm);
        menu.addItem(&picker.standardShareMenuItem(mtm));
        pop_up_at_pointer(&menu);
        Some(())
    });
    shown.ok_or_else(|| io::Error::other("macOS could not prepare this item for sharing"))
}

fn share_picker(mtm: MainThreadMarker, path: &Path) -> Option<Retained<NSSharingServicePicker>> {
    let url = NSURL::fileURLWithPath(&NSString::from_str(crate::checked_text(path).ok()?));
    let items = NSArray::from_retained_slice(&[url.into_super().into_super()]);
    // SAFETY: Every item is an NSURL, which can be written to a pasteboard.
    Some(unsafe { NSSharingServicePicker::initWithItems(mtm.alloc(), &items) })
}

fn new_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(""));
    // Every entry stays enabled whatever the responder chain says.
    menu.setAutoenablesItems(false);
    menu
}

fn new_item(mtm: MainThreadMarker, title: &str, tag: Option<isize>) -> Retained<NSMenuItem> {
    // SAFETY: `choose:` is the action method of `ChoiceTarget`, which becomes the
    // target of every item that has a tag.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            mtm.alloc(),
            &NSString::from_str(title),
            tag.map(|_| sel!(choose:)),
            &NSString::from_str(""),
        )
    };
    if let Some(tag) = tag {
        item.setTag(tag);
    }
    item
}

fn add_choice(
    mtm: MainThreadMarker,
    menu: &NSMenu,
    target: &ChoiceTarget,
    title: &str,
    tag: isize,
) {
    let item = new_item(mtm, title, Some(tag));
    // SAFETY: `target` outlives the menu, which is dropped before this returns.
    unsafe { item.setTarget(Some(target)) };
    menu.addItem(&item);
}

/// Track the menu at the mouse pointer. Returns when the menu closes.
fn pop_up_at_pointer(menu: &NSMenu) {
    // Without a view the location is in screen coordinates.
    menu.popUpMenuPositioningItem_atLocation_inView(None, NSEvent::mouseLocation(), None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dismissing_the_menu_does_nothing() {
        carry_out(0, Path::new("/tmp"), &[]).unwrap();
    }

    #[test]
    fn a_choice_outside_the_application_list_is_an_error() {
        let error = carry_out(FIRST_APPLICATION_TAG + 3, Path::new("/tmp/a.txt"), &[]).unwrap_err();
        assert!(error.to_string().contains("no longer in the list"));
    }
}
