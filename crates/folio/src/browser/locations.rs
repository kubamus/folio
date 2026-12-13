use super::{Browser, projection::bytes};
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
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Places {
    folders: Vec<(String, PathBuf)>,
    pins: Vec<PathBuf>,
    volumes: Vec<Volume>,
    work: Option<Task<()>>,
}

struct Volume {
    root: PathBuf,
    free: u64,
    total: u64,
    removable: bool,
}

fn pin_file() -> io::Result<PathBuf> {
    Ok(dirs::config_dir()
        .ok_or_else(|| io::Error::other("Settings folder unavailable"))?
        .join("Folio")
        .join("pins.json"))
}

fn read_pins() -> io::Result<Vec<PathBuf>> {
    match fs::read(pin_file()?) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(err) => Err(err),
        Ok(data) => Ok(serde_json::from_slice(&data)?),
    }
}

fn toggle(path: PathBuf) -> io::Result<Vec<PathBuf>> {
    static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = WRITER
        .lock()
        .map_err(|_| io::Error::other("Cannot save pins"))?;
    let mut pins = read_pins()?;
    if let Some(position) = pins.iter().position(|pin| pin == &path) {
        pins.remove(position);
    } else {
        pins.push(path);
    }
    let file = pin_file()?;
    let folder = file
        .parent()
        .ok_or_else(|| io::Error::other("Missing settings folder"))?;
    fs::create_dir_all(folder)?;
    let temp = tempfile::NamedTempFile::new_in(folder)?;
    serde_json::to_writer(temp.as_file(), &pins)?;
    temp.as_file().sync_all()?;
    temp.persist(&file).map_err(|error| error.error)?;
    Ok(pins)
}

fn location_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

impl Browser {
    pub(super) fn load_places(&mut self, cx: &mut Context<Self>) {
        let home = self.home.clone();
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
                .map(|disk| Volume {
                    root: disk.mount_point().to_owned(),
                    free: disk.available_space(),
                    total: disk.total_space(),
                    removable: disk.is_removable(),
                })
                .collect();
            (folders, volumes, read_pins())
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
        let work = cx.background_spawn(async move { toggle(path) });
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
        Button::new(SharedString::from(format!("place-{label}-{name}")))
            .ghost()
            .small()
            .w_full()
            .justify_start()
            .child(
                h_flex()
                    .gap_2()
                    .w_full()
                    .child(Icon::new(icon).small())
                    .child(div().flex_1().min_w_0().truncate().child(label)),
            )
            .accessibility_label(format!("Open {}", path.display()))
            .tooltip(name)
            .selected(self.path() == path)
            .on_click(
                cx.listener(move |this, _, window, cx| this.visit(destination.clone(), window, cx)),
            )
    }

    pub(super) fn sidebar_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut sidebar = v_flex()
            .id("places")
            .w(rems(11.))
            .flex_shrink_0()
            .h_full()
            .bg(cx.theme().sidebar)
            .border_r_1()
            .border_color(cx.theme().border)
            .gap_1()
            .p_2()
            .text_sm();
        for (label, path) in &self.places.folders {
            sidebar = sidebar.child(self.location(
                label.clone(),
                path,
                if path == &self.home {
                    IconName::House
                } else {
                    IconName::Folder
                },
                cx,
            ));
        }
        let pinned = self.places.pins.iter().any(|pin| pin == self.path());
        sidebar = sidebar.child(div().h_2()).child(
            Button::new("pin")
                .ghost()
                .small()
                .justify_start()
                .icon(Icon::new(IconName::Pin))
                .label(if pinned { "Unpin folder" } else { "Pin folder" })
                .on_click(cx.listener(|this, _, _, cx| this.pin(cx))),
        );
        for path in &self.places.pins {
            sidebar = sidebar.child(
                div()
                    .id(SharedString::from(format!("pin-{}", path.display())))
                    .child(self.location(location_name(path), path, IconName::Star, cx)),
            );
        }
        sidebar = sidebar.child(
            div()
                .mt_3()
                .px_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Drives"),
        );
        for disk in &self.places.volumes {
            let mount = disk.root.clone();
            let label = mount.display().to_string();
            let place = self.location(label.clone(), &mount, IconName::HardDrive, cx);
            let line =
                h_flex()
                    .child(div().min_w_0().flex_1().child(place))
                    .when(disk.removable, |row| {
                        let eject = Button::new(SharedString::from(format!("eject-{label}")))
                            .ghost()
                            .small()
                            .accessibility_label(format!("Eject {label}"))
                            .tooltip("Eject")
                            .icon(Icon::new(IconName::Eject))
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.eject(mount.clone(), cx)),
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
        sidebar.overflow_y_scrollbar()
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

    pub(super) fn breadcrumbs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut trail = h_flex().id("breadcrumbs").flex_1().min_w_0().gap_1();
        let mut ancestors: Vec<_> = self.path().ancestors().take(4).collect();
        ancestors.reverse();
        for path in ancestors {
            let target = path.to_owned();
            let label = if path.parent().is_none() {
                path.display().to_string()
            } else {
                location_name(path)
            };
            let id = SharedString::from(path.display().to_string());
            trail = trail
                .child(
                    Button::new(SharedString::from(format!("crumb-{id}")))
                        .ghost()
                        .small()
                        .label(label)
                        .tooltip(id)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.visit(target.clone(), window, cx)
                        })),
                )
                .child(Icon::new(IconName::ChevronRight).xsmall());
        }
        trail.overflow_x_scrollbar()
    }
}
