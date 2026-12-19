use crate::{app_state::AppState, browser::Browser, surface};
use folio_core::state::{TabSession, WindowSession};
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Icon, Selectable, Sizable, TitleBar,
        button::{Button, ButtonVariants},
        h_flex, v_flex,
    },
    prelude::FluentBuilder,
    *,
};
use std::path::{Path, PathBuf};

actions!(
    folio,
    [
        NewTab,
        CloseTab,
        NextTab,
        PreviousTab,
        ToggleSplitPane,
        SwitchPane,
        Quit,
    ]
);

/// Height of a tab. The title bar is taller, and the tab sits at its bottom.
const TAB_HEIGHT: Rems = rems(1.875);

/// Shown in the pane of a tab that cannot close yet.
const BUSY_TAB_NOTICE: &str = "Finish or cancel the current operation before closing this tab.";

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
    // Windows and Linux quit by closing the last window.
    if mac {
        cx.bind_keys([KeyBinding::new("cmd-q", Quit, None)]);
    }
}

/// Every open [`Workspace`]. The window root is not the workspace (GPUI Kit
/// wraps it), so windows cannot be asked for their workspace later.
#[derive(Default)]
struct OpenWorkspaces(Vec<WeakEntity<Workspace>>);

impl Global for OpenWorkspaces {}

/// Whether any open window is in the middle of an operation, which refuses
/// both closing that window and quitting.
pub(crate) fn any_window_busy(cx: &App) -> bool {
    cx.try_global::<OpenWorkspaces>().is_some_and(|open| {
        open.0
            .iter()
            .filter_map(WeakEntity::upgrade)
            .any(|workspace| !workspace.read(cx).closable(cx))
    })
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
    /// Identifies this window in the saved session, which holds every window.
    window_id: WindowId,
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
            window_id: window.window_handle().window_id(),
            tabs: Vec::new(),
            active: 0,
        };
        workspace.insert(path, window, cx);
        workspace.install_close_handler(window, cx);
        workspace.register_as_open(cx);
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
            window_id: window.window_handle().window_id(),
            tabs: Vec::new(),
            active: 0,
        };
        for tab_session in session.tabs {
            let primary =
                cx.new(|cx| Browser::from_session(home.clone(), tab_session.primary, window, cx));
            let mut subs =
                vec![
                    cx.subscribe(&primary, |this, _, _: &crate::browser::TabChanged, cx| {
                        this.persist_session(cx);
                        cx.notify();
                    }),
                ];
            let secondary = tab_session.secondary.map(|sec| {
                let pane = cx.new(|cx| Browser::from_session(home.clone(), sec, window, cx));
                subs.push(
                    cx.subscribe(&pane, |this, _, _: &crate::browser::TabChanged, cx| {
                        this.persist_session(cx);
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
        workspace.register_as_open(cx);
        workspace
    }

    /// Lists this workspace in [`any_window_busy`] until it is released.
    fn register_as_open(&self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        cx.default_global::<OpenWorkspaces>().0.push(this);
        let entity_id = cx.entity_id();
        cx.on_release(move |_, cx| {
            cx.default_global::<OpenWorkspaces>()
                .0
                .retain(|open| open.entity_id() != entity_id);
        })
        .detach();
    }

    fn install_close_handler(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            // Every change to the window is already in the saved session, which
            // keeps the last window's state when it closes (see
            // `handle_window_closed`).
            handle
                .upgrade()
                .is_none_or(|workspace| workspace.read(cx).closable(cx))
        });
    }

    /// The panes of the active tab, active pane first. For tests.
    #[cfg(test)]
    pub(crate) fn active_tab_panes(&self) -> Vec<Entity<Browser>> {
        let tab = &self.tabs[self.active];
        let mut panes = vec![tab.active_view().clone()];
        if let Some(secondary) = &tab.secondary {
            if tab.active_pane == 0 {
                panes.push(secondary.clone());
            } else {
                panes.push(tab.primary.clone());
            }
        }
        panes
    }

    pub fn window_session(&self, cx: &App) -> WindowSession {
        WindowSession {
            tabs: self.tabs.iter().map(|tab| tab.to_session(cx)).collect(),
            active_tab: self.active,
        }
    }

    /// Reports this window's tabs to the shared state, which saves every
    /// open window together.
    fn persist_session(&self, cx: &mut App) {
        let snapshot = self.window_session(cx);
        AppState::set_window_session(self.window_id, snapshot, cx);
    }

    /// Whether the window can close now: no tab is in the middle of an operation.
    pub(crate) fn closable(&self, cx: &App) -> bool {
        self.tabs.iter().all(|tab| !tab.is_busy(cx))
    }

    fn insert(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| Browser::new(self.home.clone(), path, window, cx));
        let subscription = cx.subscribe(&view, |this, _, _: &crate::browser::TabChanged, cx| {
            this.persist_session(cx);
            cx.notify();
        });
        self.tabs.push(Tab {
            primary: view,
            secondary: None,
            active_pane: 0,
            _subscriptions: vec![subscription],
        });
        // Activating the tab reports the new tab list to the saved session.
        self.activate(self.tabs.len() - 1, window, cx);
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
                this.persist_session(cx);
                cx.notify();
            });
            tab.secondary = Some(pane);
            tab._subscriptions.push(sub);
            tab.active_pane = 1;
            if let Some(sec) = &tab.secondary {
                sec.update(cx, |v, cx| v.activate(window, cx));
            }
        }
        self.persist_session(cx);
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
        self.persist_session(cx);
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
        let tab = &self.tabs[index];
        let active_view = tab.active_view().clone();
        // The other pane of a split tab is on screen too, so a restored one
        // must be loaded now. It goes first so the active pane keeps focus.
        let other_view = if tab.active_pane == 0 {
            tab.secondary.clone()
        } else {
            Some(tab.primary.clone())
        };
        if let Some(other_view) = other_view {
            other_view.update(cx, |view, cx| view.load_if_restored(window, cx));
        }
        active_view.update(cx, |view, cx| view.activate(window, cx));
        self.persist_session(cx);
        cx.notify();
    }

    fn index_of(&self, tab_id: EntityId) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| tab.primary.entity_id() == tab_id)
    }

    /// Closes the tab at `index`, which need not be the active one. Closing
    /// the last tab closes the window.
    ///
    /// A tab in the middle of an operation stays open: its pane is shown
    /// with a notice instead, so that the refusal is not silent.
    fn close_tab(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(index) else {
            return;
        };
        if tab.is_busy(cx) {
            self.activate(index, window, cx);
            self.tabs[index]
                .active_view()
                .update(cx, |view, cx| view.show_notice(BUSY_TAB_NOTICE, cx));
            return;
        }
        if self.tabs.len() == 1 {
            // The window's last state stays in the saved session; whether it
            // is dropped depends on whether other windows remain.
            window.remove_window();
            return;
        }
        self.tabs.remove(index);
        if index < self.active {
            // The active tab moved one place towards the start.
            self.active -= 1;
        }
        if index == self.active || self.active >= self.tabs.len() {
            // The tab that was shown is gone, so its neighbor takes over.
            // Activating it also reports the shorter tab list.
            self.activate(self.active.min(self.tabs.len() - 1), window, cx);
        } else {
            self.persist_session(cx);
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(crate) fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    #[cfg(test)]
    pub(crate) fn active_tab_index(&self) -> usize {
        self.active
    }

    /// The identity the tab at `index` is known by in element ids, for tests.
    #[cfg(test)]
    pub(crate) fn tab_id(&self, index: usize) -> EntityId {
        self.tabs[index].primary.entity_id()
    }

    /// The title bar: the tabs from the start, then the new tab button, and
    /// drag space up to the window controls. The bar has no fill of its own,
    /// so the window material shows through.
    fn title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut strip = h_flex()
            .id("tabs")
            .items_end()
            .gap_0p5()
            .min_w_0()
            .flex_shrink(1.)
            .overflow_x_scroll();
        for (index, tab) in self.tabs.iter().enumerate() {
            strip = strip.child(self.tab_item(index, tab, cx));
        }
        TitleBar::new()
            .h_10()
            .bg(surface::chrome_fill(cx))
            .border_b_0()
            .child(
                h_flex()
                    // Laid over the bar instead of inside its flow: the bar
                    // grows to fit what it holds, which would push the window
                    // controls away once the tabs outgrow the window. Out of
                    // the flow, the tabs scroll within the bar's width.
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .items_end()
                    .gap_1()
                    .child(strip)
                    .child(
                        // Over the title bar's drag area, a control that does
                        // not occlude it would start a window move.
                        div()
                            .occlude()
                            .flex_shrink_0()
                            .h(TAB_HEIGHT)
                            .flex()
                            .items_center()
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
                            ),
                    ),
            )
    }

    /// One tab: the folder name, a busy mark, and a close button that shows on
    /// the active tab and while the pointer is over the tab.
    fn tab_item(&self, index: usize, tab: &Tab, cx: &mut Context<Self>) -> impl IntoElement {
        let active = index == self.active;
        let path = tab.active_view().read(cx).path().to_owned();
        let name = folder_name(&path);
        let title = if tab.is_busy(cx) {
            format!("{name} …")
        } else {
            name.clone()
        };
        let tab_id = tab.primary.entity_id();
        let hover_group = SharedString::from(format!("tab-{}", tab_id.as_u64()));
        let hover_fill = surface::hovered_tab_fill(cx);
        let active_fill = active.then(|| surface::active_tab_fill(cx));

        div()
            .id(("tab-slot", tab_id))
            .group(hover_group.clone())
            .relative()
            .occlude()
            .h(TAB_HEIGHT)
            .w(rems(13.75))
            .min_w(rems(6.25))
            .flex_shrink(1.)
            .rounded_tl_md()
            .rounded_tr_md()
            .when_some(active_fill, |slot, fill| slot.bg(fill))
            .when(!active, |slot| {
                slot.hover(move |style| style.bg(hover_fill))
            })
            // Middle click closes a tab, as in a browser.
            .on_aux_click(cx.listener(move |this, click: &ClickEvent, window, cx| {
                if click.is_middle_click()
                    && let Some(index) = this.index_of(tab_id)
                {
                    this.close_tab(index, window, cx);
                }
            }))
            .child(
                Button::new(("tab", tab_id))
                    .ghost()
                    .small()
                    .selected(active)
                    .size_full()
                    .justify_start()
                    .rounded_tl_md()
                    .rounded_tr_md()
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1p5()
                            // Room for the close button.
                            .pr_5()
                            .child(Icon::new(IconName::Folder).small())
                            .child(div().flex_1().min_w_0().truncate().child(title)),
                    )
                    .accessibility_label(name.clone())
                    .tooltip(path.display().to_string())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(index) = this.index_of(tab_id) {
                            this.activate(index, window, cx);
                        }
                    })),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right_1()
                    .flex()
                    .items_center()
                    .when(!active, |close| {
                        close
                            .opacity(0.)
                            .group_hover(hover_group, |style| style.opacity(1.))
                    })
                    .child(
                        Button::new(("close-tab", tab_id))
                            .ghost()
                            .xsmall()
                            .icon(Icon::new(IconName::Close))
                            .accessibility_label(format!("Close tab {name}"))
                            .tooltip("Close tab")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                // The tab under the button must not be activated.
                                cx.stop_propagation();
                                if let Some(index) = this.index_of(tab_id) {
                                    this.close_tab(index, window, cx);
                                }
                            })),
                    ),
            )
    }
}

/// The name a tab shows for its folder: the last part of the path, or the
/// whole path for a root such as `C:\`.
fn folder_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active_tab = &self.tabs[self.active];
        let split_open = active_tab.secondary.is_some();
        let active_pane = active_tab.active_pane;
        let (primary, border) = (cx.theme().primary, cx.theme().border);
        let primary_view = active_tab.primary.clone();
        let secondary_view = active_tab.secondary.clone();

        v_flex()
            .size_full()
            .bg(surface::chrome_fill(cx))
            .key_context("Workspace")
            .on_action(
                cx.listener(|this, _: &NewTab, window, cx| this.duplicate_location(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &CloseTab, window, cx| {
                    this.close_tab(this.active, window, cx)
                }),
            )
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
            .child(self.title_bar(cx))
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
                                el.border_t_2().border_color(primary)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, window, cx| {
                                    if this.tabs[this.active].active_pane != 0 {
                                        this.focus_pane(0, window, cx);
                                    }
                                }),
                            )
                            .child(primary_view.cached(StyleRefinement::default().size_full())),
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
                                .border_color(border)
                                .when(active_pane == 1, |el| el.border_t_2().border_color(primary))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, window, cx| {
                                        if this.tabs[this.active].active_pane != 1 {
                                            this.focus_pane(1, window, cx);
                                        }
                                    }),
                                )
                                .child(sec.cached(StyleRefinement::default().size_full())),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use folio_core::state::SessionState;
    use gpui_kit::{
        AnyWindowHandle, App, AppContext, Bounds, Entity, Global, MouseButton, TestAppContext,
        WindowBounds, WindowOptions, px, size,
        test::{ClickOptions, TestQueryExt, TestWindowExt},
    };
    use tempfile::tempdir;

    use super::Workspace;
    use crate::app_state::{AppState, LoadedState};

    async fn open_workspace(
        path: &Path,
        cx: &mut TestAppContext,
    ) -> (AnyWindowHandle, Entity<Workspace>) {
        let path = path.to_owned();
        let opened = cx
            .update(|cx| {
                gpui_kit::init(cx);
                super::bind_keys(cx);
                crate::browser::bind_keys(cx);
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(900.), px(520.)),
                    ))),
                    ..Default::default()
                };
                gpui_kit::open_window(options, cx, move |window, cx| {
                    cx.new(|cx| Workspace::new(path.clone(), path, window, cx))
                })
            })
            .await
            .unwrap();
        cx.run_until_parked();
        opened
    }

    fn saved_session(folder: &Path) -> SessionState {
        folio_core::store::read_document(folder).unwrap()
    }

    fn tab_locations(session: &SessionState) -> Vec<Vec<String>> {
        session
            .windows
            .iter()
            .map(|window| {
                window
                    .tabs
                    .iter()
                    .map(|tab| {
                        let path = tab.primary.active_path().unwrap();
                        path.file_name().unwrap().to_string_lossy().into_owned()
                    })
                    .collect()
            })
            .collect()
    }

    #[gpui_kit::test]
    async fn every_open_window_is_saved_and_closing_windows_follows_the_session_rules(
        cx: &mut TestAppContext,
    ) {
        let root = tempdir().unwrap();
        let state_folder = tempdir().unwrap();
        let (first_dir, second_dir) = (root.path().join("first"), root.path().join("second"));
        fs::create_dir(&first_dir).unwrap();
        fs::create_dir(&second_dir).unwrap();
        let loaded = LoadedState::read(Some(state_folder.path().to_owned()));
        cx.update(|cx| {
            AppState::install(loaded, cx);
            cx.on_window_closed(crate::handle_window_closed).detach();
        });
        let (first, _) = open_workspace(&first_dir, cx).await;
        let (second, _) = open_workspace(&second_dir, cx).await;
        cx.update(AppState::resume_session_saving);

        // A change in the second window must not drop the first window's tabs.
        cx.update_window(second, |_, window, cx| {
            window.press(
                if cfg!(target_os = "macos") {
                    "cmd-t"
                } else {
                    "ctrl-t"
                },
                cx,
            )
        })
        .unwrap();
        cx.update(AppState::flush).await;
        let session = saved_session(state_folder.path());
        assert_eq!(
            tab_locations(&session),
            [vec!["first"], vec!["second", "second"]]
        );
        assert!(!session.clean_shutdown, "the app is still running");

        // Closing a window while another remains forgets only that window.
        cx.update_window(first, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        cx.update(AppState::flush).await;
        let session = saved_session(state_folder.path());
        assert_eq!(tab_locations(&session), [vec!["second", "second"]]);
        assert!(!session.clean_shutdown);

        // The last window stays in the session, which now says the app quit.
        cx.update_window(second, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        let session = saved_session(state_folder.path());
        assert_eq!(tab_locations(&session), [vec!["second", "second"]]);
        assert!(session.clean_shutdown);
    }

    #[gpui_kit::test]
    async fn the_quit_action_saves_every_window_as_a_clean_shutdown(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        let state_folder = tempdir().unwrap();
        let loaded = LoadedState::read(Some(state_folder.path().to_owned()));
        cx.update(|cx| {
            AppState::install(loaded, cx);
            cx.on_window_closed(crate::handle_window_closed).detach();
        });
        open_workspace(root.path(), cx).await;
        cx.update(AppState::resume_session_saving);
        cx.update(AppState::flush).await;
        assert!(!saved_session(state_folder.path()).clean_shutdown);

        cx.update(|cx| crate::quit_after_saving(record_quit, cx));
        cx.run_until_parked();

        let session = saved_session(state_folder.path());
        assert!(session.clean_shutdown);
        assert_eq!(session.windows.len(), 1);
    }

    struct QuitCalled;
    impl Global for QuitCalled {}

    fn record_quit(cx: &mut App) {
        cx.set_global(QuitCalled);
    }

    fn quit_was_called(cx: &mut TestAppContext) -> bool {
        cx.update(|cx| cx.has_global::<QuitCalled>())
    }

    /// Opens a workspace the way the app does, with the Quit action installed.
    async fn open_with_quit_action(
        state_folder: &Path,
        cx: &mut TestAppContext,
    ) -> (AnyWindowHandle, Entity<Workspace>, tempfile::TempDir) {
        let root = tempdir().unwrap();
        let loaded = LoadedState::read(Some(state_folder.to_owned()));
        cx.update(|cx| {
            AppState::install(loaded, cx);
            crate::install_quit_action(record_quit, cx);
        });
        let (window, workspace) = open_workspace(root.path(), cx).await;
        cx.update(AppState::resume_session_saving);
        cx.update(AppState::flush).await;
        (window, workspace, root)
    }

    fn dispatch_quit(window: AnyWindowHandle, cx: &mut TestAppContext) {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.dispatch_action(Box::new(super::Quit), cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    async fn quit_is_refused_while_any_window_runs_an_operation(cx: &mut TestAppContext) {
        let state_folder = tempdir().unwrap();
        let (window, workspace, _root) = open_with_quit_action(state_folder.path(), cx).await;
        assert!(
            window.downcast::<Workspace>().is_none(),
            "the window root is not the workspace, so windows cannot be asked for it"
        );
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_tab_panes()[0].clone());
        pane.update(cx, |pane, cx| pane.start_unfinishing_operation_for_test(cx));

        dispatch_quit(window, cx);
        cx.update(AppState::flush).await;

        assert!(!quit_was_called(cx), "the app stays open");
        assert!(!saved_session(state_folder.path()).clean_shutdown);
    }

    #[gpui_kit::test]
    async fn quit_after_saving_quits_when_every_window_is_idle(cx: &mut TestAppContext) {
        let state_folder = tempdir().unwrap();
        let (window, _workspace, _root) = open_with_quit_action(state_folder.path(), cx).await;

        dispatch_quit(window, cx);

        assert!(quit_was_called(cx));
        assert!(saved_session(state_folder.path()).clean_shutdown);
    }

    #[gpui_kit::test]
    async fn an_operation_that_starts_during_the_save_cancels_the_quit(cx: &mut TestAppContext) {
        let state_folder = tempdir().unwrap();
        let (_window, workspace, _root) = open_with_quit_action(state_folder.path(), cx).await;
        let pane = workspace.read_with(cx, |workspace, _| workspace.active_tab_panes()[0].clone());

        // The save is under way (not yet awaited) when the operation starts.
        cx.update(|cx| crate::quit_after_saving(record_quit, cx));
        pane.update(cx, |pane, cx| pane.start_unfinishing_operation_for_test(cx));
        cx.run_until_parked();
        cx.update(AppState::flush).await;

        assert!(!quit_was_called(cx));
        assert!(!saved_session(state_folder.path()).clean_shutdown);
    }

    fn new_tab_key() -> &'static str {
        if cfg!(target_os = "macos") {
            "cmd-t"
        } else {
            "ctrl-t"
        }
    }

    /// Opens `count` extra tabs; the last one opened is the active tab.
    fn open_extra_tabs(window: AnyWindowHandle, count: usize, cx: &mut TestAppContext) {
        for _ in 0..count {
            cx.update_window(window, |_, window, cx| window.press(new_tab_key(), cx))
                .unwrap();
        }
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }

    #[gpui_kit::test]
    async fn the_new_tab_button_follows_the_last_tab_and_window_controls_stay_right(
        cx: &mut TestAppContext,
    ) {
        let root = tempdir().unwrap();
        let (window, _) = open_workspace(root.path(), cx).await;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let new_tab = window.find("new-tab").bounds();
            assert!(
                new_tab.right() < window.viewport_size().width / 2.,
                "the new tab button at {new_tab:?} is not beside the tabs"
            );
            assert!(
                new_tab.bottom() <= px(48.),
                "the new tab button at {new_tab:?} is not in the title bar"
            );
            for id in ["split-pane", "close-tab"] {
                assert!(window.try_find(id).is_none(), "{id} should be gone");
            }
            if !cfg!(target_os = "macos") {
                // The window's own buttons are the rightmost things in the bar.
                let close = window.find("close").bounds();
                assert!(close.left() > new_tab.right());
                assert!(close.right() <= window.viewport_size().width);
            }
        })
        .unwrap();
    }

    #[gpui_kit::test]
    async fn many_tabs_scroll_instead_of_pushing_the_tab_controls_off_screen(
        cx: &mut TestAppContext,
    ) {
        let root = tempdir().unwrap();
        let (window, _) = open_workspace(root.path(), cx).await;
        open_extra_tabs(window, 14, cx);
        cx.update_window(window, |_, window, _| {
            let width = window.viewport_size().width;
            let mut ids = vec!["new-tab"];
            if !cfg!(target_os = "macos") {
                ids.extend(["minimize", "maximize", "close"]);
            }
            for id in ids {
                let bounds = window.find(id).bounds();
                assert!(bounds.right() <= width, "{id} at {bounds:?} is off screen");
            }
        })
        .unwrap();
    }

    #[gpui_kit::test]
    async fn a_tab_is_closed_by_its_own_button_without_becoming_the_active_tab(
        cx: &mut TestAppContext,
    ) {
        let root = tempdir().unwrap();
        let (window, workspace) = open_workspace(root.path(), cx).await;
        open_extra_tabs(window, 2, cx);
        let (first_tab, active_tab) = workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                (workspace.tab_count(), workspace.active_tab_index()),
                (3, 2)
            );
            (workspace.tab_id(0), workspace.tab_id(2))
        });

        cx.update_window(window, |_, window, cx| {
            window.click(("close-tab", first_tab), cx)
        })
        .unwrap();
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.tab_count(), 2, "the clicked tab is closed");
            assert_eq!(
                workspace.tab_id(workspace.active_tab_index()),
                active_tab,
                "closing another tab leaves the active tab as it was"
            );
        });
    }

    #[gpui_kit::test]
    async fn the_close_button_of_the_active_tab_hands_over_to_its_neighbor(
        cx: &mut TestAppContext,
    ) {
        let root = tempdir().unwrap();
        let (window, workspace) = open_workspace(root.path(), cx).await;
        open_extra_tabs(window, 1, cx);
        let (first_tab, second_tab) = workspace.read_with(cx, |workspace, _| {
            (workspace.tab_id(0), workspace.tab_id(1))
        });

        cx.update_window(window, |_, window, cx| {
            window.click(("close-tab", second_tab), cx)
        })
        .unwrap();
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.tab_count(), 1);
            assert_eq!(workspace.tab_id(workspace.active_tab_index()), first_tab);
        });
    }

    #[gpui_kit::test]
    async fn a_middle_click_closes_a_tab(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        let (window, workspace) = open_workspace(root.path(), cx).await;
        open_extra_tabs(window, 1, cx);
        let first_tab = workspace.read_with(cx, |workspace, _| workspace.tab_id(0));

        cx.update_window(window, |_, window, cx| {
            window.click_with_options(
                ("tab", first_tab),
                ClickOptions::new().with_button(MouseButton::Middle),
                cx,
            )
        })
        .unwrap();
        cx.run_until_parked();

        workspace.read_with(cx, |workspace, _| assert_eq!(workspace.tab_count(), 1));
    }

    #[gpui_kit::test]
    async fn closing_the_last_tab_closes_the_window(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        let (window, workspace) = open_workspace(root.path(), cx).await;
        let only_tab = workspace.read_with(cx, |workspace, _| workspace.tab_id(0));

        cx.update_window(window, |_, window, cx| {
            window.click(("close-tab", only_tab), cx)
        })
        .unwrap();
        cx.run_until_parked();

        assert!(
            cx.update_window(window, |_, _, _| ()).is_err(),
            "the window should be gone"
        );
    }

    #[gpui_kit::test]
    async fn a_busy_tab_stays_open_and_says_why(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        let (window, workspace) = open_workspace(root.path(), cx).await;
        open_extra_tabs(window, 1, cx);
        let first_tab = workspace.read_with(cx, |workspace, _| workspace.tab_id(0));
        workspace.update(cx, |workspace, cx| {
            workspace.tabs[0]
                .active_view()
                .update(cx, |view, cx| view.start_unfinishing_operation_for_test(cx));
        });

        cx.update_window(window, |_, window, cx| {
            window.click(("close-tab", first_tab), cx)
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();

        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.tab_count(), 2, "the busy tab is not closed");
            assert_eq!(workspace.active_tab_index(), 0, "it is shown instead");
        });
        cx.update_window(window, |_, window, _| {
            assert_eq!(
                window.find("notice").label(),
                Some(super::BUSY_TAB_NOTICE),
                "the refusal is visible"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    async fn a_split_pane_lays_out_for_its_own_width_and_not_the_windows(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        let (window, _) = open_workspace(root.path(), cx).await;
        let sort_menus = |cx: &mut TestAppContext| {
            // The first frame measures the panes and the second draws them.
            for _ in 0..2 {
                cx.run_until_parked();
                cx.update_window(window, |_, window, cx| window.render_frame(cx))
                    .unwrap();
            }
            cx.update_window(window, |_, window, _| {
                window.find_all_by_label("Sort").len()
            })
            .unwrap()
        };
        // The 900 px window has room for every command in its one pane.
        assert_eq!(sort_menus(cx), 1);
        cx.update_window(window, |_, window, cx| {
            window.press(
                if cfg!(target_os = "macos") {
                    "cmd-\\"
                } else {
                    "ctrl-\\"
                },
                cx,
            )
        })
        .unwrap();
        // Each half is too narrow for the optional tools, though the window
        // is not.
        assert_eq!(sort_menus(cx), 0);
    }
}
