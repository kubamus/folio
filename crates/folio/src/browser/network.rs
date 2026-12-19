//! Network locations in the browser: saved connections, the "Connect to
//! server" dialog, discovery, and what to show when a folder is slow or the
//! connection is lost.
//!
//! Passwords never reach Folio. Connecting asks Windows or macOS, which show
//! their own sign-in prompt and keep the password in the system credential
//! store (Credential Manager, Keychain).

use std::{
    io,
    path::PathBuf,
    time::{Duration, Instant},
};

use folio_core::network::{Backoff, Connection, ConnectionKind, Reachability};
use folio_platform::NetworkShare;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Icon, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement,
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};

use super::Browser;
use crate::{app_state::AppState, network_service::NetworkService};

/// A folder that has not answered after this long is reported as slow.
const SLOW_AFTER: Duration = Duration::from_secs(2);

/// The "Connect to server" dialog.
pub(super) struct ConnectDialog {
    address: Entity<InputState>,
    error: Option<String>,
    connecting: bool,
    /// Servers found nearby. `None` until a search was started.
    servers: Option<Vec<String>>,
    discovering: bool,
    /// The shares offered by one server.
    shares: Option<(String, Vec<NetworkShare>)>,
    listing_shares: bool,
    work: Option<Task<()>>,
    _subscription: Subscription,
}

/// How the folder being shown is doing: slow, or failing and retried.
#[derive(Default)]
pub(super) struct LocationHealth {
    slow_since: Option<Instant>,
    slow_timer: Option<Task<()>>,
    backoff: Backoff,
    retry: Option<Task<()>>,
    retry_in: Option<Duration>,
}

impl LocationHealth {
    /// A new scan starts: forget the previous attempt's state.
    pub(super) fn reset(&mut self) {
        self.slow_since = None;
        self.slow_timer = None;
        self.retry = None;
        self.retry_in = None;
    }
}

/// `error` with a hint for network and cloud failures.
pub(super) fn folder_error_message(error: &io::Error) -> String {
    format!(
        "Couldn’t read this folder. {}",
        folio_core::explain::explain(error)
    )
}

/// Whether the text looks like a network address even before connecting.
fn looks_like_network_path(path: &std::path::Path) -> bool {
    let text = path.to_string_lossy();
    text.starts_with(r"\\") && !text.starts_with(r"\\?\") || text.starts_with("//")
}

impl Browser {
    // --- The folder being shown ---

    /// Called when a scan starts. After two seconds without a complete answer
    /// the banner offers to stop waiting.
    pub(super) fn watch_scan_for_slowness(&mut self, cx: &mut Context<Self>) {
        self.network.reset();
        self.network.slow_timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.scan.is_some() && !this.directory.is_complete() {
                    this.network.slow_since = Some(Instant::now());
                    cx.notify();
                }
            });
        }));
    }

    /// The scan finished: the folder answered.
    pub(super) fn scan_succeeded(&mut self) {
        self.network.slow_since = None;
        self.network.slow_timer = None;
        self.network.retry = None;
        self.network.retry_in = None;
        self.network.backoff.record(&Reachability::Online {
            latency: Duration::ZERO,
        });
    }

    /// The scan failed. A connection problem is retried automatically, with
    /// growing pauses, until the user navigates away.
    pub(super) fn scan_failed(&mut self, error: &io::Error, cx: &mut Context<Self>) {
        self.network.slow_since = None;
        self.network.slow_timer = None;
        self.error = Some(folder_error_message(error));
        let transient = folio_platform::network_issue(error)
            .is_some_and(folio_platform::NetworkIssue::is_transient);
        if !transient {
            return;
        }
        self.network.backoff.record(&Reachability::TimedOut);
        let delay = self.network.backoff.delay();
        self.network.retry_in = Some(delay);
        self.network.retry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                this.network.retry_in = None;
                this.refresh(cx);
            });
        }));
    }

    fn stop_waiting_for_folder(&mut self, cx: &mut Context<Self>) {
        self.scan = None;
        self.filtering = None;
        self.network.reset();
        self.error = Some("Stopped waiting for this folder.".into());
        cx.notify();
    }

    pub(super) fn retry_folder_now(&mut self, cx: &mut Context<Self>) {
        self.network.reset();
        self.refresh(cx);
    }

    /// The bar shown above the files while the folder is slow or reconnecting.
    pub(super) fn network_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let theme = cx.theme();
        let (message, action_id, action_label, stop): (String, &'static str, &'static str, bool) =
            if self.network.slow_since.is_some() && self.scan.is_some() {
                let place = if looks_like_network_path(self.path()) {
                    "the server"
                } else {
                    "this folder"
                };
                (
                    format!("Still waiting for {place} to answer. You can keep using Folio."),
                    "stop-waiting",
                    "Stop waiting",
                    true,
                )
            } else {
                let delay = self.network.retry_in?;
                (
                    format!(
                        "{} Trying again in about {} seconds.",
                        self.error.clone().unwrap_or_default(),
                        delay.as_secs().max(1)
                    ),
                    "retry-now",
                    "Try now",
                    false,
                )
            };
        Some(
            h_flex()
                .id("network-banner")
                .w_full()
                .px_3()
                .py_1p5()
                .gap_2()
                .items_center()
                .bg(theme.warning.opacity(0.15))
                .border_b_1()
                .border_color(theme.border)
                .child(div().flex_1().min_w_0().text_xs().child(message))
                .child(
                    Button::new(action_id)
                        .outline()
                        .xsmall()
                        .label(action_label)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if stop {
                                this.stop_waiting_for_folder(cx);
                            } else {
                                this.retry_folder_now(cx);
                            }
                        })),
                )
                .into_any_element(),
        )
    }

    // --- Saved connections ---

    pub(super) fn open_connect_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let address = cx.new(|cx| {
            InputState::new(window, cx).placeholder(if cfg!(windows) {
                r"\\server\share  or  smb://server/share"
            } else {
                "smb://server/share"
            })
        });
        let subscription = cx.subscribe_in(
            &address,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.connect_from_dialog(window, cx);
                }
            },
        );
        address.update(cx, |field, cx| field.focus(window, cx));
        self.phase2.connect_dialog = Some(ConnectDialog {
            address,
            error: None,
            connecting: false,
            servers: None,
            discovering: false,
            shares: None,
            listing_shares: false,
            work: None,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn connect_from_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.phase2.connect_dialog.as_mut() else {
            return;
        };
        if dialog.connecting {
            return;
        }
        let text = dialog.address.read(cx).value().to_string();
        match Connection::parse(&text) {
            Ok(connection) => {
                dialog.error = None;
                self.begin_connect(connection, window, cx);
            }
            Err(error) => {
                dialog.error = Some(error.to_string());
                cx.notify();
            }
        }
    }

    /// Ask the operating system to connect, then open the share. The system
    /// shows its own sign-in prompt when it needs one, so the wait can be as
    /// long as the user takes; it happens on a background thread.
    fn begin_connect(
        &mut self,
        connection: Connection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(dialog) = self.phase2.connect_dialog.as_mut() {
            dialog.connecting = true;
        } else {
            self.notice = Some(format!("Connecting to {}…", connection.display_name()));
        }
        let target = connection.system_name();
        let work = cx.background_spawn(async move { folio_platform::connect_share(&target) });
        let task = cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.finish_connect(connection, result, window, cx);
            });
        });
        match self.phase2.connect_dialog.as_mut() {
            Some(dialog) => dialog.work = Some(task),
            None => self.network_task = Some(task),
        }
        cx.notify();
    }

    fn finish_connect(
        &mut self,
        connection: Connection,
        result: io::Result<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(mount) => {
                let id = connection.id();
                let destination = connection.browse_path(Some(&mount));
                AppState::update(cx, |state| state.connections.add(connection));
                AppState::save_connections(cx);
                NetworkService::connected(&id, mount, cx);
                NetworkService::start_monitoring(cx);
                self.phase2.connect_dialog = None;
                self.notice = None;
                if let Some(destination) = destination {
                    self.visit(destination, window, cx);
                }
            }
            Err(error) => {
                // Closing the system's sign-in window is the user's choice,
                // not a failure.
                let message = if error.kind() == io::ErrorKind::Interrupted {
                    format!("Cancelled connecting to {}.", connection.display_name())
                } else {
                    format!(
                        "Couldn’t connect to {}. {}",
                        connection.display_name(),
                        folio_core::explain::explain(&error)
                    )
                };
                match self.phase2.connect_dialog.as_mut() {
                    Some(dialog) => {
                        dialog.connecting = false;
                        dialog.error = Some(message);
                    }
                    None => self.notice = Some(message),
                }
            }
        }
        cx.notify();
    }

    /// Open a saved connection: straight away when it answers, otherwise by
    /// connecting again (which may ask for a password).
    fn open_connection(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection) =
            AppState::get(cx).and_then(|state| state.connections.get(&id).cloned())
        else {
            return;
        };
        if NetworkService::is_disconnecting(&id, cx) {
            self.notice = Some(format!(
                "Still disconnecting from {}. Try again in a moment.",
                connection.display_name()
            ));
            cx.notify();
            return;
        }
        let online = NetworkService::status(&id, cx).is_some_and(|status| status.is_online());
        let mount = NetworkService::mount_of(&id, cx);
        if online && let Some(path) = connection.browse_path(mount.as_deref()) {
            self.visit(path, window, cx);
        } else {
            NetworkService::check_now(&id, cx);
            self.begin_connect(connection, window, cx);
        }
    }

    /// Ask the operating system to disconnect. Checking stops first, because
    /// reading a share to see whether it answers would connect it again. The
    /// connection counts as disconnected only once the system says so; when it
    /// refuses (files are open, for example) it stays connected and is
    /// checked again.
    fn disconnect_connection(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(connection) =
            AppState::get(cx).and_then(|state| state.connections.get(&id).cloned())
        else {
            return;
        };
        if !NetworkService::begin_disconnect(&id, cx) {
            return;
        }
        let remote = connection.system_name();
        let mount = NetworkService::mount_of(&id, cx);
        let work = cx.background_spawn(async move {
            folio_platform::disconnect_share(&remote, mount.as_deref())
        });
        let name = connection.display_name();
        // Detached: finishing must update the connection even if this view
        // is closed or another disconnect is started meanwhile.
        cx.spawn(async move |this, cx| {
            let result = work.await;
            cx.update(|cx| match &result {
                Ok(()) => NetworkService::disconnected(&id, cx),
                Err(_) => NetworkService::disconnect_failed(&id, cx),
            });
            let _ = this.update(cx, |this, cx| {
                this.notice = Some(match result {
                    Ok(()) => format!("Disconnected from {name}."),
                    Err(error) => format!(
                        "Couldn’t disconnect from {name}. {}",
                        folio_core::explain::explain(&error)
                    ),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn forget_connection(&mut self, id: &str, cx: &mut Context<Self>) {
        AppState::update(cx, |state| state.connections.remove(id));
        AppState::save_connections(cx);
        NetworkService::forgotten(id, cx);
        cx.notify();
    }

    // --- Discovery ---

    fn discover_servers(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.phase2.connect_dialog.as_mut() else {
            return;
        };
        dialog.discovering = true;
        dialog.shares = None;
        let work = cx.background_spawn(async move { folio_platform::discover_servers() });
        dialog.work = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                let Some(dialog) = this.phase2.connect_dialog.as_mut() else {
                    return;
                };
                dialog.discovering = false;
                match result {
                    Ok(servers) => {
                        dialog.servers =
                            Some(servers.into_iter().map(|server| server.name).collect());
                    }
                    Err(error) => {
                        dialog.servers = Some(Vec::new());
                        dialog.error = Some(format!(
                            "Couldn’t look for servers. {}",
                            folio_core::explain::explain(&error)
                        ));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn list_shares(&mut self, server: String, cx: &mut Context<Self>) {
        let Some(dialog) = self.phase2.connect_dialog.as_mut() else {
            return;
        };
        dialog.listing_shares = true;
        dialog.error = None;
        let name = server.clone();
        let work = cx.background_spawn(async move { folio_platform::list_shares(&name) });
        dialog.work = Some(cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                let Some(dialog) = this.phase2.connect_dialog.as_mut() else {
                    return;
                };
                dialog.listing_shares = false;
                match result {
                    Ok(shares) => dialog.shares = Some((server, shares)),
                    Err(error) => {
                        dialog.error = Some(format!(
                            "Couldn’t list the shares on {server}. {}",
                            folio_core::explain::explain(&error)
                        ));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn choose_share(
        &mut self,
        server: &str,
        share: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let connection = Connection {
            kind: ConnectionKind::Smb,
            host: server.to_owned(),
            share: share.to_owned(),
            folder: String::new(),
            secure: false,
            port: None,
        };
        if let Some(dialog) = &self.phase2.connect_dialog {
            let address = connection.system_name();
            dialog
                .address
                .update(cx, |field, cx| field.set_value(address, window, cx));
        }
        cx.notify();
    }

    // --- Rendering ---

    /// The "Network" part of the sidebar.
    pub(super) fn network_section(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let connections = AppState::get(cx)
            .map(|state| state.connections.items().to_vec())
            .unwrap_or_default();
        let mut section = vec![
            h_flex()
                .mt_3()
                .px_2()
                .items_center()
                .child(div().flex_1().text_xs().text_color(muted).child("Network"))
                .child(
                    Button::new("connect-server")
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(IconName::Plus))
                        .accessibility_label("Connect to server")
                        .tooltip("Connect to server…")
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_connect_dialog(window, cx)),
                        ),
                )
                .into_any_element(),
        ];
        if connections.is_empty() {
            section.push(
                div()
                    .px_2()
                    .text_xs()
                    .text_color(muted)
                    .child("No saved servers")
                    .into_any_element(),
            );
        }
        for connection in connections {
            let id = connection.id();
            let status = NetworkService::status(&id, cx);
            let online = status.as_ref().is_some_and(|status| status.is_online());
            let failing = status
                .as_ref()
                .is_some_and(|status| status.reachability.is_some() && !status.is_online());
            let dot = if online {
                theme.success
            } else if failing {
                theme.danger
            } else {
                muted
            };
            let description = status
                .as_ref()
                .map(|status| {
                    let mut text = status.describe();
                    if let Some(seconds) = status.retry_in() {
                        text.push_str(&format!(" · trying again in {seconds} s"));
                    }
                    text
                })
                .unwrap_or_else(|| "Not connected".into());
            let (open_id, disconnect_id, forget_id) = (id.clone(), id.clone(), id.clone());
            let name = connection.display_name();
            section.push(
                v_flex()
                    .id(SharedString::from(format!("connection-{id}")))
                    .w_full()
                    .child(
                        h_flex()
                            .w_full()
                            .items_center()
                            .child(
                                Button::new(SharedString::from(format!("open-{id}")))
                                    .ghost()
                                    .xsmall()
                                    .flex_1()
                                    .min_w_0()
                                    .justify_start()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .w_full()
                                            .child(
                                                Icon::new(IconName::Server)
                                                    .xsmall()
                                                    .text_color(dot),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .truncate()
                                                    .child(name.clone()),
                                            ),
                                    )
                                    .tooltip(SharedString::from(connection.url()))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.open_connection(open_id.clone(), window, cx)
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("disconnect-{id}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(IconName::Unplug))
                                    .accessibility_label(format!("Disconnect {name}"))
                                    .tooltip("Disconnect")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.disconnect_connection(disconnect_id.clone(), cx)
                                    })),
                            )
                            .child(
                                Button::new(SharedString::from(format!("forget-{id}")))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(IconName::Close))
                                    .accessibility_label(format!("Forget {name}"))
                                    .tooltip("Forget this server")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.forget_connection(&forget_id, cx)
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("connection-status-{id}")))
                            .test_support()
                            .role(Role::Status)
                            .aria_label(format!("{name}: {description}"))
                            .px_2()
                            .text_xs()
                            .text_color(muted)
                            .child(description),
                    )
                    .into_any_element(),
            );
        }
        section
    }

    pub(super) fn connect_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let dialog = self.phase2.connect_dialog.as_ref()?;
        let theme = cx.theme();
        let muted = theme.muted_foreground;

        let mut nearby = v_flex().id("nearby-servers").gap_0p5().max_h(rems(8.));
        if let Some(servers) = &dialog.servers {
            if servers.is_empty() {
                nearby = nearby.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("No servers found. Type an address instead."),
                );
            }
            for server in servers {
                let name = server.clone();
                nearby = nearby.child(
                    Button::new(SharedString::from(format!("server-{server}")))
                        .ghost()
                        .xsmall()
                        .w_full()
                        .justify_start()
                        .icon(Icon::new(IconName::Server))
                        .label(server.clone())
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.list_shares(name.clone(), cx)),
                        ),
                );
            }
        }
        let mut shares = v_flex().id("server-shares").gap_0p5().max_h(rems(8.));
        if let Some((server, list)) = &dialog.shares {
            shares = shares.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(format!("Shared folders on {server}")),
            );
            if list.is_empty() {
                shares = shares.child(
                    div()
                        .text_xs()
                        .text_color(muted)
                        .child("This server does not list any shared folders you can see."),
                );
            }
            for share in list {
                let (server, name) = (server.clone(), share.name.clone());
                shares = shares.child(
                    Button::new(SharedString::from(format!("share-{server}-{name}")))
                        .ghost()
                        .xsmall()
                        .w_full()
                        .justify_start()
                        .label(if share.comment.is_empty() {
                            share.name.clone()
                        } else {
                            format!("{} — {}", share.name, share.comment)
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.choose_share(&server, &name, window, cx)
                        })),
                );
            }
        }

        Some(
            div()
                .id("connect-backdrop")
                .absolute()
                .inset_0()
                .bg(theme.background.opacity(0.8))
                .flex()
                .items_start()
                .justify_center()
                .pt_12()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.phase2.connect_dialog = None;
                    cx.notify();
                }))
                .child(
                    v_flex()
                        .id("connect-dialog")
                        .w(rems(34.))
                        .bg(theme.popover)
                        .border_1()
                        .border_color(theme.border)
                        .rounded_lg()
                        .p_4()
                        .gap_3()
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Connect to server"),
                        )
                        .child(
                            div().text_xs().text_color(muted).child(
                                "Windows or macOS asks for a password if one is needed and keeps it in its own secure store. Folio never sees or saves it.",
                            ),
                        )
                        .child(Input::new(&dialog.address).id("connect-address").small().aria_label("Server address"))
                        .when_some(dialog.error.clone(), |column, error| {
                            column.child(
                                div()
                                    .id("connect-error")
                                    .test_support()
                                    .role(Role::Alert)
                                    .aria_label(error.clone())
                                    .text_xs()
                                    .text_color(theme.danger)
                                    .child(error),
                            )
                        })
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("connect-find")
                                        .outline()
                                        .small()
                                        .label(if dialog.discovering {
                                            "Looking…"
                                        } else {
                                            "Find servers nearby"
                                        })
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.discover_servers(cx)
                                        })),
                                )
                                .child(div().flex_1())
                                .child(
                                    Button::new("connect-cancel")
                                        .ghost()
                                        .small()
                                        .label("Cancel")
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.phase2.connect_dialog = None;
                                            this.focus.focus(window, cx);
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("connect-go")
                                        .primary()
                                        .small()
                                        .label(if dialog.connecting {
                                            "Connecting…"
                                        } else {
                                            "Connect"
                                        })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.connect_from_dialog(window, cx)
                                        })),
                                ),
                        )
                        .when(dialog.servers.is_some(), |column| {
                            column.child(nearby.overflow_y_scrollbar())
                        })
                        .when(dialog.listing_shares || dialog.shares.is_some(), |column| {
                            column.child(if dialog.listing_shares {
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Listing shared folders…")
                                    .into_any_element()
                            } else {
                                shares.overflow_y_scrollbar().into_any_element()
                            })
                        }),
                )
                .into_any_element(),
        )
    }
}
