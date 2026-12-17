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
        Quit,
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

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs[self.active].is_busy(cx) {
            return;
        }
        if self.tabs.len() == 1 {
            // The window's last state stays in the saved session; whether it
            // is dropped depends on whether other windows remain.
            window.remove_window();
            return;
        }
        self.tabs.remove(self.active);
        // Activating the next tab reports the shorter tab list.
        self.activate(self.active.min(self.tabs.len() - 1), window, cx);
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

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use folio_core::state::SessionState;
    use gpui_kit::{
        AnyWindowHandle, App, AppContext, Bounds, Entity, Global, TestAppContext, WindowBounds,
        WindowOptions, px, size, test::TestWindowExt,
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
}
