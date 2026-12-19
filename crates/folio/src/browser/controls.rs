use super::{
    Browser,
    commands::{EditKind, Request},
    pane_fit::ToolbarFit,
    projection::{Layout, Sort, ViewOptions},
    view::tool,
};
use crate::app_state::AppState;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Disableable, Selectable, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        menu::{DropdownMenu, PopupMenu},
    },
    prelude::FluentBuilder,
    *,
};

actions!(
    folio,
    [
        CreateFile,
        CreateFolder,
        Rename,
        CopyItems,
        CutItems,
        PasteItems,
        Duplicate,
        Recycle,
        DeleteForever,
        UndoOperation,
        RedoOperation,
        SelectAllItems,
        ShowProperties,
        TogglePreview,
        ToggleSidebar,
        ListView,
        DetailsView,
        GridView,
        ColumnView,
        GalleryView,
        QuickLook,
        BulkRename,
        CompressZip,
        CompressZipPassword,
        ExtractArchive,
        CreateSymlink,
        CreateNativeLink,
        CalculateFolderSize,
        RevealInSystem,
        OpenCommandPalette,
        OpenSettings,
        ToggleTransfers,
        ToggleCompactMode,
        SortName,
        SortSize,
        SortDate,
        SortType,
        ReverseSort,
        GroupType,
        ToggleExtensions,
        SizeColumn,
        DateColumn,
        IconSize,
        Recursive,
        OpenSystem,
        CompletePath,
        ExtendUp,
        ExtendDown,
        ExtendLeft,
        ExtendRight,
        MoveLeft,
        MoveRight,
        ExtendFirst,
        ExtendLast,
        ThemeSystem,
        ThemeLight,
        ThemeDark,
        CloudDownload,
        CloudKeep,
        CloudFree,
        ConnectToServer,
    ]
);

pub(super) fn bind_keys(cx: &mut App) {
    let list = Some("FileList");
    let app = Some("Folio");
    let mac = cfg!(target_os = "macos");
    cx.bind_keys([
        KeyBinding::new(
            if mac { "cmd-shift-n" } else { "ctrl-shift-n" },
            CreateFolder,
            app,
        ),
        KeyBinding::new(
            if mac { "cmd-alt-n" } else { "ctrl-alt-n" },
            CreateFile,
            app,
        ),
        KeyBinding::new("f2", Rename, list),
        KeyBinding::new(if mac { "cmd-c" } else { "ctrl-c" }, CopyItems, list),
        KeyBinding::new(if mac { "cmd-x" } else { "ctrl-x" }, CutItems, list),
        KeyBinding::new(if mac { "cmd-v" } else { "ctrl-v" }, PasteItems, list),
        KeyBinding::new(if mac { "cmd-d" } else { "ctrl-d" }, Duplicate, list),
        KeyBinding::new(if mac { "cmd-backspace" } else { "delete" }, Recycle, list),
        KeyBinding::new(
            if mac {
                "cmd-alt-backspace"
            } else {
                "shift-delete"
            },
            DeleteForever,
            list,
        ),
        KeyBinding::new(if mac { "cmd-z" } else { "ctrl-z" }, UndoOperation, list),
        KeyBinding::new(
            if mac { "cmd-shift-z" } else { "ctrl-y" },
            RedoOperation,
            list,
        ),
        KeyBinding::new(if mac { "cmd-a" } else { "ctrl-a" }, SelectAllItems, list),
        KeyBinding::new(
            if mac { "cmd-i" } else { "alt-enter" },
            ShowProperties,
            list,
        ),
        KeyBinding::new(if mac { "cmd-alt-p" } else { "alt-p" }, TogglePreview, app),
        KeyBinding::new(if mac { "cmd-1" } else { "ctrl-1" }, ListView, app),
        KeyBinding::new(if mac { "cmd-2" } else { "ctrl-2" }, DetailsView, app),
        KeyBinding::new(if mac { "cmd-3" } else { "ctrl-3" }, GridView, app),
        KeyBinding::new(if mac { "cmd-4" } else { "ctrl-4" }, ColumnView, app),
        KeyBinding::new(if mac { "cmd-5" } else { "ctrl-5" }, GalleryView, app),
        KeyBinding::new("space", QuickLook, list),
        KeyBinding::new(
            if mac { "cmd-shift-r" } else { "ctrl-shift-r" },
            BulkRename,
            app,
        ),
        KeyBinding::new(
            if mac { "cmd-k" } else { "ctrl-k" },
            OpenCommandPalette,
            app,
        ),
        KeyBinding::new(if mac { "cmd-," } else { "ctrl-," }, OpenSettings, app),
        KeyBinding::new(
            if mac { "cmd-shift-f" } else { "ctrl-shift-f" },
            Recursive,
            app,
        ),
        KeyBinding::new("shift-up", ExtendUp, list),
        KeyBinding::new("shift-down", ExtendDown, list),
        KeyBinding::new("shift-left", ExtendLeft, list),
        KeyBinding::new("shift-right", ExtendRight, list),
        KeyBinding::new("shift-home", ExtendFirst, list),
        KeyBinding::new("shift-end", ExtendLast, list),
        KeyBinding::new("left", MoveLeft, list),
        KeyBinding::new("right", MoveRight, list),
        KeyBinding::new("tab", CompletePath, Some("FolioAddress")),
    ]);
    if !mac {
        cx.bind_keys([KeyBinding::new("ctrl-shift-z", RedoOperation, list)]);
    }
}

pub(crate) fn set_menus(cx: &mut App) {
    use super::view::{Back, Forward, HomeFolder, NewWindow, ParentFolder, Refresh};
    use crate::workspace::{CloseTab, NewTab, Quit};
    cx.set_menus([
        Menu::new("Folio").items([
            MenuItem::action("New Window", NewWindow),
            MenuItem::action("Close Tab", CloseTab),
            MenuItem::separator(),
            MenuItem::action("Quit Folio", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Tab", NewTab),
            MenuItem::separator(),
            MenuItem::action("New File…", CreateFile),
            MenuItem::action("New Folder…", CreateFolder),
            MenuItem::action("Rename…", Rename),
            MenuItem::action("Duplicate", Duplicate),
            MenuItem::action("Properties", ShowProperties),
            MenuItem::separator(),
            MenuItem::action("Move to Trash…", Recycle),
            MenuItem::action("Delete Permanently…", DeleteForever),
        ]),
        Menu::new("Edit").items([
            MenuItem::action("Undo", UndoOperation),
            MenuItem::action("Redo", RedoOperation),
            MenuItem::separator(),
            MenuItem::action("Cut", CutItems),
            MenuItem::action("Copy", CopyItems),
            MenuItem::action("Paste", PasteItems),
            MenuItem::action("Select All", SelectAllItems),
        ]),
        Menu::new("Go").items([
            MenuItem::action("Back", Back),
            MenuItem::action("Forward", Forward),
            MenuItem::action("Parent Folder", ParentFolder),
            MenuItem::action("Home", HomeFolder),
            MenuItem::action("Refresh", Refresh),
            MenuItem::separator(),
            MenuItem::action("Search Everywhere…", super::search::SearchEverywhere),
            MenuItem::action("Connect to Server…", ConnectToServer),
        ]),
        Menu::new("View").items([
            MenuItem::action("List", ListView),
            MenuItem::action("Details", DetailsView),
            MenuItem::action("Grid", GridView),
            MenuItem::action("Columns", ColumnView),
            MenuItem::action("Gallery", GalleryView),
            MenuItem::separator(),
            MenuItem::action("Sidebar", ToggleSidebar),
            MenuItem::action("Details Pane", TogglePreview),
            MenuItem::action("Split View", crate::workspace::ToggleSplitPane),
            MenuItem::action("Quick Look", QuickLook),
            MenuItem::action("Compact Mode", ToggleCompactMode),
            MenuItem::separator(),
            MenuItem::action("Command Palette…", OpenCommandPalette),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::action("System Theme", ThemeSystem),
            MenuItem::action("Light Theme", ThemeLight),
            MenuItem::action("Dark Theme", ThemeDark),
        ]),
    ]);
}

impl Browser {
    fn layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        self.set_layout_and_save(layout, cx);
    }

    fn set_sort(&mut self, sort: Sort, cx: &mut Context<Self>) {
        self.options.descending = self.options.sort == sort && !self.options.descending;
        self.options.sort = sort;
        self.save_current_folder_prefs(cx);
        self.filter_rows(cx);
    }

    fn preview(&mut self, properties: bool, cx: &mut Context<Self>) {
        self.media.open = !self.media.open || self.media.properties != properties;
        self.media.properties = properties;
        self.update_preview(cx);
        cx.notify();
    }

    fn recursive_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recursive = !self.recursive;
        self.reselect = None;
        self.reload(cx);
        if self.recursive {
            super::view::focus_input(&self.filter, window, cx);
        }
    }

    pub(super) fn install_actions(
        &self,
        panel: Stateful<Div>,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        panel
            .on_action(cx.listener(|this, _: &CreateFile, w, cx| this.edit(EditKind::File, w, cx)))
            .on_action(
                cx.listener(|this, _: &CreateFolder, w, cx| this.edit(EditKind::Folder, w, cx)),
            )
            .on_action(cx.listener(|this, _: &Rename, w, cx| this.edit(EditKind::Rename, w, cx)))
            .on_action(cx.listener(|this, _: &CopyItems, _, cx| this.copy_selection(false, cx)))
            .on_action(cx.listener(|this, _: &CutItems, _, cx| this.copy_selection(true, cx)))
            .on_action(cx.listener(|this, _: &PasteItems, _, cx| {
                this.run(Request::Paste(this.path().to_owned()), cx)
            }))
            .on_action(cx.listener(|this, _: &Duplicate, _, cx| {
                this.run(Request::Duplicate(this.selected_files()), cx)
            }))
            .on_action(cx.listener(|this, _: &Recycle, _, cx| this.confirm_delete(false, cx)))
            .on_action(cx.listener(|this, _: &DeleteForever, _, cx| this.confirm_delete(true, cx)))
            .on_action(
                cx.listener(|this, _: &UndoOperation, _, cx| this.history_command(false, cx)),
            )
            .on_action(cx.listener(|this, _: &RedoOperation, _, cx| this.history_command(true, cx)))
            .on_action(cx.listener(|this, _: &SelectAllItems, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &ShowProperties, _, cx| this.preview(true, cx)))
            .on_action(cx.listener(|this, _: &TogglePreview, _, cx| this.preview(false, cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                this.set_sidebar_visible(!this.sidebar_visible());
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ListView, _, cx| this.layout(Layout::List, cx)))
            .on_action(cx.listener(|this, _: &DetailsView, _, cx| this.layout(Layout::Details, cx)))
            .on_action(cx.listener(|this, _: &GridView, _, cx| this.layout(Layout::Grid, cx)))
            .on_action(cx.listener(|this, _: &ColumnView, _, cx| this.layout(Layout::Columns, cx)))
            .on_action(cx.listener(|this, _: &GalleryView, _, cx| this.layout(Layout::Gallery, cx)))
            .on_action(cx.listener(|this, _: &QuickLook, _, cx| this.toggle_quick_look(cx)))
            .on_action(cx.listener(|this, _: &BulkRename, w, cx| this.open_bulk_rename(w, cx)))
            .on_action(
                cx.listener(|this, _: &CompressZip, _, cx| this.compress_selected_to_zip(None, cx)),
            )
            .on_action(cx.listener(|this, _: &CompressZipPassword, w, cx| {
                this.prompt_archive_password(true, w, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ExtractArchive, _, cx| this.extract_selected_archive(cx)),
            )
            .on_action(cx.listener(|this, _: &CreateSymlink, _, cx| {
                this.create_link_for_selected(false, cx)
            }))
            .on_action(cx.listener(|this, _: &CreateNativeLink, _, cx| {
                this.create_link_for_selected(true, cx)
            }))
            .on_action(cx.listener(|this, _: &CalculateFolderSize, _, cx| {
                this.calculate_selected_folder_size(cx)
            }))
            .on_action(
                cx.listener(|this, _: &RevealInSystem, _, cx| this.reveal_selected_in_system(cx)),
            )
            .on_action(
                cx.listener(|this, _: &OpenCommandPalette, w, cx| this.open_command_palette(w, cx)),
            )
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| {
                this.phase2.settings_open = !this.phase2.settings_open;
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleTransfers, _, cx| {
                this.phase2.transfers_open = !this.phase2.transfers_open;
                cx.notify();
            }))
            .on_action(cx.listener(|_, _: &ToggleCompactMode, _, cx| {
                AppState::update(cx, |s| {
                    s.settings.compact_mode = !s.settings.compact_mode;
                });
                AppState::save_settings(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SortName, _, cx| this.set_sort(Sort::Name, cx)))
            .on_action(cx.listener(|this, _: &SortType, _, cx| this.set_sort(Sort::Type, cx)))
            .on_action(cx.listener(|this, _: &SortSize, _, cx| this.set_sort(Sort::Size, cx)))
            .on_action(cx.listener(|this, _: &SortDate, _, cx| this.set_sort(Sort::Modified, cx)))
            .on_action(cx.listener(|this, _: &ReverseSort, _, cx| {
                this.options.descending = !this.options.descending;
                this.save_current_folder_prefs(cx);
                this.filter_rows(cx);
            }))
            .on_action(cx.listener(|this, _: &GroupType, _, cx| {
                this.options.grouped = !this.options.grouped;
                this.save_current_folder_prefs(cx);
                this.filter_rows(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleExtensions, _, cx| {
                this.options.extensions = !this.options.extensions;
                this.save_current_folder_prefs(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &SizeColumn, _, cx| {
                this.options.size_column = !this.options.size_column;
                this.save_current_folder_prefs(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &DateColumn, _, cx| {
                this.options.date_column = !this.options.date_column;
                this.save_current_folder_prefs(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &IconSize, _, cx| {
                this.options.large_icons = !this.options.large_icons;
                this.save_current_folder_prefs(cx);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &Recursive, w, cx| this.recursive_search(w, cx)))
            .on_action(cx.listener(|this, _: &CloudDownload, _, cx| this.download_selected(cx)))
            .on_action(cx.listener(|this, _: &CloudKeep, _, cx| this.set_cloud_retention(true, cx)))
            .on_action(
                cx.listener(|this, _: &CloudFree, _, cx| this.set_cloud_retention(false, cx)),
            )
            .on_action(cx.listener(|this, _: &ConnectToServer, window, cx| {
                this.open_connect_dialog(window, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenSystem, _, cx| {
                if let Some(id) = this.selected_id() {
                    cx.open_with_system(&this.path().join(this.directory.entry(id).name()));
                }
            }))
            .on_action(cx.listener(|this, _: &CompletePath, window, cx| {
                if let Some(path) = this.suggestion.take() {
                    this.address.update(cx, |field, cx| {
                        field.set_value(path.display().to_string(), window, cx)
                    });
                } else {
                    window.focus_next(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ExtendUp, _, cx| {
                this.step(-(this.columns as isize), true, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ExtendDown, _, cx| {
                    this.step(this.columns as isize, true, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ExtendLeft, _, cx| this.step(-1, true, cx)))
            .on_action(cx.listener(|this, _: &ExtendRight, _, cx| this.step(1, true, cx)))
            .on_action(
                cx.listener(|this, _: &ExtendFirst, _, cx| this.select_with(0, true, false, cx)),
            )
            .on_action(cx.listener(|this, _: &ExtendLast, _, cx| {
                this.select_with(this.rows.len().saturating_sub(1), true, false, cx)
            }))
            .on_action(cx.listener(|this, _: &MoveLeft, _, cx| this.step(-1, false, cx)))
            .on_action(cx.listener(|this, _: &MoveRight, _, cx| this.step(1, false, cx)))
            .on_action(cx.listener(|_, _: &ThemeSystem, window, cx| {
                crate::apply_appearance(crate::Appearance::System, Some(window), cx);
            }))
            .on_action(cx.listener(|_, _: &ThemeLight, window, cx| {
                crate::apply_appearance(crate::Appearance::Light, Some(window), cx);
            }))
            .on_action(cx.listener(|_, _: &ThemeDark, window, cx| {
                crate::apply_appearance(crate::Appearance::Dark, Some(window), cx);
            }))
    }

    /// The command bar, in the order of Explorer's: New, the clipboard and
    /// edit commands as icons, Sort and View, then More. The details pane
    /// toggle is at the far end. Everything else is in More, the View menu or
    /// a shortcut. [`ToolbarFit`] moves commands into More as the pane narrows.
    pub(super) fn tools(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let options = self.options;
        let focus = self.focus.clone();
        let more_focus = focus.clone();
        let new_focus = focus.clone();
        let sort_focus = focus.clone();
        let selected = self.selection.count();
        let busy = self.is_busy() || self.commands.is_confirming();
        let undo = self.commands.has_undo();
        let redo = self.commands.has_redo();
        let undo_label = if self.commands.restore_available() {
            "Restore from trash"
        } else {
            "Undo"
        };
        let preview = self.media.open;
        let system_actions = self.system_actions_for_menu(cx);
        let sidebar = self.sidebar_visible();
        let compact = self.is_compact(cx);
        let appearance = crate::appearance(cx);
        let fit = self.toolbar_fit;
        let full = fit == ToolbarFit::Full;
        let minimal = fit == ToolbarFit::Minimal;
        let recursive = self.recursive;
        let border = cx.theme().border;
        // The queue has a button only while it has something to show.
        let transfers_shown = self.phase2.transfers_open
            || AppState::get(cx).is_some_and(|state| state.transfers.has_active());

        let new_menu = Button::new("new-menu")
            .ghost()
            .small()
            .icon(IconName::Plus)
            .label("New")
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                menu.action_context(new_focus.clone())
                    .menu_with_enable("Folder", Box::new(CreateFolder), !busy)
                    .menu_with_enable("File", Box::new(CreateFile), !busy)
            });
        let sort_menu = Button::new("sort-menu")
            .ghost()
            .small()
            .label("Sort")
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                sort_commands(menu.action_context(sort_focus.clone()), options)
            });
        let view_menu = Button::new("view-menu")
            .ghost()
            .small()
            .label("View")
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                menu.action_context(focus.clone())
                    .scrollable(true)
                    .menu_with_check("List", options.layout == Layout::List, Box::new(ListView))
                    .menu_with_check(
                        "Details",
                        options.layout == Layout::Details,
                        Box::new(DetailsView),
                    )
                    .menu_with_check("Grid", options.layout == Layout::Grid, Box::new(GridView))
                    .menu_with_check(
                        "Columns",
                        options.layout == Layout::Columns,
                        Box::new(ColumnView),
                    )
                    .menu_with_check(
                        "Gallery",
                        options.layout == Layout::Gallery,
                        Box::new(GalleryView),
                    )
                    .separator()
                    .menu_with_check(
                        "File extensions",
                        options.extensions,
                        Box::new(ToggleExtensions),
                    )
                    .menu_with_check("Size column", options.size_column, Box::new(SizeColumn))
                    .menu_with_check("Date column", options.date_column, Box::new(DateColumn))
                    .menu_with_check("Large icons", options.large_icons, Box::new(IconSize))
                    .menu_with_check("Compact mode", compact, Box::new(ToggleCompactMode))
                    .separator()
                    .menu_with_check("Sidebar", sidebar, Box::new(ToggleSidebar))
                    .menu_with_check("Details pane", preview, Box::new(TogglePreview))
                    .menu("Split view", Box::new(crate::workspace::ToggleSplitPane))
                    .separator()
                    .menu_with_check(
                        "System theme",
                        appearance == crate::Appearance::System,
                        Box::new(ThemeSystem),
                    )
                    .menu_with_check(
                        "Light theme",
                        appearance == crate::Appearance::Light,
                        Box::new(ThemeLight),
                    )
                    .menu_with_check(
                        "Dark theme",
                        appearance == crate::Appearance::Dark,
                        Box::new(ThemeDark),
                    )
            });
        let more_menu = tool("more", "More actions", IconName::Ellipsis).dropdown_menu_with_anchor(
            Anchor::TopRight,
            move |menu, _, _| {
                // The menu opens towards the start of the window: it is wider
                // than the space right of its button in a narrow window. It
                // grows as the bar overflows into it, so it must scroll
                // rather than run past the bottom of the window.
                let menu = menu.action_context(more_focus.clone()).scrollable(true);
                let menu = more_menu_commands(
                    menu,
                    MoreMenuState {
                        fit,
                        options,
                        selected,
                        busy,
                        undo,
                        undo_label,
                        redo,
                        recursive,
                        preview,
                        transfers: transfers_shown,
                    },
                );
                let menu = menu
                    .menu_with_enable("Open with system", Box::new(OpenSystem), selected == 1)
                    .menu_with_enable(
                        format!("Reveal in {}", super::native::file_manager_name()),
                        Box::new(RevealInSystem),
                        selected <= 1,
                    )
                    .menu_with_enable("Duplicate", Box::new(Duplicate), selected > 0 && !busy)
                    .menu_with_enable("Bulk rename…", Box::new(BulkRename), selected > 0 && !busy)
                    .menu_with_enable(
                        "Calculate folder size",
                        Box::new(CalculateFolderSize),
                        !busy,
                    )
                    .separator()
                    .menu_with_enable(
                        "Download (online-only files)",
                        Box::new(CloudDownload),
                        selected > 0 && !busy,
                    )
                    .menu_with_enable(
                        "Always keep on this device",
                        Box::new(CloudKeep),
                        cfg!(windows) && selected > 0 && !busy,
                    )
                    .menu_with_enable("Free up space", Box::new(CloudFree), selected > 0 && !busy)
                    .separator()
                    .menu_with_enable(
                        "Compress to ZIP",
                        Box::new(CompressZip),
                        selected > 0 && !busy,
                    )
                    .menu_with_enable(
                        "Compress to encrypted ZIP…",
                        Box::new(CompressZipPassword),
                        selected > 0 && !busy,
                    )
                    .menu_with_enable(
                        "Extract archive",
                        Box::new(ExtractArchive),
                        selected == 1 && !busy,
                    )
                    .separator()
                    .menu_with_enable(
                        "Create symbolic link",
                        Box::new(CreateSymlink),
                        selected == 1 && !busy,
                    )
                    .menu_with_enable(
                        if cfg!(target_os = "macos") {
                            "Create alias"
                        } else {
                            "Create shortcut (.lnk)"
                        },
                        Box::new(CreateNativeLink),
                        selected == 1 && !busy,
                    )
                    .separator()
                    .menu_with_enable("Properties", Box::new(ShowProperties), selected == 1)
                    .menu("Select all", Box::new(SelectAllItems))
                    .separator()
                    .menu_with_enable(
                        "Delete permanently…",
                        Box::new(DeleteForever),
                        selected > 0 && !busy,
                    );
                system_actions(menu)
            },
        );
        h_flex()
            .id("file-commands")
            .overflow_x_scroll()
            .flex_shrink_0()
            .h_10()
            .items_center()
            .px_2()
            .gap_1()
            .border_b_1()
            .border_color(border)
            .child(new_menu)
            .child(toolbar_divider(border))
            .when(!minimal, |bar| {
                bar.child(
                    tool("cut", "Cut", IconName::Scissors)
                        .disabled(selected == 0)
                        .on_click(cx.listener(|this, _, _, cx| this.copy_selection(true, cx))),
                )
                .child(
                    tool("copy", "Copy", IconName::Copy)
                        .disabled(selected == 0)
                        .on_click(cx.listener(|this, _, _, cx| this.copy_selection(false, cx))),
                )
                .child(
                    tool("paste", "Paste", IconName::ClipboardPaste)
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.run(Request::Paste(this.path().to_owned()), cx)
                        })),
                )
                .child(
                    tool("rename", "Rename", IconName::Pencil)
                        .disabled(busy || selected != 1)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.edit(EditKind::Rename, window, cx)
                        })),
                )
                .child(
                    tool("trash", "Delete", IconName::Trash)
                        .disabled(busy || selected == 0)
                        .on_click(cx.listener(|this, _, _, cx| this.confirm_delete(false, cx))),
                )
                .child(toolbar_divider(border))
            })
            .when(full, |bar| bar.child(sort_menu))
            .child(view_menu)
            .child(more_menu)
            .child(div().flex_1().min_w_2())
            .when(transfers_shown, |bar| {
                bar.child(
                    tool("transfers-btn", "Transfers", IconName::ArrowLeftRight)
                        .selected(self.phase2.transfers_open)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.phase2.transfers_open = !this.phase2.transfers_open;
                            cx.notify();
                        })),
                )
            })
            .when(full, |bar| {
                bar.child(
                    tool("preview", "Details pane", IconName::PanelRight)
                        .selected(preview)
                        .on_click(cx.listener(|this, _, _, cx| this.preview(false, cx))),
                )
            })
    }
}

fn toolbar_divider(color: Hsla) -> Div {
    div().w_px().h_4().mx_1().bg(color)
}

/// The sort order, as menu items. Shared by the Sort menu and the More menu
/// of a pane too narrow for the Sort button.
fn sort_commands(menu: PopupMenu, options: ViewOptions) -> PopupMenu {
    menu.menu_with_check("Name", options.sort == Sort::Name, Box::new(SortName))
        .menu_with_check("Type", options.sort == Sort::Type, Box::new(SortType))
        .menu_with_check("Size", options.sort == Sort::Size, Box::new(SortSize))
        .menu_with_check("Date", options.sort == Sort::Modified, Box::new(SortDate))
        .separator()
        .menu_with_check("Descending", options.descending, Box::new(ReverseSort))
        .menu_with_check("Group by type", options.grouped, Box::new(GroupType))
}

/// What the More menu needs to know about the pane.
struct MoreMenuState {
    fit: ToolbarFit,
    options: ViewOptions,
    selected: usize,
    busy: bool,
    undo: bool,
    undo_label: &'static str,
    redo: bool,
    recursive: bool,
    preview: bool,
    transfers: bool,
}

/// The first part of the More menu: the commands the bar has no room to show
/// as buttons, then the ones that never are. Shortcuts and actions are the
/// same wherever a command is.
fn more_menu_commands(mut menu: PopupMenu, state: MoreMenuState) -> PopupMenu {
    let MoreMenuState {
        fit,
        options,
        selected,
        busy,
        undo,
        undo_label,
        redo,
        recursive,
        preview,
        transfers,
    } = state;
    if fit == ToolbarFit::Minimal {
        menu = menu
            .menu_with_enable("Cut", Box::new(CutItems), selected > 0)
            .menu_with_enable("Copy", Box::new(CopyItems), selected > 0)
            .menu_with_enable("Paste", Box::new(PasteItems), !busy)
            .menu_with_enable("Rename", Box::new(Rename), !busy && selected == 1)
            .menu_with_enable("Move to trash", Box::new(Recycle), !busy && selected > 0)
            .separator();
    }
    if fit != ToolbarFit::Full {
        menu = sort_commands(menu.label("Sort by"), options)
            .separator()
            .menu_with_check("Details pane", preview, Box::new(TogglePreview))
            .separator();
    }
    menu = menu
        .menu_with_enable(undo_label, Box::new(UndoOperation), undo && !busy)
        .menu_with_enable("Redo", Box::new(RedoOperation), redo && !busy)
        .separator()
        .menu(
            "Search everywhere…",
            Box::new(super::search::SearchEverywhere),
        )
        .menu_with_check(
            if recursive {
                "Stop search"
            } else {
                "Search subfolders"
            },
            recursive,
            Box::new(Recursive),
        );
    if transfers {
        menu = menu.menu("Transfers", Box::new(ToggleTransfers));
    }
    menu.menu("Commands…", Box::new(OpenCommandPalette))
        .menu("Settings…", Box::new(OpenSettings))
        .separator()
}
