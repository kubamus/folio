use super::{Browser, projection::bytes, view::tool};
use crate::app_state::AppState;
use folio_core::store;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Icon, Selectable, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        menu::{DropdownMenu, PopupMenuItem},
        scroll::ScrollableElement,
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};
use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Places {
    pub(super) folders: Vec<(String, PathBuf)>,
    pins: Vec<PathBuf>,
    volumes: Vec<Volume>,
    expanded_tree: HashSet<PathBuf>,
    tree_children: HashMap<PathBuf, Vec<PathBuf>>,
    work: Option<Task<()>>,
}

struct Volume {
    name: String,
    root: PathBuf,
    free: u64,
    total: u64,
    removable: bool,
}

const PIN_FILE: &str = "pins.json";

/// Pins live beside the other state files. Without a state folder (tests,
/// benchmarks) none are stored.
fn read_pins(folder: Option<&Path>) -> io::Result<Vec<PathBuf>> {
    let Some(folder) = folder else {
        return Ok(Vec::new());
    };
    match fs::read(folder.join(PIN_FILE)) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(err) => Err(err),
        Ok(data) => Ok(serde_json::from_slice(&data)?),
    }
}

fn toggled(mut pins: Vec<PathBuf>, path: PathBuf) -> Vec<PathBuf> {
    if let Some(position) = pins.iter().position(|pin| pin == &path) {
        pins.remove(position);
    } else {
        pins.push(path);
    }
    pins
}

/// Pins or unpins `path`. With a state folder the stored list is re-read
/// first, so a pin made by another window is not lost; without one, `shown`
/// (what this window displays) is the list.
fn toggle(folder: Option<PathBuf>, shown: Vec<PathBuf>, path: PathBuf) -> io::Result<Vec<PathBuf>> {
    let Some(folder) = folder else {
        return Ok(toggled(shown, path));
    };
    static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITER
        .lock()
        .map_err(|_| io::Error::other("Cannot save pins"))?;
    let pins = toggled(read_pins(Some(&folder))?, path);
    store::write_atomic(&folder, PIN_FILE, &serde_json::to_vec(&pins)?)?;
    Ok(pins)
}

fn location_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// A small group title in the sidebar. The semibold weight, not only the
/// muted color, sets it apart from the entries.
fn sidebar_heading(label: &'static str, cx: &App) -> Div {
    div()
        .mt_3()
        .px_2()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(label)
}

impl Browser {
    pub(super) fn load_places(&mut self, cx: &mut Context<Self>) {
        let home = self.home.clone();
        let state_folder = AppState::folder(cx);
        let work = cx.background_spawn(async move {
            let mut folders = vec![("Home folder".into(), home)];
            for (name, path) in [
                ("Desktop", dirs::desktop_dir()),
                ("Documents", dirs::document_dir()),
                ("Downloads", dirs::download_dir()),
                ("Pictures", dirs::picture_dir()),
                ("Music", dirs::audio_dir()),
                ("Videos", dirs::video_dir()),
            ] {
                if let Some(path) = path
                    && path.is_dir()
                {
                    folders.push((name.into(), path));
                }
            }
            let disks = sysinfo::Disks::new_with_refreshed_list();
            let volumes = disks
                .list()
                .iter()
                .filter_map(|disk| {
                    Some(Volume {
                        name: folio_platform::volume_name(disk.mount_point())?,
                        root: disk.mount_point().to_owned(),
                        free: disk.available_space(),
                        total: disk.total_space(),
                        removable: disk.is_removable(),
                    })
                })
                .collect();
            (folders, volumes, read_pins(state_folder.as_deref()))
        });
        self.places.work = Some(cx.spawn(async move |this, cx| {
            let (folders, volumes, pins) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.places.folders = folders;
                this.places.volumes = volumes;
                match pins {
                    Ok(pins) => this.places.pins = pins,
                    Err(err) => this.notice = Some(err.to_string()),
                }
                cx.notify();
            });
        }));
    }

    pub(super) fn pin(&mut self, cx: &mut Context<Self>) {
        let path = self.path().to_owned();
        let state_folder = AppState::folder(cx);
        let shown = self.places.pins.clone();
        let work = cx.background_spawn(async move { toggle(state_folder, shown, path) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(pins) => this.places.pins = pins,
                    Err(err) => this.notice = Some(err.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn location(
        &self,
        label: String,
        path: &Path,
        icon: IconName,
        cx: &mut Context<Self>,
    ) -> Button {
        let destination = path.to_owned();
        let name = SharedString::from(path.display().to_string());
        let current = self.path() == path;
        let selection = current.then(|| crate::selection_colors(cx));
        Button::new(SharedString::from(format!("place-{label}-{name}")))
            .ghost()
            .small()
            .w_full()
            .justify_start()
            .h_7()
            .child(
                h_flex()
                    .gap_2()
                    .w_full()
                    .child(Icon::new(icon).small())
                    .child(div().flex_1().min_w_0().truncate().child(label)),
            )
            .accessibility_label(format!("Open {}", path.display()))
            .tooltip(name)
            .selected(current)
            .when_some(selection, |button, (fill, text)| {
                button
                    .bg(fill)
                    .text_color(text)
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .on_click(
                cx.listener(move |this, _, window, cx| this.visit(destination.clone(), window, cx)),
            )
    }

    pub(super) fn sidebar_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut sidebar = v_flex()
            .id("places")
            .w(rems(12.))
            .flex_shrink_0()
            .h_full()
            .when(cfg!(target_os = "macos"), |el| {
                el.border_r_1().border_color(cx.theme().border)
            })
            .gap_1()
            .p_2()
            .text_sm();
        for (index, (label, path)) in self.places.folders.iter().enumerate() {
            let button = self.location(
                label.clone(),
                path,
                match label.as_str() {
                    "Home folder" => IconName::House,
                    "Desktop" => IconName::Monitor,
                    "Documents" => IconName::FileText,
                    "Downloads" => IconName::Download,
                    "Pictures" => IconName::Image,
                    "Music" => IconName::Music,
                    "Videos" => IconName::Video,
                    _ => IconName::Folder,
                },
                cx,
            );
            sidebar = sidebar.child(if index == 0 {
                button.track_focus(&self.sidebar_start)
            } else {
                button
            });
        }
        let pinned = self.places.pins.iter().any(|pin| pin == self.path());
        sidebar = sidebar
            .child(div().mx_2().my_1().h_px().bg(cx.theme().border))
            .child(
                Button::new("pin")
                    .ghost()
                    .small()
                    .w_full()
                    .justify_start()
                    // Custom content, as in `location`, so that it aligns with
                    // the places above and does not center.
                    .child(
                        h_flex()
                            .gap_2()
                            .w_full()
                            .child(Icon::new(IconName::Pin).small())
                            .child(div().flex_1().min_w_0().truncate().child(if pinned {
                                "Unpin folder"
                            } else {
                                "Pin folder"
                            })),
                    )
                    .accessibility_label(if pinned { "Unpin folder" } else { "Pin folder" })
                    .on_click(cx.listener(|this, _, _, cx| this.pin(cx))),
            );
        if !self.places.pins.is_empty() {
            sidebar = sidebar.child(sidebar_heading("Pinned", cx));
        }
        for path in &self.places.pins {
            sidebar = sidebar.child(
                div()
                    .id(SharedString::from(format!("pin-{}", path.display())))
                    .child(self.location(location_name(path), path, IconName::Star, cx)),
            );
        }

        // Saved searches
        let smart_folders = self.smart_folders(cx);
        if !smart_folders.is_empty() {
            sidebar = sidebar.child(sidebar_heading("Smart folders", cx));
            for folder in smart_folders {
                sidebar = sidebar.child(folder);
            }
        }

        // Expandable folder tree rooted at Home
        sidebar = sidebar.child(sidebar_heading("Folder tree", cx));
        sidebar = self.render_tree_node(sidebar, &self.home, 0, cx);

        // Recent files and folders with Clear history control
        if let Some(state) = AppState::get(cx) {
            let recents = state.recent.items();
            sidebar = sidebar.child(
                h_flex()
                    .mt_3()
                    .px_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().muted_foreground)
                            .child("Recent"),
                    )
                    .when(!recents.is_empty(), |row| {
                        row.child(
                            Button::new("clear-recent")
                                .ghost()
                                .xsmall()
                                .label("Clear")
                                .on_click(cx.listener(|_, _, _, cx| {
                                    AppState::clear_recent(cx);
                                    cx.notify();
                                })),
                        )
                    }),
            );
            for item in recents.iter().take(8) {
                let target = item.path.clone();
                let is_dir = item.is_dir;
                let name = location_name(&item.path);
                let tooltip = SharedString::from(item.path.display().to_string());
                sidebar = sidebar.child(
                    Button::new(SharedString::from(format!(
                        "recent-{}",
                        item.path.display()
                    )))
                    .ghost()
                    .xsmall()
                    .w_full()
                    .justify_start()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .w_full()
                            .child(
                                Icon::new(if is_dir {
                                    IconName::Folder
                                } else {
                                    IconName::File
                                })
                                .xsmall(),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(name)),
                    )
                    .accessibility_label(format!("Open recent {}", item.path.display()))
                    .tooltip(tooltip)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if is_dir {
                            this.visit(target.clone(), window, cx);
                        } else if let Some(parent) = target.parent() {
                            if let Some(file_name) = target.file_name() {
                                this.reselect = Some(file_name.to_owned());
                            }
                            this.visit(parent.to_owned(), window, cx);
                        }
                    })),
                );
            }
        }

        sidebar = sidebar.child(sidebar_heading("Drives", cx));
        for disk in &self.places.volumes {
            let mount = disk.root.clone();
            let label = disk.name.clone();
            let place = self.location(label.clone(), &mount, IconName::HardDrive, cx);
            let line =
                h_flex()
                    .child(div().min_w_0().flex_1().child(place))
                    .when(disk.removable, |row| {
                        let eject =
                            Button::new(SharedString::from(format!("eject-{}", mount.display())))
                                .ghost()
                                .small()
                                .accessibility_label(format!("Eject {label}"))
                                .tooltip("Eject")
                                .icon(Icon::new(IconName::Eject))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.eject(mount.clone(), cx)
                                    }),
                                );
                        row.child(eject)
                    });
            let capacity = format!("{} free of {}", bytes(disk.free), bytes(disk.total));
            sidebar = sidebar.child(
                v_flex().gap_1().child(line).child(
                    div()
                        .px_2()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(capacity),
                ),
            );
        }
        for row in self.network_section(cx) {
            sidebar = sidebar.child(row);
        }
        sidebar = sidebar.child(self.system_places_section(cx));
        sidebar.overflow_y_scrollbar()
    }

    fn toggle_tree_node(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.places.expanded_tree.remove(&path) {
            cx.notify();
            return;
        }
        self.places.expanded_tree.insert(path.clone());
        let show_hidden = self.show_hidden;
        let scan_path = path.clone();
        let work = cx.background_spawn(async move {
            let Ok(rd) = fs::read_dir(&scan_path) else {
                return Vec::new();
            };
            let mut dirs: Vec<PathBuf> = rd
                .flatten()
                .filter_map(|entry| {
                    let name = entry.file_name();
                    if !show_hidden && name.as_encoded_bytes().starts_with(b".") {
                        return None;
                    }
                    #[cfg(target_os = "macos")]
                    if !show_hidden
                        && folio_platform::is_hidden_item(Path::new(&name), &entry.metadata().ok()?)
                    {
                        return None;
                    }
                    entry
                        .file_type()
                        .ok()
                        .filter(|t| t.is_dir())
                        .map(|_| entry.path())
                })
                .collect();
            dirs.sort();
            dirs.truncate(64);
            dirs
        });
        cx.spawn(async move |this, cx| {
            let children = work.await;
            let _ = this.update(cx, |this, cx| {
                this.places.tree_children.insert(path, children);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_tree_node(
        &self,
        mut sidebar: Stateful<Div>,
        path: &Path,
        depth: usize,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let expanded = self.places.expanded_tree.contains(path);
        let toggle_path = path.to_owned();
        let visit_path = path.to_owned();
        let label = location_name(path);
        let id = SharedString::from(format!("tree-{depth}-{}", path.display()));
        let toggle_id = SharedString::from(format!("tree-toggle-{depth}-{}", path.display()));
        let indent = rems((depth as f32) * 0.75);
        sidebar = sidebar.child(
            h_flex()
                .pl(indent)
                .w_full()
                .items_center()
                .gap_0p5()
                .child(
                    Button::new(toggle_id)
                        .ghost()
                        .xsmall()
                        .icon(Icon::new(if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        }))
                        .accessibility_label(if expanded {
                            "Collapse folder"
                        } else {
                            "Expand folder"
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_tree_node(toggle_path.clone(), cx);
                        })),
                )
                .child(
                    Button::new(id)
                        .ghost()
                        .xsmall()
                        .flex_1()
                        .min_w_0()
                        .justify_start()
                        .selected(self.path() == path)
                        .accessibility_label(format!("Open tree folder {}", path.display()))
                        .child(
                            h_flex()
                                .gap_1()
                                .w_full()
                                .child(Icon::new(IconName::Folder).xsmall())
                                .child(div().flex_1().min_w_0().truncate().child(label)),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.visit(visit_path.clone(), window, cx);
                        })),
                ),
        );
        if expanded
            && depth < 4
            && let Some(children) = self.places.tree_children.get(path)
        {
            for child in children {
                sidebar = self.render_tree_node(sidebar, child, depth + 1, cx);
            }
        }
        sidebar
    }

    fn eject(&mut self, mount: PathBuf, cx: &mut Context<Self>) {
        let work = cx.background_spawn(async move { folio_platform::eject(&mount) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.notice = Some(match result {
                    Ok(()) => "Eject requested. Wait for the system to confirm.".into(),
                    Err(error) => error.to_string(),
                });
                this.load_places(cx);
                cx.notify();
            });
        })
        .detach();
        self.notice = Some("Requesting safe ejection…".into());
        cx.notify();
    }

    pub(super) fn autocomplete(&mut self, cx: &mut Context<Self>) {
        self.completion = None;
        self.suggestion = None;
        let input = self.address.read(cx).value();
        if input.is_empty() {
            return;
        }
        let full = self.path().join(input.as_ref());
        let Some(parent) = full.parent().map(Path::to_owned) else {
            return;
        };
        let prefix = location_name(&full).to_lowercase();
        self.completion = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(100))
                .await;
            let result = cx
                .background_spawn(async move {
                    fs::read_dir(parent)
                        .ok()?
                        .filter_map(Result::ok)
                        .find(|entry| {
                            entry
                                .file_name()
                                .to_string_lossy()
                                .to_lowercase()
                                .starts_with(&prefix)
                                && entry.file_type().is_ok_and(|kind| kind.is_dir())
                        })
                        .map(|entry| entry.path())
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.suggestion = result;
                cx.notify();
            });
        }));
    }

    /// The path as buttons. The current folder always stays visible: the
    /// ancestors that do not fit the pane are in a "…" menu, nearest first.
    pub(super) fn breadcrumbs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (separator, border) = (theme.muted_foreground, theme.border);
        let background = theme.background.opacity(0.62);
        let mut trail = h_flex()
            .id("breadcrumbs")
            .test_support()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .gap_1()
            .px_2()
            .h_8()
            .rounded_md()
            .when(cfg!(windows), |el| {
                el.bg(background).border_b_1().border_color(border)
            });
        // Nearest folder first.
        let ancestors: Vec<&Path> = self.path().ancestors().collect();
        let (shown, hidden) =
            ancestors.split_at(self.header_fit.visible_crumbs().min(ancestors.len()));
        let chevron = || {
            Icon::new(IconName::ChevronRight)
                .xsmall()
                .text_color(separator)
        };
        if !hidden.is_empty() {
            trail = trail.child(self.hidden_crumbs(hidden, cx)).child(chevron());
        }
        for &path in shown.iter().rev() {
            let target = path.to_owned();
            let current = path == self.path();
            let label = if path.parent().is_none() {
                path.display().to_string()
            } else {
                location_name(path)
            };
            let id = SharedString::from(path.display().to_string());
            // A button never shrinks, so the shrinking is done by a wrapper
            // around it. Every folder gives way when the trail is too short,
            // cutting its name off with an ellipsis, so that the current
            // folder never moves out of the trail.
            trail = trail
                .child(
                    div()
                        .min_w_0()
                        .when(!current, |el| el.max_w(rems(8.)))
                        .child(
                            Button::new(SharedString::from(format!("crumb-{id}")))
                                .ghost()
                                .small()
                                .w_full()
                                .when(current, |el| el.font_weight(FontWeight::SEMIBOLD))
                                .accessibility_label(label.clone())
                                .child(div().truncate().child(label))
                                .tooltip(id)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.visit(target.clone(), window, cx)
                                })),
                        ),
                )
                .when(!current, |el| el.child(chevron()));
        }
        trail
    }

    /// The "…" button in front of the trail, with the ancestors the pane has
    /// no room to show, nearest first.
    fn hidden_crumbs(&self, hidden: &[&Path], cx: &mut Context<Self>) -> impl IntoElement {
        let hidden: Vec<PathBuf> = hidden.iter().map(|path| path.to_path_buf()).collect();
        let browser = cx.entity();
        tool("crumb-overflow", "Parent folders", IconName::Ellipsis).dropdown_menu(
            move |menu, _, _| {
                // A deep path can hide more ancestors than fit in the window.
                let mut menu = menu.scrollable(true);
                for path in &hidden {
                    let label = if path.parent().is_none() {
                        path.display().to_string()
                    } else {
                        location_name(path)
                    };
                    let (browser, target) = (browser.clone(), path.clone());
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        browser.update(cx, |this, cx| this.visit(target.clone(), window, cx));
                    }));
                }
                menu
            },
        )
    }
}
