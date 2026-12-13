use crate::{app_state::AppState, browser::Browser};
use folio_core::state::{TabSession, WindowSession};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Icon, Selectable, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        scroll::ScrollableElement,
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};
use std::path::PathBuf;

actions!(
    folio,
    [
        NewTab,
        CloseTab,
        NextTab,
        PreviousTab,
        ToggleSplitPane,
        SwitchPane,
    ]
);

pub fn bind_keys(cx: &mut App) {
    let context = Some("Workspace");
    let mac = cfg!(target_os = "macos");
    cx.bind_keys([
        KeyBinding::new(if mac { "cmd-t" } else { "ctrl-t" }, NewTab, context),
        KeyBinding::new(if mac { "cmd-w" } else { "ctrl-w" }, CloseTab, context),
        KeyBinding::new("ctrl-tab", NextTab, context),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, context),
        KeyBinding::new(
            if mac { "cmd-\\" } else { "ctrl-\\" },
            ToggleSplitPane,
            context,
        ),
        KeyBinding::new("f6", SwitchPane, context),
    ]);
}

struct Tab {
    primary: Entity<Browser>,
    secondary: Option<Entity<Browser>>,
    active_pane: usize,
    _subscriptions: Vec<Subscription>,
}

impl Tab {
    fn active_view(&self) -> &Entity<Browser> {
        if self.active_pane == 1
            && let Some(secondary) = &self.secondary
        {
            return secondary;
        }
        &self.primary
    }

    fn is_busy(&self, cx: &App) -> bool {
        self.primary.read(cx).is_busy()
            || self
                .secondary
                .as_ref()
                .is_some_and(|pane| pane.read(cx).is_busy())
    }

    fn deactivate(&self, cx: &mut App) {
        self.primary.update(cx, |view, _| view.deactivate());
        if let Some(secondary) = &self.secondary {
            secondary.update(cx, |view, _| view.deactivate());
        }
    }

    fn to_session(&self, cx: &App) -> TabSession {
        TabSession {
            primary: self.primary.read(cx).pane_session(),
            secondary: self.secondary.as_ref().map(|p| p.read(cx).pane_session()),
            active_pane: self.active_pane,
        }
    }
}

pub struct Workspace {
    home: PathBuf,
    tabs: Vec<Tab>,
    active: usize,
}

impl Workspace {
    pub fn reveal(&self, name: std::ffi::OsString, cx: &mut App) {
        self.tabs[self.active]
            .active_view()
            .update(cx, |view, _| view.reveal(name));
    }

    pub fn new(home: PathBuf, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut workspace = Self {
            home,
            tabs: Vec::new(),
            active: 0,
        };
        workspace.insert(path, window, cx);
        workspace.install_close_handler(window, cx);
        workspace
    }

    pub fn from_session(
        home: PathBuf,
        session: WindowSession,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut workspace = Self {
            home: home.clone(),
            tabs: Vec::new(),
            active: 0,
        };
        for tab_session in session.tabs {
            let primary =
                cx.new(|cx| Browser::from_session(home.clone(), tab_session.primary, window, cx));
            let mut subs =
                vec![
                    cx.subscribe(&primary, |this, _, _: &crate::browser::TabChanged, cx| {
                        this.persist_session(false, cx);
                        cx.notify();
                    }),
                ];
            let secondary = tab_session.secondary.map(|sec| {
                let pane = cx.new(|cx| Browser::from_session(home.clone(), sec, window, cx));
                subs.push(
                    cx.subscribe(&pane, |this, _, _: &crate::browser::TabChanged, cx| {
                        this.persist_session(false, cx);
                        cx.notify();
                    }),
                );
                pane
            });
            let active_pane = if secondary.is_some() && tab_session.active_pane == 1 {
                1
            } else {
                0
            };
            workspace.tabs.push(Tab {
                primary,
                secondary,
                active_pane,
                _subscriptions: subs,
            });
        }
        if workspace.tabs.is_empty() {
            workspace.insert(home, window, cx);
        } else {
            let idx = session.active_tab.min(workspace.tabs.len() - 1);
            workspace.activate(idx, window, cx);
        }
        workspace.install_close_handler(window, cx);
        workspace
    }

    fn install_close_handler(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            handle.upgrade().is_none_or(|workspace| {
                let closable = workspace.read(cx).closable(cx);
                if closable {
                    let snapshot = workspace.read(cx).window_session(cx);
                    AppState::save_session(vec![snapshot], true, cx);
                }
                closable
            })
        });
    }

    pub fn window_session(&self, cx: &App) -> WindowSession {
        WindowSession {
            tabs: self.tabs.iter().map(|tab| tab.to_session(cx)).collect(),
            active_tab: self.active,
        }
    }

    fn persist_session(&self, clean: bool, cx: &mut App) {
        let snapshot = self.window_session(cx);
        AppState::save_session(vec![snapshot], clean, cx);
    }

    fn closable(&self, cx: &App) -> bool {
        self.tabs.iter().all(|tab| !tab.is_busy(cx))
    }

    fn insert(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| Browser::new(self.home.clone(), path, window, cx));
        let subscription = cx.subscribe(&view, |this, _, _: &crate::browser::TabChanged, cx| {
            this.persist_session(false, cx);
            cx.notify();
        });
        self.tabs.push(Tab {
            primary: view,
            secondary: None,
            active_pane: 0,
            _subscriptions: vec![subscription],
        });
        self.activate(self.tabs.len() - 1, window, cx);
        self.persist_session(false, cx);
    }

    fn duplicate_location(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let path = self.tabs[self.active]
            .active_view()
            .read(cx)
            .path()
            .to_owned();
        self.insert(path, window, cx);
    }

    fn toggle_split_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = &mut self.tabs[self.active];
        if tab.secondary.is_some() {
            if let Some(sec) = tab.secondary.take() {
                sec.update(cx, |v, _| v.deactivate());
            }
            tab.active_pane = 0;
            tab.primary.update(cx, |v, cx| v.activate(window, cx));
        } else {
            let path = tab.primary.read(cx).path().to_owned();
            let home = self.home.clone();
            let pane = cx.new(|cx| Browser::new(home, path, window, cx));
            let sub = cx.subscribe(&pane, |this, _, _: &crate::browser::TabChanged, cx| {
                this.persist_session(false, cx);
                cx.notify();
            });
            tab.secondary = Some(pane);
            tab._subscriptions.push(sub);
            tab.active_pane = 1;
            if let Some(sec) = &tab.secondary {
                sec.update(cx, |v, cx| v.activate(window, cx));
            }
        }
        self.persist_session(false, cx);
        cx.notify();
    }

    fn focus_pane(&mut self, pane_index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let tab = &mut self.tabs[self.active];
        if pane_index == 1 && tab.secondary.is_none() {
            return;
        }
        tab.active_pane = pane_index;
        tab.active_view()
            .clone()
            .update(cx, |view, cx| view.activate(window, cx));
        self.persist_session(false, cx);
        cx.notify();
    }

    fn switch_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = &self.tabs[self.active];
        if tab.secondary.is_some() {
            let next = if tab.active_pane == 0 { 1 } else { 0 };
            self.focus_pane(next, window, cx);
        }
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index != self.active
            && let Some(previous) = self.tabs.get(self.active)
        {
            previous.deactivate(cx);
        }
        self.active = index;
        self.tabs[index]
            .active_view()
            .clone()
            .update(cx, |view, cx| view.activate(window, cx));
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs[self.active].is_busy(cx) {
            return;
        }
        if self.tabs.len() == 1 {
            self.persist_session(true, cx);
            window.remove_window();
            return;
        }
        self.tabs.remove(self.active);
        self.activate(self.active.min(self.tabs.len() - 1), window, cx);
        self.persist_session(false, cx);
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut strip = h_flex().id("tabs").gap_1().min_w_0().flex_1();
        for (index, tab) in self.tabs.iter().enumerate() {
            let view = tab.active_view().read(cx);
            let path = view.path();
            let title = path
                .file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy();
            let title = if tab.is_busy(cx) {
                format!("{title} …")
            } else {
                title.into_owned()
            };
            strip = strip.child(
                Button::new(("tab", tab.primary.entity_id()))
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
        let active_tab = &self.tabs[self.active];
        let split_open = active_tab.secondary.is_some();
        let active_pane = active_tab.active_pane;
        let theme = cx.theme();
        let primary_view = active_tab.primary.clone();
        let secondary_view = active_tab.secondary.clone();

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
            .on_action(cx.listener(|this, _: &ToggleSplitPane, window, cx| {
                this.toggle_split_pane(window, cx)
            }))
            .on_action(cx.listener(|this, _: &SwitchPane, window, cx| this.switch_pane(window, cx)))
            .child(
                h_flex()
                    .w_full()
                    .gap_1()
                    .px_3()
                    .py_1()
                    .bg(theme.muted)
                    .flex_shrink_0()
                    .child(strip.overflow_x_scrollbar())
                    .child(
                        Button::new("split-pane")
                            .ghost()
                            .small()
                            .selected(split_open)
                            .icon(Icon::new(IconName::Columns3))
                            .accessibility_label("Toggle split pane")
                            .tooltip("Toggle split pane")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_split_pane(window, cx)
                            })),
                    )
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
                h_flex()
                    .min_h_0()
                    .flex_1()
                    .w_full()
                    .child(
                        div()
                            .id("pane-primary")
                            .min_h_0()
                            .min_w_0()
                            .flex_1()
                            .h_full()
                            .when(split_open && active_pane == 0, |el| {
                                el.border_t_2().border_color(theme.primary)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    if this.tabs[this.active].active_pane != 0 {
                                        this.focus_pane(0, window, cx);
                                    }
                                }),
                            )
                            .child(primary_view),
                    )
                    .when_some(secondary_view, |row, sec| {
                        row.child(
                            div()
                                .id("pane-secondary")
                                .min_h_0()
                                .min_w_0()
                                .flex_1()
                                .h_full()
                                .border_l_1()
                                .border_color(theme.border)
                                .when(active_pane == 1, |el| {
                                    el.border_t_2().border_color(theme.primary)
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        if this.tabs[this.active].active_pane != 1 {
                                            this.focus_pane(1, window, cx);
                                        }
                                    }),
                                )
                                .child(sec),
                        )
                    }),
            )
    }
}
