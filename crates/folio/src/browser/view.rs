use std::ops::Range;

use folio_core::EntryKind;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Disableable, Icon, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputState},
        scroll::ScrollableElement,
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};

use super::{
    Browser,
    commands::{EditKind, Request},
    folder_contents::FolderContents,
    pane_fit::{HeaderFit, PREVIEW_REMS, SIDEBAR_REMS, ToolbarFit, measure_pane_width},
    projection::{Layout, type_name},
    selection::SelectedFiles,
};
use std::path::{Path, PathBuf};

actions!(
    folio,
    [
        Back,
        Forward,
        ParentFolder,
        HomeFolder,
        Refresh,
        NewWindow,
        EditAddress,
        FilterFolder,
        FocusSidebar,
        Dismiss,
        ToggleHidden,
        PreviousRow,
        NextRow,
        FirstRow,
        LastRow,
        OpenSelected,
    ]
);

pub(crate) fn bind_keys(cx: &mut App) {
    super::controls::bind_keys(cx);
    super::search::bind_keys(cx);
    let list = Some("FileList");
    let browser = Some("Folio");
    let mac = cfg!(target_os = "macos");
    cx.bind_keys([
        KeyBinding::new(if mac { "cmd-[" } else { "alt-left" }, Back, browser),
        KeyBinding::new(if mac { "cmd-]" } else { "alt-right" }, Forward, browser),
        KeyBinding::new(if mac { "cmd-up" } else { "alt-up" }, ParentFolder, browser),
        KeyBinding::new(
            if mac { "cmd-shift-h" } else { "alt-home" },
            HomeFolder,
            browser,
        ),
        KeyBinding::new(if mac { "cmd-r" } else { "f5" }, Refresh, browser),
        KeyBinding::new(if mac { "cmd-n" } else { "ctrl-n" }, NewWindow, browser),
        KeyBinding::new(
            if mac { "cmd-shift-g" } else { "ctrl-l" },
            EditAddress,
            browser,
        ),
        KeyBinding::new(if mac { "cmd-f" } else { "ctrl-f" }, FilterFolder, browser),
        KeyBinding::new(
            if mac { "cmd-shift-." } else { "ctrl-h" },
            ToggleHidden,
            browser,
        ),
        KeyBinding::new("escape", Dismiss, browser),
        KeyBinding::new("shift-f6", FocusSidebar, browser),
        KeyBinding::new("up", PreviousRow, list),
        KeyBinding::new("down", NextRow, list),
        KeyBinding::new("home", FirstRow, list),
        KeyBinding::new("end", LastRow, list),
        KeyBinding::new("enter", OpenSelected, list),
    ]);
}

pub(super) fn focus_input(input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    input.update(cx, |input, cx| {
        input.focus(window, cx);
        input.select_all(window, cx);
    });
}

pub(super) fn tool(id: &'static str, label: &'static str, icon: IconName) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .icon(Icon::new(icon))
        .accessibility_label(label)
        .tooltip(label)
}

impl Browser {
    fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.back() {
            self.load(window, cx);
        }
    }

    fn forward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.forward() {
            self.load(window, cx);
        }
    }

    fn up(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(parent) = self.history.path().parent() {
            self.visit(parent.to_owned(), window, cx);
        }
    }

    fn toggle_hidden(&mut self, cx: &mut Context<Self>) {
        self.show_hidden = !self.show_hidden;
        if self.recursive {
            self.refresh(cx);
        } else {
            self.filter_rows(cx);
        }
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let filter = || {
            Input::new(&self.filter)
                .id("filter")
                .small()
                .cleanable(true)
                .prefix(Icon::new(IconName::Search).small())
                .aria_label("Filter this folder")
        };
        let inline_filter = self.header_fit.inline_filter_rems();
        let navigation = h_flex()
            .w_full()
            .min_h_10()
            .items_center()
            .gap_2()
            .child(
                h_flex()
                    .flex_shrink_0()
                    .gap_1()
                    .child(
                        tool("back", "Back", IconName::ArrowLeft)
                            .disabled(!self.history.has_previous())
                            .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
                    )
                    .child(
                        tool("forward", "Forward", IconName::ArrowRight)
                            .disabled(!self.history.has_next())
                            .on_click(cx.listener(|this, _, window, cx| this.forward(window, cx))),
                    )
                    .child(
                        tool("up", "Parent folder", IconName::ArrowUp)
                            .disabled(self.history.path().parent().is_none())
                            .on_click(cx.listener(|this, _, window, cx| this.up(window, cx))),
                    )
                    .child(tool("home", "Home", IconName::House).on_click(cx.listener(
                        |this, _, window, cx| this.visit(this.home.clone(), window, cx),
                    ))),
            )
            .when(self.address_open, |bar| {
                bar.child(
                    div().flex_1().min_w_0().key_context("FolioAddress").child(
                        Input::new(&self.address)
                            .id("address")
                            .small()
                            .aria_label("Folder path"),
                    ),
                )
            })
            .when(!self.address_open, |bar| {
                bar.child(self.breadcrumbs(cx)).child(
                    tool("edit-location", "Edit folder path", IconName::Pencil)
                        .on_click(cx.listener(|this, _, w, cx| this.edit_address(w, cx))),
                )
            })
            .child(
                tool("refresh", "Refresh", IconName::RefreshCw).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.refresh(cx);
                        this.load_places(cx);
                        this.focus.focus(window, cx);
                    },
                )),
            )
            .when_some(inline_filter, |bar, width| {
                bar.child(div().w(rems(width)).flex_shrink_0().child(filter()))
            });
        // A narrow pane gives the filter a row of its own, so that the trail
        // keeps its room and the filter stays reachable.
        v_flex()
            .w_full()
            .flex_shrink_0()
            .px_3()
            .child(navigation)
            .when(inline_filter.is_none(), |bar| {
                bar.child(div().w_full().pb_2().child(filter()))
            })
    }

    fn edit_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.address_open = true;
        focus_input(&self.address, window, cx);
        cx.notify();
    }

    fn row(
        &self,
        position: usize,
        keyboard_focus: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = self.rows[position];
        let entry = self.directory.entry(id);
        let selected = self.selection.contains(position);
        let compact = self.is_compact(cx);
        let grid = self.options.layout == Layout::Grid;
        let details = self.options.layout == Layout::Details;
        let folder = entry.kind() == EntryKind::Folder;
        let name = if self.options.extensions || entry.kind() != EntryKind::File {
            entry.file_name()
        } else {
            Path::new(entry.file_name())
                .file_stem()
                .unwrap_or(entry.file_name())
        };
        let name = SharedString::from(name.to_string_lossy().into_owned());
        let cloud_indicator = self.cloud_indicator(id, &name, cx);
        let kind = type_name(entry);
        let theme = cx.theme();
        let hover = theme.background.blend(theme.foreground.opacity(0.06));
        // Finder's alternating rows are fainter than the hover fill.
        let stripe = theme.background.blend(theme.foreground.opacity(0.03));
        // Only a selected row needs the selection colors, which take some
        // arithmetic, and most rows are not selected.
        let selection = selected.then(|| crate::selection_colors(cx));
        let tint = selection.map_or(theme.muted_foreground, |(_, text)| text);
        let edge = if grid {
            if self.options.large_icons {
                rems(5.)
            } else {
                rems(3.)
            }
        } else {
            rems(1.)
        };
        let icon = if let Some(image) = self.media.image(id, grid) {
            img(image)
                .object_fit(ObjectFit::Contain)
                .size(edge)
                .into_any_element()
        } else {
            Icon::new(if folder {
                IconName::Folder
            } else if entry.kind() == EntryKind::Link {
                IconName::Link
            } else {
                IconName::File
            })
            .size(edge)
            .text_color(tint)
            .into_any_element()
        };
        let first_group = self.options.grouped
            && (position == 0 || type_name(self.directory.entry(self.rows[position - 1])) != kind);
        let detail = self.media.details.get(&id);
        let editing = self.commands.editing.as_ref().filter(|editor| {
            editor.kind == EditKind::Rename && self.cursor == Some(position) && !grid
        });
        let label = if let Some(editor) = editing {
            Input::new(&editor.input)
                .id("item-name")
                .aria_label("Rename")
                .small()
                .into_any_element()
        } else {
            div().truncate().child(name.clone()).into_any_element()
        };
        let path = self.path().join(entry.name());
        let drag = FileDrag {
            selection: if selected {
                Some(self.selected_files())
            } else {
                None
            },
            path: path.clone(),
            folder,
        };
        let generation = self.generation;
        h_flex()
            .id(("entry", id))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(name.clone())
            .aria_selected(selected)
            .when(grid, |row| {
                row.flex_col()
                    .justify_center()
                    .w(relative(1. / self.columns as f32))
                    .h_full()
                    .gap_1()
            })
            .when(!grid, |row| {
                if compact {
                    row.w_full().h_6().gap_1p5()
                } else {
                    row.w_full().h_8().gap_2()
                }
            })
            .rounded_md()
            .when(
                cfg!(target_os = "macos") && !grid && position % 2 == 1,
                |row| row.bg(stripe),
            )
            .when(first_group, |row| {
                row.border_t_1()
                    .border_color(theme.border)
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .px_3()
            .text_sm()
            .when(self.cursor == Some(position), |row| {
                row.aria_active_descendant()
            })
            .when_some(selection, |row, (fill, text)| row.bg(fill).text_color(text))
            .when(!selected, |row| row.hover(move |row| row.bg(hover)))
            // A pill at the row's leading edge marks keyboard focus, in a color
            // that shows on both the plain and the selected fill.
            .when(keyboard_focus && self.cursor == Some(position), |row| {
                row.relative().child(
                    div()
                        .absolute()
                        .left_0p5()
                        .top_1()
                        .bottom_1()
                        .w_0p5()
                        .rounded_full()
                        .bg(selection.map_or(theme.ring, |(_, text)| text)),
                )
            })
            .child(icon)
            .child(
                div()
                    .min_w_0()
                    .when(grid, |label| label.w_full().text_center())
                    .when(!grid, |label| label.flex_1())
                    .child(label),
            )
            .when_some(cloud_indicator.filter(|_| !grid), |row, indicator| {
                row.child(indicator)
            })
            .when_some(
                detail.and_then(|d| d.link_target.clone()).filter(|_| !grid),
                |row, target| {
                    row.child(
                        div()
                            .max_w_48()
                            .truncate()
                            .text_xs()
                            .text_color(tint)
                            .child(target),
                    )
                },
            )
            .when(self.recursive && !grid, |row| {
                row.child(
                    div()
                        .w(rems(9.))
                        .truncate()
                        .text_xs()
                        .text_color(tint)
                        .child(
                            Path::new(entry.name())
                                .parent()
                                .unwrap_or_else(|| Path::new(""))
                                .display()
                                .to_string(),
                        ),
                )
            })
            .when(!grid || self.options.grouped, |row| {
                row.child(div().w_20().truncate().text_color(tint).child(kind))
            })
            .when(details && self.options.size_column, |row| {
                let size_text = self
                    .folder_sizes
                    .get(&path)
                    .cloned()
                    .or_else(|| detail.map(|value| value.size.clone()))
                    .unwrap_or_default();
                row.child(
                    div()
                        .w_20()
                        .text_right()
                        .text_xs()
                        .text_color(tint)
                        .child(size_text),
                )
            })
            .when(details && self.options.date_column, |row| {
                row.child(
                    div()
                        .w_40()
                        .text_right()
                        .text_xs()
                        .child(detail.map(|value| value.date.clone()).unwrap_or_default()),
                )
            })
            .on_click(cx.listener(move |this, click: &ClickEvent, window, cx| {
                if this.generation != generation
                    || this.rows.get(position) != Some(&id)
                    || this.commands.editing.is_some()
                {
                    return;
                }
                this.focus.focus(window, cx);
                let modifiers = click.modifiers();
                this.select_with(position, modifiers.shift, modifiers.secondary(cx), cx);
                if click.click_count() == 2 {
                    this.open_selected(window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                    // Like Explorer and Finder: a right click on an item outside the
                    // selection selects it first, so the menu acts on what was clicked.
                    if this.generation != generation
                        || this.rows.get(position) != Some(&id)
                        || this.commands.editing.is_some()
                        || this.selection.contains(position)
                    {
                        return;
                    }
                    this.focus.focus(window, cx);
                    this.select_with(position, false, false, cx);
                }),
            )
            .on_drag(drag, |drag, _, _, cx| cx.new(|_| drag.clone()))
            .external_drag_payload::<FileDrag>(|drag, _, _| {
                Some(ExternalDragPayload::Files(FileDragPaths::new(drag.items())))
            })
            .when(folder, |row| {
                let dest = path.clone();
                row.on_drop(cx.listener(move |this, drag: &FileDrag, window, cx| {
                    cx.stop_propagation();
                    this.run(
                        Request::Drop(
                            drag.items().into_iter().map(|(path, _)| path).collect(),
                            dest.clone(),
                            window.modifiers().shift,
                        ),
                        cx,
                    );
                }))
                .on_drop(cx.listener(
                    move |this, paths: &ExternalPaths, _, cx| {
                        cx.stop_propagation();
                        this.run(
                            Request::Drop(paths.paths().to_vec(), path.clone(), false),
                            cx,
                        );
                    },
                ))
            })
    }

    /// The listing of the folder (or the search results, archive, columns or
    /// gallery that replace it). Rendered by [`FolderContents`].
    pub(super) fn folder_contents(&self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(search_el) = self.search_view(cx) {
            search_el
        } else if let Some(archive_el) = self.archive_virtual_list(cx) {
            archive_el
        } else {
            match self.options.layout {
                Layout::Columns => self.column_view(cx),
                Layout::Gallery => self.gallery_view(cx),
                _ => v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .when(self.options.layout == Layout::Details, |panel| {
                        panel.child(
                            h_flex()
                                // The rows are inset by 4px more.
                                .px_4()
                                .gap_2()
                                .h_7()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(div().flex_1().child("Name"))
                                .child(div().w_20().child("Type"))
                                .when(self.options.size_column, |row| {
                                    row.child(div().w_20().text_right().child("Size"))
                                })
                                .when(self.options.date_column, |row| {
                                    row.child(div().w_40().text_right().child("Modified"))
                                }),
                        )
                    })
                    .child(self.file_list(cx))
                    .into_any_element(),
            }
        }
    }

    pub(super) fn file_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div()
            .id("files")
            .test_support()
            .key_context("FileList")
            .track_focus(&self.focus)
            .when(self.cursor.is_none(), |panel| {
                panel.focus_visible(|style| style.border_1().border_color(cx.theme().ring))
            })
            .role(Role::ListBox)
            .aria_label("Files")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            // Selected rows are inset from the pane edges, as in Explorer.
            .px_1()
            .on_key_down(
                cx.listener(|this, key: &KeyDownEvent, _, cx| this.type_to_select(key, cx)),
            )
            .on_action(cx.listener(|this, _: &PreviousRow, _, cx| {
                this.step(-(this.columns as isize), false, cx)
            }))
            .on_action(
                cx.listener(|this, _: &NextRow, _, cx| this.step(this.columns as isize, false, cx)),
            )
            .on_action(cx.listener(|this, _: &FirstRow, _, cx| this.select(0, cx)))
            .on_action(cx.listener(|this, _: &LastRow, _, cx| this.select(usize::MAX, cx)))
            .on_action(
                cx.listener(|this, _: &OpenSelected, window, cx| this.open_selected(window, cx)),
            )
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                this.run(
                    Request::Drop(paths.paths().to_vec(), this.path().to_owned(), false),
                    cx,
                )
            }))
            .on_drop(cx.listener(|this, drag: &FileDrag, window, cx| {
                this.run(
                    Request::Drop(
                        drag.items().into_iter().map(|(path, _)| path).collect(),
                        this.path().to_owned(),
                        window.modifiers().shift,
                    ),
                    cx,
                );
            }));
        #[cfg(windows)]
        {
            panel = panel.on_drag_move(cx.listener(
                |this, event: &DragMoveEvent<FileDrag>, window, cx| {
                    let viewport = Bounds::new(Point::default(), window.viewport_size());
                    if event.event.pressed_button == Some(MouseButton::Left)
                        && !viewport.contains(&event.event.position)
                    {
                        let drag = event.drag(cx).clone();
                        if cx.stop_active_drag(window) {
                            this.export_drag(drag, cx);
                        }
                    }
                },
            ));
        }
        if self.rows.is_empty() {
            let message = if let Some(error) = self.filter_error.as_ref().or(self.error.as_ref()) {
                error.as_str()
            } else if !self.directory.is_complete() {
                "Loading folder…"
            } else if !self.filter.read(cx).value().is_empty() {
                "No matches. Try a different filter."
            } else if !self.directory.is_empty() {
                "All items are hidden."
            } else {
                "This folder is empty."
            };
            let failed = self.error.is_some() && self.directory.is_empty();
            panel = panel.child(
                v_flex()
                    .size_full()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_4()
                    .text_color(cx.theme().muted_foreground)
                    .child(message.to_owned())
                    .when(failed, |column| {
                        column.child(
                            Button::new("retry-folder")
                                .outline()
                                .small()
                                .icon(Icon::new(IconName::RefreshCw))
                                .label("Try again")
                                .on_click(cx.listener(|this, _, _, cx| this.retry_folder_now(cx))),
                        )
                    }),
            );
        } else {
            let columns = self.columns;
            panel = panel
                .child(
                    uniform_list(
                        "file-rows",
                        self.rows.len().div_ceil(columns),
                        cx.processor(move |this, visible: Range<usize>, window, cx| {
                            #[cfg(feature = "native-benchmark")]
                            this.measure_frame(visible.clone(), window, cx);
                            // Keyboard focus shows on the row the cursor is on.
                            let keyboard_focus =
                                this.focus.is_focused(window) && window.last_input_was_keyboard();
                            this.request_media(visible.start * columns..visible.end * columns, cx);
                            visible
                                .map(|line| {
                                    let range =
                                        line * columns..((line + 1) * columns).min(this.rows.len());
                                    let cells = range
                                        .map(|position| this.row(position, keyboard_focus, cx));
                                    h_flex()
                                        .w_full()
                                        .when(this.options.layout == Layout::Grid, |row| {
                                            if this.options.large_icons {
                                                row.h_32()
                                            } else {
                                                row.h_24()
                                            }
                                        })
                                        .children(cells)
                                })
                                .collect()
                        }),
                    )
                    .track_scroll(&self.scroll)
                    .size_full(),
                )
                .vertical_scrollbar(&self.scroll);
        }
        self.with_context_menu(panel, cx)
    }
    #[cfg(windows)]
    fn export_drag(&mut self, drag: FileDrag, cx: &mut Context<Self>) {
        // GPUI handles incoming drops on Windows, but its outbound payload
        // hook is currently only implemented on macOS.
        let (sender, receiver) = async_channel::bounded(1);
        let started = std::thread::Builder::new()
            .name("Folio shell drag".into())
            .spawn(move || {
                let paths = drag.items().into_iter().map(|(path, _)| path);
                let _ = sender.try_send(folio_platform::prepare_drag(paths));
            });
        if let Err(error) = started {
            self.notice = Some(error.to_string());
            cx.notify();
            return;
        }
        cx.spawn(async move |this, cx| {
            let Ok(prepared) = receiver.recv().await else {
                return;
            };
            if this.upgrade().is_none() {
                return;
            }
            if let Err(error) = prepared.and_then(folio_platform::start_drag) {
                let _ = this.update(cx, |this, cx| {
                    this.notice = Some(format!("Could not start the file drag. {error}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.rows.len();
        let label = if self.directory.skipped() > 0 {
            format!("{count} items · {} inaccessible", self.directory.skipped())
        } else if self.error.is_some() {
            format!("{count} items · Couldn’t finish reading this folder")
        } else if !self.directory.is_complete() {
            format!("{count} items · Loading…")
        } else if count == 1 {
            "1 item".into()
        } else {
            format!("{count} items")
        };
        h_flex()
            .w_full()
            .flex_shrink_0()
            .gap_3()
            .px_3()
            .py_1()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .id("status")
                    .test_support()
                    .role(Role::Status)
                    .aria_label(label.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .when(self.selection.count() > 0, |bar| {
                bar.child(
                    div()
                        .text_xs()
                        .child(format!("{} selected", self.selection.count())),
                )
            })
            .child(
                Checkbox::new("show-hidden")
                    .small()
                    .label("Show hidden files")
                    .checked(self.show_hidden)
                    .on_change(cx.listener(|this, _, _, cx| this.toggle_hidden(cx))),
            )
    }
}

#[derive(Clone)]
struct FileDrag {
    selection: Option<SelectedFiles>,
    path: PathBuf,
    folder: bool,
}

impl FileDrag {
    fn items(&self) -> Vec<(PathBuf, bool)> {
        if let Some(files) = &self.selection {
            files.items().collect()
        } else {
            vec![(self.path.clone(), self.folder)]
        }
    }
}
impl Render for FileDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().p_2().bg(cx.theme().popover).text_sm().child(
            self.path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        )
    }
}

impl Render for Browser {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Lay out for this pane's own width. In a split, that is half of the
        // window, and the first frame has not been measured yet.
        let pane = self.pane_width.unwrap_or(window.viewport_size().width) / window.rem_size();
        self.header_fit = HeaderFit::for_width(pane);
        let content =
            pane - if self.sidebar_visible() {
                SIDEBAR_REMS
            } else {
                0.
            } - if self.media.open && self.options.layout != Layout::Gallery {
                PREVIEW_REMS
            } else {
                0.
            };
        self.toolbar_fit = ToolbarFit::for_width(content);
        self.columns = if self.options.layout == Layout::Grid {
            ((content / if self.options.large_icons { 10. } else { 7. }).floor() as usize).max(1)
        } else {
            1
        };
        let contents = match &self.contents {
            Some(contents) => contents.clone(),
            None => {
                let browser = cx.entity();
                let contents = cx.new(|cx| FolderContents::new(&browser, cx));
                self.contents = Some(contents.clone());
                contents
            }
        };
        let root = v_flex()
            .id("browser")
            .key_context("Folio")
            .size_full()
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &Back, window, cx| this.back(window, cx)))
            .on_action(cx.listener(|this, _: &Forward, window, cx| this.forward(window, cx)))
            .on_action(cx.listener(|this, _: &ParentFolder, window, cx| this.up(window, cx)))
            .on_action(cx.listener(|this, _: &HomeFolder, window, cx| {
                this.visit(this.home.clone(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| {
                this.refresh(cx);
                this.load_places(cx);
            }))
            .on_action(cx.listener(|this, _: &NewWindow, _, cx| {
                crate::open_browser(this.home.clone(), this.path().to_owned(), cx)
            }))
            .on_action(
                cx.listener(|this, _: &EditAddress, window, cx| this.edit_address(window, cx)),
            )
            .on_action(cx.listener(|this, _: &FilterFolder, window, cx| {
                focus_input(&this.filter, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleHidden, _, cx| this.toggle_hidden(cx)))
            .on_action(cx.listener(|this, _: &FocusSidebar, window, cx| {
                if this.sidebar_start.is_focused(window) {
                    this.focus.focus(window, cx);
                } else if !this.places.folders.is_empty() {
                    this.set_sidebar_visible(true);
                    this.sidebar_start.focus(window, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                if this.media.quick_look {
                    this.media.quick_look = false;
                    this.media.stop_audio();
                    this.focus.focus(window, cx);
                    cx.notify();
                    return;
                }
                if this.phase2.command_palette.take().is_some()
                    || this.phase2.bulk_rename.take().is_some()
                    || this.phase2.archive_password.take().is_some()
                    || this.phase2.settings_open
                    || this.phase2.connect_dialog.take().is_some()
                {
                    this.phase2.settings_open = false;
                    this.search_inputs.cancel_location_check();
                    this.focus.focus(window, cx);
                    cx.notify();
                    return;
                }
                if this.search.is_some() {
                    this.close_search(window, cx);
                    return;
                }
                if this.commands.is_confirming()
                    || this.commands.editing.is_some()
                    || this.is_busy()
                {
                    this.cancel_command(window, cx);
                    return;
                }
                this.notice = None;
                this.address_open = false;
                this.suggestion = None;
                this.address.update(cx, |field, cx| {
                    field.set_value(this.path().display().to_string(), window, cx)
                });
                this.filter
                    .update(cx, |field, cx| field.set_value("", window, cx));
                this.focus.focus(window, cx);
                if this.recursive {
                    this.recursive = false;
                    this.refresh(cx);
                } else {
                    this.filter_rows(cx);
                }
                cx.notify();
            }));
        let root = self.install_actions(root, cx);
        let root = self.install_native_actions(root, cx);
        // The navigation row and the sidebar sit directly on the window
        // material. The command bar, the listing and the status bar form the
        // content layer above it.
        let content = v_flex()
            .id("content-layer")
            .flex_1()
            .min_w_0()
            .h_full()
            // Edged as in Explorer, so that the layer reads over the material.
            .when(cfg!(windows), |layer| {
                layer
                    .rounded_tl_lg()
                    .overflow_hidden()
                    .border_t_1()
                    .border_l_1()
                    .border_color(cx.theme().border)
            })
            .bg(crate::surface::content_fill(cx))
            .child(self.tools(cx))
            .children(self.folder_size_banner(cx))
            .children(self.download_banner(cx))
            .children(self.network_banner(cx))
            .children(self.transfers_panel(cx))
            .children(self.command_panel(cx))
            .when_some(self.notice.clone(), |layer, notice| {
                layer.child(
                    h_flex()
                        .id("notice")
                        .test_support()
                        .role(Role::Status)
                        .aria_label(notice.clone())
                        .px_3()
                        .py_1()
                        .gap_2()
                        .child(div().flex_1().min_w_0().text_sm().child(notice))
                        .child(tool("dismiss-notice", "Dismiss", IconName::Close).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.notice = None;
                                cx.notify();
                            }),
                        )),
                )
            })
            .child(contents.cached(StyleRefinement::default().flex_1().min_h_0().w_full()))
            .child(self.status(cx));
        self.search_actions(root, cx)
            .relative()
            .children(self.state_notices_banner(cx))
            .children(self.recovery_banner(cx))
            .child(self.toolbar(cx))
            .when_some(
                self.suggestion.clone().filter(|_| self.address_open),
                |panel, suggestion| {
                    panel.child(
                        Button::new("suggestion")
                            .ghost()
                            .small()
                            .label(suggestion.display().to_string())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.visit(suggestion.clone(), window, cx)
                            })),
                    )
                },
            )
            .child(
                h_flex()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(self.sidebar_visible(), |panel| {
                        panel.child(self.sidebar_view(cx))
                    })
                    .child(content)
                    .when(
                        self.media.open && self.options.layout != Layout::Gallery,
                        |panel| panel.child(self.preview_view(cx)),
                    ),
            )
            .children(self.phase2_overlays(cx))
            .child(measure_pane_width(cx.entity()))
    }
}
