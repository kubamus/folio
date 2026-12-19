//! Actions that hand a file, folder or system place to the operating system:
//! the system context menu, properties, Share, a terminal, "Open with" and the
//! system places Folio cannot browse itself (This PC, Network, Trash).
//!
//! The platform crate does the work on a worker thread. This module decides
//! which item an action applies to, keeps the actions off the UI thread, hides
//! actions this system does not offer, and tells the user when the system
//! could not do what was asked.

use super::Browser;
use folio_platform::NativeAction;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Icon, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        menu::{ContextMenuExt, PopupMenu},
        v_flex,
    },
    *,
};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

actions!(
    folio,
    [
        NativeContextMenu,
        NativeProperties,
        NativeOpenWith,
        NativePreview,
        ShareSelected,
        OpenTerminalHere,
        OpenSystemHome,
        OpenSystemDevices,
        OpenSystemNetwork,
        OpenSystemTrash,
        OpenSystemRecents,
    ]
);

type RunNativeAction = dyn Fn(NativeAction, &Path) -> io::Result<()> + Send + Sync;
type CheckNativeAction = dyn Fn(NativeAction) -> bool + Send + Sync;

/// What carries out native actions and says which of them exist. The platform
/// crate by default; tests install their own so that no real system dialog,
/// terminal or window opens.
#[derive(Clone)]
struct NativeServices {
    run: Arc<RunNativeAction>,
    available: Arc<CheckNativeAction>,
}

impl Global for NativeServices {}

impl NativeServices {
    fn from_cx(cx: &App) -> Self {
        cx.try_global::<Self>()
            .cloned()
            .unwrap_or_else(Self::system)
    }

    #[cfg(not(test))]
    fn system() -> Self {
        Self {
            run: Arc::new(folio_platform::native_action),
            available: Arc::new(folio_platform::native_action_available),
        }
    }

    /// Tests that do not install their own services must never reach the
    /// real system: nothing opens, and every action reports as unsupported.
    #[cfg(test)]
    fn system() -> Self {
        Self {
            run: Arc::new(|action, _| {
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("{} is not available in tests", action.label()),
                ))
            }),
            available: Arc::new(|_| true),
        }
    }
}

#[cfg(test)]
pub(crate) fn install_services_for_test(
    run: impl Fn(NativeAction, &Path) -> io::Result<()> + Send + Sync + 'static,
    available: impl Fn(NativeAction) -> bool + Send + Sync + 'static,
    cx: &mut App,
) {
    cx.set_global(NativeServices {
        run: Arc::new(run),
        available: Arc::new(available),
    });
}

const ALL_ACTIONS: [NativeAction; 11] = [
    NativeAction::ContextMenu,
    NativeAction::Properties,
    NativeAction::Share,
    NativeAction::Terminal,
    NativeAction::OpenWith,
    NativeAction::Preview,
    NativeAction::Home,
    NativeAction::Network,
    NativeAction::Trash,
    NativeAction::Devices,
    NativeAction::Recents,
];

struct UnavailableActions(Arc<[NativeAction]>);

impl Global for UnavailableActions {}

/// The system file manager's name, for labels that say where an action goes.
pub(super) fn file_manager_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "Finder"
    } else {
        "Explorer"
    }
}

/// Words for a failure. The platform's own message explains an action the
/// system does not offer; other failures say which action failed.
fn failure_message(action: NativeAction, error: &io::Error) -> String {
    if error.kind() == io::ErrorKind::Unsupported {
        error.to_string()
    } else {
        format!("{} failed. {error}", action.label())
    }
}

/// A place the system file manager shows and Folio does not browse.
struct SystemPlace {
    action: NativeAction,
    id: &'static str,
    icon: IconName,
}

/// The places offered in the sidebar. Home is left out because the sidebar
/// already opens it inside Folio.
const SYSTEM_PLACES: [SystemPlace; 4] = [
    SystemPlace {
        action: NativeAction::Devices,
        id: "system-devices",
        icon: IconName::HardDrive,
    },
    SystemPlace {
        action: NativeAction::Network,
        id: "system-network",
        icon: IconName::Network,
    },
    SystemPlace {
        action: NativeAction::Trash,
        id: "system-trash",
        icon: IconName::Trash,
    },
    SystemPlace {
        action: NativeAction::Recents,
        id: "system-recents",
        icon: IconName::Star,
    },
];

/// What the menus need to know, read when a menu opens so that a right click
/// that changed the selection is taken into account.
#[derive(Clone)]
struct MenuFacts {
    selected: usize,
    busy: bool,
    in_archive: bool,
    unavailable: Arc<[NativeAction]>,
    single_file: bool,
}

impl MenuFacts {
    fn offers(&self, action: NativeAction) -> bool {
        !self.unavailable.contains(&action)
    }

    /// The system acts on one item at a time; with nothing selected it acts
    /// on the folder being shown. Archive entries are not files.
    fn system_target(&self) -> bool {
        self.selected <= 1 && !self.in_archive
    }
}

/// The context menu of the file list, also reached with Shift+F10.
fn context_menu(menu: PopupMenu, focus: FocusHandle, facts: &MenuFacts) -> PopupMenu {
    use super::controls::{
        CopyItems, CreateFolder, CutItems, Duplicate, PasteItems, Recycle, Rename, RevealInSystem,
        ShowProperties,
    };
    use super::view::OpenSelected;
    let editable = !facts.busy && !facts.in_archive;
    let one_item = facts.selected == 1 && !facts.in_archive;
    let mut menu = menu
        .action_context(focus)
        .scrollable(true)
        .menu_with_enable("Open", Box::new(OpenSelected), one_item);
    if facts.offers(NativeAction::OpenWith) {
        menu = menu.menu_with_enable("Open with…", Box::new(NativeOpenWith), facts.single_file);
    }
    menu = menu
        .menu_with_enable(
            format!("Show in {}", file_manager_name()),
            Box::new(RevealInSystem),
            facts.system_target(),
        )
        .separator()
        .menu_with_enable("Cut", Box::new(CutItems), facts.selected > 0 && editable)
        .menu_with_enable("Copy", Box::new(CopyItems), facts.selected > 0)
        .menu_with_enable("Paste", Box::new(PasteItems), editable)
        .menu_with_enable("Rename…", Box::new(Rename), one_item && editable)
        .menu_with_enable(
            "Duplicate",
            Box::new(Duplicate),
            facts.selected > 0 && editable,
        )
        .menu_with_enable(
            "Move to trash…",
            Box::new(Recycle),
            facts.selected > 0 && editable,
        )
        .menu_with_enable("New folder…", Box::new(CreateFolder), editable)
        .separator();
    if facts.offers(NativeAction::Share) {
        menu = menu.menu_with_enable(
            "Share…",
            Box::new(ShareSelected),
            facts.system_target() && (!cfg!(windows) || facts.single_file),
        );
    }
    if facts.offers(NativeAction::Terminal) {
        menu = menu.menu_with_enable(
            "Open terminal here",
            Box::new(OpenTerminalHere),
            !facts.in_archive,
        );
    }
    menu = menu.menu_with_enable("Properties", Box::new(ShowProperties), one_item);
    if facts.offers(NativeAction::Preview) {
        menu = menu.menu_with_enable(
            NativeAction::Preview.label(),
            Box::new(NativePreview),
            one_item,
        );
    }
    if facts.offers(NativeAction::ContextMenu) || facts.offers(NativeAction::Properties) {
        menu = menu.separator();
    }
    if facts.offers(NativeAction::ContextMenu) {
        menu = menu.menu_with_enable(
            "More system options…",
            Box::new(NativeContextMenu),
            facts.system_target(),
        );
    }
    if facts.offers(NativeAction::Properties) {
        menu = menu.menu_with_enable(
            "System properties…",
            Box::new(NativeProperties),
            facts.system_target(),
        );
    }
    menu
}

/// Adds the system actions to the end of the toolbar's "More file actions"
/// menu, so that everything in the context menu also has a visible control.
fn append_system_actions(menu: PopupMenu, facts: &MenuFacts) -> PopupMenu {
    let mut menu = menu.separator();
    if facts.offers(NativeAction::OpenWith) {
        menu = menu.menu_with_enable("Open with…", Box::new(NativeOpenWith), facts.single_file);
    }
    if facts.offers(NativeAction::Share) {
        menu = menu.menu_with_enable(
            "Share…",
            Box::new(ShareSelected),
            facts.system_target() && (!cfg!(windows) || facts.single_file),
        );
    }
    if facts.offers(NativeAction::Terminal) {
        menu = menu.menu_with_enable(
            "Open terminal here",
            Box::new(OpenTerminalHere),
            !facts.in_archive,
        );
    }
    if facts.offers(NativeAction::ContextMenu) {
        menu = menu.menu_with_enable(
            "More system options…",
            Box::new(NativeContextMenu),
            facts.system_target(),
        );
    }
    if facts.offers(NativeAction::Properties) {
        menu = menu.menu_with_enable(
            "System properties…",
            Box::new(NativeProperties),
            facts.system_target(),
        );
    }
    menu
}

impl Browser {
    /// Both platforms expose a static capability table. Resolve it before the
    /// first frame so unsupported commands never flash into view.
    pub(super) fn probe_native_actions(cx: &mut Context<Self>) {
        if !cx.has_global::<UnavailableActions>() {
            let services = NativeServices::from_cx(cx);
            let unavailable = ALL_ACTIONS
                .into_iter()
                .filter(|&action| !(services.available)(action))
                .collect();
            cx.set_global(UnavailableActions(unavailable));
        }
    }

    fn offers_native(action: NativeAction, cx: &App) -> bool {
        !cx.global::<UnavailableActions>().0.contains(&action)
    }

    fn single_file_selected(&self) -> bool {
        self.archive_view.is_none()
            && self.selection.count() == 1
            && self
                .cursor
                .and_then(|row| self.rows.get(row))
                .is_some_and(|&id| self.directory.entry(id).kind() != folio_core::EntryKind::Folder)
    }

    fn menu_facts(&self, cx: &App) -> MenuFacts {
        MenuFacts {
            selected: self.selection.count(),
            busy: self.is_busy() || self.commands.is_confirming(),
            in_archive: self.archive_view.is_some(),
            unavailable: cx.global::<UnavailableActions>().0.clone(),
            single_file: self.single_file_selected(),
        }
    }

    /// The system actions for the toolbar's "More file actions" menu, as a
    /// function that can be handed to the dropdown and called every time it
    /// opens.
    pub(super) fn system_actions_for_menu(
        &self,
        cx: &App,
    ) -> impl Fn(PopupMenu) -> PopupMenu + 'static {
        let facts = self.menu_facts(cx);
        move |menu| append_system_actions(menu, &facts)
    }

    /// Makes the file list open a context menu on a right click and from the
    /// keyboard (Shift+F10, which the menu handles itself).
    pub(super) fn with_context_menu<Panel>(
        &self,
        panel: Panel,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<Panel>
    where
        Panel: InteractiveElement + ParentElement + Styled + IntoElement + 'static,
    {
        let browser = cx.entity().downgrade();
        let focus = self.focus.clone();
        panel.context_menu(move |menu, _, cx| {
            let Some(browser) = browser.upgrade() else {
                return menu;
            };
            let facts = browser.read(cx).menu_facts(cx);
            context_menu(menu, focus.clone(), &facts)
        })
    }

    /// The one path an item action applies to: the selected item, or the
    /// folder being shown when nothing is selected. `None` for several items
    /// (the system acts on one at a time) and inside an archive.
    fn system_item_target(&self) -> Option<PathBuf> {
        if self.archive_view.is_some() {
            return None;
        }
        match self.selection.count() {
            0 => Some(self.path().to_owned()),
            1 => self
                .selected_files()
                .items()
                .next()
                .map(|(path, _is_folder)| path),
            _ => None,
        }
    }

    /// A terminal opens in a folder: the selected folder, else the one shown.
    fn terminal_folder(&self) -> PathBuf {
        if self.archive_view.is_none()
            && self.selection.count() == 1
            && let Some((path, true)) = self.selected_files().items().next()
        {
            return path;
        }
        self.path().to_owned()
    }

    /// Runs `action` on `path` off the UI thread and reports a failure in the
    /// notice bar. A context menu or dialog keeps its worker thread until the
    /// user closes it, which does not hold up the window.
    pub(super) fn run_native(
        &mut self,
        action: NativeAction,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let run = NativeServices::from_cx(cx).run;
        let work = cx.background_spawn(async move { run(action, &path) });
        cx.spawn(async move |this, cx| {
            if let Err(error) = work.await {
                let _ = this.update(cx, |this, cx| {
                    this.notice = Some(failure_message(action, &error));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn run_native_on_item(&mut self, action: NativeAction, cx: &mut Context<Self>) {
        let requires_file =
            action == NativeAction::OpenWith || (cfg!(windows) && action == NativeAction::Share);
        if requires_file && self.selection.count() <= 1 && !self.single_file_selected() {
            self.notice = Some(format!("Select a file to use {}.", action.label()));
            cx.notify();
            return;
        }
        match self.system_item_target() {
            Some(path) => self.run_native(action, path, cx),
            None => {
                self.notice = Some(format!(
                    "{} works on one item at a time. Select a single item.",
                    action.label()
                ));
                cx.notify();
            }
        }
    }

    fn open_terminal_here(&mut self, cx: &mut Context<Self>) {
        let folder = self.terminal_folder();
        self.run_native(NativeAction::Terminal, folder, cx);
    }

    /// System places ignore the path, but the platform function takes one.
    fn open_system_place(&mut self, action: NativeAction, cx: &mut Context<Self>) {
        self.run_native(action, self.path().to_owned(), cx);
    }

    pub(super) fn install_native_actions(
        &self,
        panel: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        panel
            .on_action(cx.listener(|this, _: &NativeContextMenu, _, cx| {
                this.run_native_on_item(NativeAction::ContextMenu, cx)
            }))
            .on_action(cx.listener(|this, _: &NativeProperties, _, cx| {
                this.run_native_on_item(NativeAction::Properties, cx)
            }))
            .on_action(cx.listener(|this, _: &NativeOpenWith, _, cx| {
                this.run_native_on_item(NativeAction::OpenWith, cx)
            }))
            .on_action(cx.listener(|this, _: &NativePreview, _, cx| {
                this.run_native_on_item(NativeAction::Preview, cx)
            }))
            .on_action(cx.listener(|this, _: &ShareSelected, _, cx| {
                this.run_native_on_item(NativeAction::Share, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenTerminalHere, _, cx| this.open_terminal_here(cx)))
            .on_action(cx.listener(|this, _: &OpenSystemHome, _, cx| {
                this.open_system_place(NativeAction::Home, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenSystemDevices, _, cx| {
                this.open_system_place(NativeAction::Devices, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenSystemNetwork, _, cx| {
                this.open_system_place(NativeAction::Network, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenSystemTrash, _, cx| {
                this.open_system_place(NativeAction::Trash, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenSystemRecents, _, cx| {
                this.open_system_place(NativeAction::Recents, cx)
            }))
    }

    /// Command palette entries, as (id, label), for the actions this system
    /// offers.
    pub(super) fn native_palette_entries(cx: &App) -> Vec<(&'static str, &'static str)> {
        let entries = [
            (
                NativeAction::OpenWith,
                "native_open_with",
                "System: Open with…",
            ),
            (NativeAction::Share, "native_share", "System: Share…"),
            (
                NativeAction::Terminal,
                "native_terminal",
                "System: Open terminal here",
            ),
            (
                NativeAction::ContextMenu,
                "native_context_menu",
                "System: Show the system menu for the selection",
            ),
            (
                NativeAction::Properties,
                "native_properties",
                "System: Show the system properties",
            ),
            (
                NativeAction::Preview,
                "native_preview",
                "System: Preview with the system",
            ),
            (
                NativeAction::Home,
                "native_home",
                "System: Open Home in the system file manager",
            ),
            (
                NativeAction::Devices,
                "native_devices",
                "System: Open this computer’s drives in the system file manager",
            ),
            (
                NativeAction::Network,
                "native_network",
                "System: Open Network in the system file manager",
            ),
            (
                NativeAction::Trash,
                "native_trash",
                "System: Open the Trash or Recycle Bin in the system file manager",
            ),
            (
                NativeAction::Recents,
                "native_recents",
                "System: Open Recents in the system file manager",
            ),
        ];
        entries
            .into_iter()
            .filter(|&(action, _, _)| Self::offers_native(action, cx))
            .map(|(_, id, label)| (id, label))
            .collect()
    }

    /// Runs a palette entry from [`Browser::native_palette_entries`]. Returns
    /// whether `id` was one of them.
    pub(super) fn execute_native_palette_command(
        &mut self,
        id: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        match id {
            "native_open_with" => self.run_native_on_item(NativeAction::OpenWith, cx),
            "native_share" => self.run_native_on_item(NativeAction::Share, cx),
            "native_terminal" => self.open_terminal_here(cx),
            "native_context_menu" => self.run_native_on_item(NativeAction::ContextMenu, cx),
            "native_properties" => self.run_native_on_item(NativeAction::Properties, cx),
            "native_preview" => self.run_native_on_item(NativeAction::Preview, cx),
            "native_home" => self.open_system_place(NativeAction::Home, cx),
            "native_devices" => self.open_system_place(NativeAction::Devices, cx),
            "native_network" => self.open_system_place(NativeAction::Network, cx),
            "native_trash" => self.open_system_place(NativeAction::Trash, cx),
            "native_recents" => self.open_system_place(NativeAction::Recents, cx),
            _ => return false,
        }
        true
    }

    /// The sidebar section for system places. It says where each place opens
    /// because Folio does not show these itself.
    pub(super) fn system_places_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let file_manager = file_manager_name();
        let mut section = v_flex()
            .id("system-places")
            .role(Role::Group)
            .aria_label(format!("System places, opened in {file_manager}"))
            .gap_1()
            .mt_3()
            .child(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("Opens in {file_manager}")),
            );
        for place in &SYSTEM_PLACES {
            if !Self::offers_native(place.action, cx) {
                continue;
            }
            let action = place.action;
            let label = action.label();
            section = section.child(
                Button::new(place.id)
                    .ghost()
                    .small()
                    .w_full()
                    .justify_start()
                    .child(
                        h_flex()
                            .gap_2()
                            .w_full()
                            .child(Icon::new(place.icon).small())
                            .child(div().flex_1().min_w_0().truncate().child(label)),
                    )
                    .accessibility_label(format!("Open {label} in {file_manager}"))
                    .tooltip(format!("Open {label} in {file_manager}"))
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.open_system_place(action, cx)),
                    ),
            );
        }
        section
    }
}
