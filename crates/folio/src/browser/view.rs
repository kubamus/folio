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

use super::Browser;

actions!(
    folio,
    [
        Back,
        Forward,
        ParentFolder,
        HomeFolder,
        Refresh,
        NewWindow,
        CloseWindow,
        EditAddress,
        FilterFolder,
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
        KeyBinding::new(if mac { "cmd-w" } else { "ctrl-w" }, CloseWindow, browser),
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
        KeyBinding::new("up", PreviousRow, list),
        KeyBinding::new("down", NextRow, list),
        KeyBinding::new("home", FirstRow, list),
        KeyBinding::new("end", LastRow, list),
        KeyBinding::new("enter", OpenSelected, list),
    ]);
}

fn focus_input(input: &Entity<InputState>, window: &mut Window, cx: &mut App) {
    input.update(cx, |input, cx| {
        input.focus(window, cx);
        input.select_all(window, cx);
    });
}

fn tool(id: &'static str, label: &'static str, icon: IconName) -> Button {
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
        self.filter_rows(cx);
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .w_full()
            .flex_shrink_0()
            .px_3()
            .py_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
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
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.address)
                        .id("address")
                        .small()
                        .aria_label("Folder path"),
                ),
            )
            .child(
                tool("refresh", "Refresh", IconName::RefreshCw)
                    .on_click(cx.listener(|this, _, window, cx| this.load(window, cx))),
            )
            .child(
                div().w_48().child(
                    Input::new(&self.filter)
                        .id("filter")
                        .small()
                        .cleanable(true)
                        .prefix(Icon::new(IconName::Search).small())
                        .aria_label("Filter this folder"),
                ),
            )
    }

    fn row(&self, position: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let id = self.rows[position];
        let entry = self.directory.entry(id);
        let selected = Some(position) == self.cursor;
        let name = SharedString::from(entry.name().to_string_lossy().into_owned());
        let (icon, kind) = match entry.kind() {
            EntryKind::Folder => (IconName::Folder, "Folder"),
            EntryKind::File => (IconName::File, "File"),
            EntryKind::Link => (IconName::Link, "Link"),
            EntryKind::Other => (IconName::File, "Other"),
        };
        let theme = cx.theme();
        let hover = theme.muted;
        let tint = if selected {
            theme.primary_foreground
        } else {
            theme.muted_foreground
        };
        h_flex()
            .id(("entry", id))
            .test_support()
            .role(Role::ListBoxOption)
            .aria_label(name.clone())
            .aria_selected(selected)
            .w_full()
            .h_8()
            .px_3()
            .gap_2()
            .text_sm()
            .when(selected, |row| {
                row.aria_active_descendant()
                    .bg(theme.primary)
                    .text_color(theme.primary_foreground)
            })
            .when(!selected, |row| row.hover(move |row| row.bg(hover)))
            .child(Icon::new(icon).small().text_color(tint))
            .child(div().flex_1().min_w_0().truncate().child(name))
            .child(div().w_24().text_color(tint).child(kind))
            .on_click(cx.listener(move |this, click: &ClickEvent, window, cx| {
                // A background sort can finish between pointer down and up.
                if this.rows.get(position) != Some(&id) {
                    return;
                }
                this.focus.focus(window, cx);
                this.select(position, cx);
                if click.click_count() == 2 {
                    this.open_selected(window, cx);
                }
            }))
    }

    fn file_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = div()
            .id("files")
            .test_support()
            .key_context("FileList")
            .track_focus(&self.focus)
            .focus_visible(|style| style.border_1().border_color(cx.theme().ring))
            .role(Role::ListBox)
            .aria_label("Files")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .on_action(cx.listener(|this, _: &PreviousRow, _, cx| {
                this.select(this.cursor.map_or(0, |row| row.saturating_sub(1)), cx);
            }))
            .on_action(cx.listener(|this, _: &NextRow, _, cx| {
                this.select(this.cursor.map_or(0, |row| row + 1), cx);
            }))
            .on_action(cx.listener(|this, _: &FirstRow, _, cx| this.select(0, cx)))
            .on_action(cx.listener(|this, _: &LastRow, _, cx| this.select(usize::MAX, cx)))
            .on_action(
                cx.listener(|this, _: &OpenSelected, window, cx| this.open_selected(window, cx)),
            );

        if self.rows.is_empty() {
            let message = if let Some(error) = &self.error {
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
            panel = panel.child(
                h_flex()
                    .size_full()
                    .justify_center()
                    .p_4()
                    .text_color(cx.theme().muted_foreground)
                    .child(message.to_owned()),
            );
        } else {
            panel = panel
                .child(
                    uniform_list(
                        "file-rows",
                        self.rows.len(),
                        cx.processor(|this, visible: Range<usize>, _, cx| {
                            visible.map(|row| this.row(row, cx)).collect()
                        }),
                    )
                    .track_scroll(&self.scroll)
                    .size_full(),
                )
                .vertical_scrollbar(&self.scroll);
        }
        panel
    }

    fn status(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.rows.len();
        let label = if self.error.is_some() {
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
            .py_2()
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
            .child(
                Checkbox::new("show-hidden")
                    .small()
                    .label("Show hidden files")
                    .checked(self.show_hidden)
                    .on_change(cx.listener(|this, _, _, cx| this.toggle_hidden(cx))),
            )
    }
}

impl Render for Browser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("Folio")
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &Back, window, cx| this.back(window, cx)))
            .on_action(cx.listener(|this, _: &Forward, window, cx| this.forward(window, cx)))
            .on_action(cx.listener(|this, _: &ParentFolder, window, cx| this.up(window, cx)))
            .on_action(cx.listener(|this, _: &HomeFolder, window, cx| {
                this.visit(this.home.clone(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &Refresh, window, cx| this.load(window, cx)))
            .on_action(cx.listener(|this, _: &NewWindow, _, cx| {
                crate::open_browser(this.home.clone(), this.history.path().to_owned(), cx);
            }))
            .on_action(cx.listener(|_, _: &CloseWindow, window, _| window.remove_window()))
            .on_action(cx.listener(|this, _: &EditAddress, window, cx| {
                focus_input(&this.address, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FilterFolder, window, cx| {
                focus_input(&this.filter, window, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleHidden, _, cx| this.toggle_hidden(cx)))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                this.address.update(cx, |input, cx| {
                    input.set_value(this.history.path().display().to_string(), window, cx)
                });
                this.filter
                    .update(cx, |input, cx| input.set_value("", window, cx));
                this.focus.focus(window, cx);
                this.filter_rows(cx);
            }))
            .child(self.toolbar(cx))
            .child(self.file_list(cx))
            .child(self.status(cx))
    }
}
