use crate::browser::Browser;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Icon, Selectable, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        scroll::ScrollableElement,
        v_flex,
    },
    *,
};
use std::path::PathBuf;

actions!(folio, [NewTab, CloseTab, NextTab, PreviousTab]);

pub fn bind_keys(cx: &mut App) {
    let context = Some("Workspace");
    let mac = cfg!(target_os = "macos");
    cx.bind_keys([
        KeyBinding::new(if mac { "cmd-t" } else { "ctrl-t" }, NewTab, context),
        KeyBinding::new(if mac { "cmd-w" } else { "ctrl-w" }, CloseTab, context),
        KeyBinding::new("ctrl-tab", NextTab, context),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, context),
    ]);
}

struct Tab {
    view: Entity<Browser>,
    _subscription: Subscription,
}

pub struct Workspace {
    home: PathBuf,
    tabs: Vec<Tab>,
    active: usize,
}

impl Workspace {
    pub fn reveal(&self, name: std::ffi::OsString, cx: &mut App) {
        self.tabs[self.active]
            .view
            .update(cx, |view, _| view.reveal(name));
    }
    pub fn new(home: PathBuf, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut workspace = Self {
            home,
            tabs: Vec::new(),
            active: 0,
        };
        workspace.insert(path, window, cx);
        let handle = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            handle
                .upgrade()
                .is_none_or(|workspace| workspace.read(cx).closable(cx))
        });
        workspace
    }

    fn closable(&self, cx: &App) -> bool {
        self.tabs.iter().all(|tab| !tab.view.read(cx).is_busy())
    }

    fn insert(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| Browser::new(self.home.clone(), path, window, cx));
        let subscription = cx.subscribe(&view, |_, _, _: &crate::browser::TabChanged, cx| {
            cx.notify()
        });
        self.tabs.push(Tab {
            view,
            _subscription: subscription,
        });
        self.activate(self.tabs.len() - 1, window, cx);
    }

    fn duplicate_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.tabs[self.active].view.read(cx).path().to_owned();
        self.insert(path, window, cx);
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index != self.active
            && let Some(previous) = self.tabs.get(self.active)
        {
            previous.view.update(cx, |view, _| view.deactivate());
        }
        self.active = index;
        self.tabs[index]
            .view
            .update(cx, |view, cx| view.activate(window, cx));
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs[self.active].view.read(cx).is_busy() {
            return;
        }
        if self.tabs.len() == 1 {
            window.remove_window();
            return;
        }
        self.tabs.remove(self.active);
        self.activate(self.active.min(self.tabs.len() - 1), window, cx);
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut strip = h_flex().id("tabs").gap_1().min_w_0().flex_1();
        for (index, tab) in self.tabs.iter().enumerate() {
            let view = tab.view.read(cx);
            let path = view.path();
            let title = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            let title = if view.is_busy() {
                format!("{title} …")
            } else {
                title.into_owned()
            };
            strip = strip.child(
                Button::new(("tab", tab.view.entity_id()))
                    .ghost()
                    .small()
                    .selected(self.active == index)
                    .label(title)
                    .max_w_48()
                    .tooltip(path.display().to_string())
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.activate(index, window, cx)),
                    ),
            );
        }
        v_flex()
            .size_full()
            .key_context("Workspace")
            .on_action(
                cx.listener(|this, _: &NewTab, window, cx| this.duplicate_location(window, cx)),
            )
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| this.close(window, cx)))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| {
                this.activate((this.active + 1) % this.tabs.len(), window, cx)
            }))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| {
                this.activate(
                    (this.active + this.tabs.len() - 1) % this.tabs.len(),
                    window,
                    cx,
                )
            }))
            .child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .px_3()
                    .py_1()
                    .bg(cx.theme().muted)
                    .flex_shrink_0()
                    .child(strip.overflow_x_scrollbar())
                    .child(
                        Button::new("new-tab")
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::Plus))
                            .accessibility_label("New tab")
                            .tooltip("New tab")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.duplicate_location(window, cx)
                            })),
                    )
                    .child(
                        Button::new("close-tab")
                            .ghost()
                            .small()
                            .icon(Icon::new(IconName::Close))
                            .accessibility_label("Close tab")
                            .tooltip("Close tab")
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    ),
            )
            .child(
                div()
                    .min_h_0()
                    .flex_1()
                    .child(self.tabs[self.active].view.clone()),
            )
    }
}
