//! Finder packages and tags.
//!
//! A package is a folder that Finder shows as one file, such as `Safari.app` or
//! `Report.pages`. Activating one opens it the way Finder does, and browsing
//! into it is a deliberate choice in Properties. Finder tags are labels with an
//! optional color that Properties can add and remove.
//!
//! The platform crate answers these questions on macOS only. This module keeps
//! the behavior in one place and talks to the system through
//! [`FinderServices`], so the rest of the browser never needs a platform check
//! and tests can run everywhere with a pretend system.
//!
//! All system calls run on worker threads. Tag edits read the tags again right
//! before writing to preserve changes made since Properties opened.

use super::{
    Browser,
    media::{Preview, PreviewBody},
};
use crate::app_state::AppState;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Disableable, Icon, Sizable,
        button::{Button, ButtonVariants},
        h_flex,
        input::{Input, InputEvent, InputState},
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

/// A package, as far as the interface needs to know.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct PackageSummary {
    /// A program that can be launched, as opposed to a document package.
    pub application: bool,
    /// The name Finder shows, without `.app`.
    pub name: String,
}

/// The color of a Finder tag.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum TagColor {
    None,
    Gray,
    Green,
    Purple,
    Blue,
    Yellow,
    Red,
    Orange,
}

impl TagColor {
    /// The colors in the order of Finder's Tags menu.
    pub(super) const ALL: [TagColor; 7] = [
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Blue,
        Self::Purple,
        Self::Gray,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::None => "No color",
            Self::Gray => "Gray",
            Self::Green => "Green",
            Self::Purple => "Purple",
            Self::Blue => "Blue",
            Self::Yellow => "Yellow",
            Self::Red => "Red",
            Self::Orange => "Orange",
        }
    }
}

/// One Finder tag on an item.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ItemTag {
    pub name: String,
    pub color: TagColor,
}

/// A change to the tags of one item. It describes what the user asked for, not
/// the tags that were on screen, so that applying it never drops tags the user
/// did not touch.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum TagEdit {
    Add(ItemTag),
    Remove(String),
}

impl TagEdit {
    /// The tags after this edit, or `None` when it changes nothing.
    fn apply(&self, current: &[ItemTag]) -> Option<Vec<ItemTag>> {
        match self {
            Self::Add(tag) => {
                // Finder treats names that differ only in case as one tag.
                let exists = current
                    .iter()
                    .any(|existing| existing.name.to_lowercase() == tag.name.to_lowercase());
                (!exists).then(|| {
                    let mut tags = current.to_vec();
                    tags.push(tag.clone());
                    tags
                })
            }
            Self::Remove(name) => {
                let tags: Vec<ItemTag> = current
                    .iter()
                    .filter(|tag| tag.name != *name)
                    .cloned()
                    .collect();
                (tags.len() != current.len()).then_some(tags)
            }
        }
    }
}

/// What Properties shows about packages and tags, read on a worker thread.
pub(super) struct FinderDetails {
    /// Set when the item is a package.
    pub package: Option<PackageSummary>,
    /// `None` where the system has no Finder tags. An error means the tags are
    /// there but could not be read, so they are not offered for editing.
    pub tags: Option<Result<Vec<ItemTag>, String>>,
    /// The system's colors for the tag dots, as `0xRRGGBB`.
    palette: Vec<(TagColor, u32)>,
}

impl FinderDetails {
    fn rgb(&self, color: TagColor) -> Option<u32> {
        self.palette
            .iter()
            .find_map(|&(candidate, rgb)| (candidate == color).then_some(rgb))
    }
}

type DescribePackage = dyn Fn(&Path) -> Option<PackageSummary> + Send + Sync;
type OpenPackage = dyn Fn(&Path) -> io::Result<()> + Send + Sync;
type ReadTags = dyn Fn(&Path) -> io::Result<Vec<ItemTag>> + Send + Sync;
type WriteTags = dyn Fn(&Path, &[ItemTag]) -> io::Result<()> + Send + Sync;
type TagColorRgb = dyn Fn(TagColor) -> Option<u32> + Send + Sync;

/// What answers questions about packages and tags. The platform crate on
/// macOS and nothing elsewhere. Tests install their own, so that no real file
/// is tagged and no application opens.
#[derive(Clone)]
pub(super) struct FinderServices {
    /// Whether activating a folder must first ask if it is a package. Without
    /// this, folders open at once.
    inspects_packages: bool,
    describe_package: Arc<DescribePackage>,
    open_package: Arc<OpenPackage>,
    read_tags: Arc<ReadTags>,
    write_tags: Arc<WriteTags>,
    tag_color_rgb: Arc<TagColorRgb>,
}

impl Global for FinderServices {}

impl FinderServices {
    pub(super) fn from_cx(cx: &App) -> Self {
        static SYSTEM: std::sync::OnceLock<FinderServices> = std::sync::OnceLock::new();
        cx.try_global::<Self>()
            .unwrap_or_else(|| SYSTEM.get_or_init(Self::system))
            .clone()
    }

    pub(super) fn system() -> Self {
        #[cfg(all(target_os = "macos", not(test)))]
        {
            system::services()
        }
        #[cfg(not(all(target_os = "macos", not(test))))]
        {
            Self::unsupported()
        }
    }

    /// A system without packages or tags. Tests that do not install their own
    /// services get this, so they never reach the real system.
    #[cfg(any(test, not(target_os = "macos")))]
    fn unsupported() -> Self {
        fn unsupported() -> io::Error {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "Finder tags are not available on this system",
            )
        }
        Self {
            inspects_packages: false,
            describe_package: Arc::new(|_| None),
            open_package: Arc::new(|_| Err(unsupported())),
            read_tags: Arc::new(|_| Err(unsupported())),
            write_tags: Arc::new(|_, _| Err(unsupported())),
            tag_color_rgb: Arc::new(|_| None),
        }
    }

    /// Package and tag facts for Properties. Call on a worker thread.
    pub(super) fn inspect(&self, path: &Path, metadata: &fs::Metadata) -> FinderDetails {
        let package = (metadata.is_dir() && !folio_platform::is_redirect(metadata))
            .then(|| (self.describe_package)(path))
            .flatten();
        let tags = match (self.read_tags)(path) {
            Ok(tags) => Some(Ok(tags)),
            Err(error) if error.kind() == io::ErrorKind::Unsupported => None,
            Err(error) => Some(Err(error.to_string())),
        };
        let palette = if tags.is_some() {
            TagColor::ALL
                .into_iter()
                .filter_map(|color| (self.tag_color_rgb)(color).map(|rgb| (color, rgb)))
                .collect()
        } else {
            Vec::new()
        };
        FinderDetails {
            package,
            tags,
            palette,
        }
    }
}

/// Edits run one at a time across every tab and pane, so that two of them
/// cannot read the same tags and then overwrite each other.
static TAG_WRITES: Mutex<()> = Mutex::new(());

/// Apply `edit` to the tags that are on the item right now and return the tags
/// that are there afterwards. Nothing is written when the current tags cannot
/// be read, because writing would replace what could not be understood.
/// Call on a worker thread.
fn change_tags(services: &FinderServices, path: &Path, edit: &TagEdit) -> io::Result<Vec<ItemTag>> {
    let _one_at_a_time = TAG_WRITES.lock().unwrap_or_else(PoisonError::into_inner);
    let current = (services.read_tags)(path)?;
    let Some(updated) = edit.apply(&current) else {
        return Ok(current);
    };
    (services.write_tags)(path, &updated)?;
    // What the system stored is what the user should see, in case it changed
    // a name or another program wrote in between.
    (services.read_tags)(path)
}

/// The state this module keeps in a [`Browser`].
pub(super) struct FinderState {
    tag_name: Entity<InputState>,
    /// The question "is this folder a package?" that follows an activation.
    folder_activation: Option<Task<()>>,
    /// The tag edit that is being written.
    tag_edit: Option<Task<()>>,
}

impl FinderState {
    /// The state and the subscription that adds the typed tag on Enter.
    pub(super) fn new(window: &mut Window, cx: &mut Context<Browser>) -> (Self, Subscription) {
        let tag_name = cx.new(|cx| InputState::new(window, cx).placeholder("New tag"));
        let subscription = cx.subscribe_in(
            &tag_name,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add_typed_tag(window, cx);
                }
            },
        );
        let state = Self {
            tag_name,
            folder_activation: None,
            tag_edit: None,
        };
        (state, subscription)
    }

    /// Forget a pending activation. Showing any folder answers it, and a late
    /// answer must not navigate or open anything afterwards.
    pub(super) fn cancel_folder_activation(&mut self) {
        self.folder_activation = None;
    }
}

impl Browser {
    /// The user asked to open a folder (double click, Enter). Finder opens a
    /// package instead of entering it, so ask first, off the UI thread. A newer
    /// activation or any navigation replaces the question, so a slow answer
    /// can never open or enter a place the user has already left.
    pub(super) fn open_folder(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let services = FinderServices::from_cx(cx);
        if !services.inspects_packages {
            self.visit(path, window, cx);
            return;
        }
        let asked = path.clone();
        let package = cx.background_spawn(async move { (services.describe_package)(&asked) });
        self.finder.folder_activation = Some(cx.spawn_in(window, async move |this, cx| {
            let package = package.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.finder.folder_activation = None;
                match package {
                    Some(_) => this.open_package(path, cx),
                    None => this.visit(path, window, cx),
                }
            });
        }));
    }

    /// Open a package with the system, as double clicking it in Finder does: an
    /// application starts and a document opens in its application.
    pub(super) fn open_package(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        AppState::record_recent(path.clone(), false, cx);
        let services = FinderServices::from_cx(cx);
        let work = cx.background_spawn(async move { (services.open_package)(&path) });
        cx.spawn(async move |this, cx| {
            if let Err(error) = work.await {
                let _ = this.update(cx, |this, cx| {
                    this.notice = Some(format!("Could not open item: {error}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Add the tag typed in Properties to the item Properties shows.
    fn add_typed_tag(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.finder.tag_name.read(cx).value();
        let name = typed.trim();
        if name.is_empty() {
            return;
        }
        // Typing "red" means Finder's red tag, not an uncolored tag by that name.
        let tag = TagColor::ALL
            .into_iter()
            .find(|color| color.label().eq_ignore_ascii_case(name))
            .map_or_else(
                || ItemTag {
                    name: name.to_owned(),
                    color: TagColor::None,
                },
                |color| ItemTag {
                    name: color.label().to_owned(),
                    color,
                },
            );
        if let Some(path) = self.editable_tags_path() {
            self.edit_tags(path, TagEdit::Add(tag), true, window, cx);
        }
    }

    /// The item whose tags Properties shows and can edit.
    fn editable_tags_path(&self) -> Option<PathBuf> {
        match self.media.preview.as_ref()? {
            Preview {
                body: PreviewBody::Properties { finder, .. },
                path: Some(path),
                ..
            } if matches!(finder.tags, Some(Ok(_))) => Some(path.clone()),
            _ => None,
        }
    }

    /// Change the tags of `path` on a worker. One edit runs at a time here, and
    /// [`change_tags`] keeps edits from different tabs apart.
    fn edit_tags(
        &mut self,
        path: PathBuf,
        edit: TagEdit,
        clear_typed_name: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.finder.tag_edit.is_some() {
            return;
        }
        let services = FinderServices::from_cx(cx);
        let target = path.clone();
        let work = cx.background_spawn(async move { change_tags(&services, &target, &edit) });
        self.finder.tag_edit = Some(cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.finder.tag_edit = None;
                match result {
                    Ok(tags) => {
                        if clear_typed_name {
                            this.finder
                                .tag_name
                                .update(cx, |input, cx| input.set_value("", window, cx));
                        }
                        this.show_edited_tags(&path, tags);
                    }
                    Err(error) => {
                        this.notice = Some(format!("Could not change Finder tags: {error}"));
                        // Show what is really on the item.
                        this.update_preview(cx);
                    }
                }
                cx.notify();
            });
        }));
    }

    /// Show the stored tags in Properties, if it still shows `path`.
    fn show_edited_tags(&mut self, path: &Path, tags: Vec<ItemTag>) {
        if let Some(Preview {
            body: PreviewBody::Properties { finder, .. },
            path: Some(shown),
            ..
        }) = &mut self.media.preview
            && shown.as_path() == path
        {
            finder.tags = Some(Ok(tags));
        }
    }

    /// The package and tag section of Properties, or nothing on a system that
    /// has neither.
    pub(super) fn render_finder_details(
        &self,
        path: &Path,
        details: &FinderDetails,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if details.package.is_none() && details.tags.is_none() {
            return None;
        }
        let theme = cx.theme();
        let (border, muted_text, chip_background) =
            (theme.border, theme.muted_foreground, theme.muted);
        let mut section = v_flex().gap_2().pt_2().border_t_1().border_color(border);

        if let Some(package) = &details.package {
            let kind = if package.application {
                "Application"
            } else {
                "Package"
            };
            let open_path = path.to_owned();
            let browse_path = path.to_owned();
            section = section.child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{kind}: {}", package.name)),
                    )
                    .child(div().text_xs().text_color(muted_text).child(
                        "Double clicking opens it as one item. Browsing shows the folders inside it.",
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("package-open")
                                    .outline()
                                    .xsmall()
                                    .label("Open")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.open_package(open_path.clone(), cx);
                                    })),
                            )
                            .child(
                                Button::new("package-browse")
                                    .outline()
                                    .xsmall()
                                    .label("Show package contents")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.visit(browse_path.clone(), window, cx);
                                    })),
                            ),
                    ),
            );
        }

        match &details.tags {
            None => {}
            Some(Err(message)) => {
                section = section.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Finder tags"),
                        )
                        .child(
                            div()
                                .id("tags-unreadable")
                                .test_support()
                                .text_xs()
                                .text_color(muted_text)
                                .child(format!(
                                    "The tags cannot be read, so they are left as they are. {message}"
                                )),
                        ),
                );
            }
            Some(Ok(tags)) => {
                let busy = self.finder.tag_edit.is_some();
                let dot = |color: TagColor| {
                    let fill: Hsla = details
                        .rgb(color)
                        .map_or(muted_text, |value| rgb(value).into());
                    div().size_2().flex_shrink_0().rounded_full().bg(fill)
                };
                let mut chips = h_flex().flex_wrap().gap_1();
                for (index, tag) in tags.iter().enumerate() {
                    let remove_path = path.to_owned();
                    let name = tag.name.clone();
                    chips = chips.child(
                        h_flex()
                            .gap_1()
                            .items_center()
                            .pl_2()
                            .rounded_md()
                            .bg(chip_background)
                            .when(tag.color != TagColor::None, |chip| {
                                chip.child(dot(tag.color))
                            })
                            .child(div().text_xs().child(tag.name.clone()))
                            .child(
                                Button::new(("remove-tag", index))
                                    .ghost()
                                    .xsmall()
                                    .icon(Icon::new(IconName::Close))
                                    .accessibility_label(format!("Remove tag {}", tag.name))
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.edit_tags(
                                            remove_path.clone(),
                                            TagEdit::Remove(name.clone()),
                                            false,
                                            window,
                                            cx,
                                        );
                                    })),
                            ),
                    );
                }
                let mut colors = h_flex().gap_1();
                for (index, color) in TagColor::ALL.into_iter().enumerate() {
                    let add_path = path.to_owned();
                    let label = format!("Add {} tag", color.label());
                    colors = colors.child(
                        Button::new(("add-color-tag", index))
                            .ghost()
                            .xsmall()
                            .child(dot(color))
                            .accessibility_label(label.clone())
                            .tooltip(label)
                            .disabled(busy)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                let tag = ItemTag {
                                    name: color.label().to_owned(),
                                    color,
                                };
                                this.edit_tags(
                                    add_path.clone(),
                                    TagEdit::Add(tag),
                                    false,
                                    window,
                                    cx,
                                );
                            })),
                    );
                }
                section = section.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Finder tags"),
                        )
                        .child(if tags.is_empty() {
                            div()
                                .text_xs()
                                .text_color(muted_text)
                                .child("No tags")
                                .into_any_element()
                        } else {
                            chips.into_any_element()
                        })
                        .child(colors)
                        .child(
                            h_flex()
                                .gap_1()
                                .items_center()
                                .child(
                                    div().flex_1().min_w_0().child(
                                        Input::new(&self.finder.tag_name)
                                            .id("tag-name")
                                            .aria_label("New tag name")
                                            .small(),
                                    ),
                                )
                                .child(
                                    Button::new("add-tag")
                                        .outline()
                                        .xsmall()
                                        .label("Add")
                                        .accessibility_label("Add tag")
                                        .disabled(busy)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.add_typed_tag(window, cx);
                                        })),
                                ),
                        ),
                );
            }
        }
        Some(section.into_any_element())
    }
}

/// The macOS side, written against the platform crate.
#[cfg(all(target_os = "macos", not(test)))]
mod system {
    use super::{FinderServices, ItemTag, PackageSummary, TagColor};
    use folio_platform as platform;
    use std::sync::Arc;

    pub(super) fn services() -> FinderServices {
        FinderServices {
            inspects_packages: true,
            describe_package: Arc::new(|path| {
                platform::package_info(path).map(|info| PackageSummary {
                    application: info.kind == platform::PackageKind::Application,
                    name: info.display_name,
                })
            }),
            open_package: Arc::new(platform::open_default),
            read_tags: Arc::new(|path| {
                Ok(platform::finder_tags(path)?
                    .into_iter()
                    .map(|tag| ItemTag {
                        name: tag.name,
                        color: from_platform(tag.color),
                    })
                    .collect())
            }),
            write_tags: Arc::new(|path, tags| {
                let tags: Vec<platform::FinderTag> = tags
                    .iter()
                    .map(|tag| platform::FinderTag {
                        name: tag.name.clone(),
                        color: to_platform(tag.color),
                    })
                    .collect();
                platform::set_finder_tags(path, &tags)
            }),
            tag_color_rgb: Arc::new(|color| to_platform(color).system_rgb()),
        }
    }

    fn from_platform(color: platform::TagColor) -> TagColor {
        match color {
            platform::TagColor::None => TagColor::None,
            platform::TagColor::Gray => TagColor::Gray,
            platform::TagColor::Green => TagColor::Green,
            platform::TagColor::Purple => TagColor::Purple,
            platform::TagColor::Blue => TagColor::Blue,
            platform::TagColor::Yellow => TagColor::Yellow,
            platform::TagColor::Red => TagColor::Red,
            platform::TagColor::Orange => TagColor::Orange,
        }
    }

    fn to_platform(color: TagColor) -> platform::TagColor {
        match color {
            TagColor::None => platform::TagColor::None,
            TagColor::Gray => platform::TagColor::Gray,
            TagColor::Green => platform::TagColor::Green,
            TagColor::Purple => platform::TagColor::Purple,
            TagColor::Blue => platform::TagColor::Blue,
            TagColor::Yellow => platform::TagColor::Yellow,
            TagColor::Red => platform::TagColor::Red,
            TagColor::Orange => platform::TagColor::Orange,
        }
    }
}

#[cfg(test)]
mod tests {
    // No `use super::*`: it would bring in the `test` of `gpui_kit::*`, and
    // `#[test]` would then expand into itself.
    use super::{Browser, FinderServices, ItemTag, PackageSummary, TagColor, TagEdit, change_tags};
    use gpui_kit::{
        AnyWindowHandle, App, AppContext, Bounds, Entity, TestAppContext, Window, WindowBounds,
        WindowOptions, px, size,
        test::{TestQueryExt, TestWindowExt},
    };
    use std::{
        collections::HashMap,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };
    use std::{
        io,
        path::Path,
        path::PathBuf,
        sync::{Arc, Mutex},
    };
    use tempfile::tempdir;

    async fn open(path: &Path, cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Browser>) {
        let path = path.to_path_buf();
        let result = cx
            .update(|cx| {
                gpui_kit::init(cx);
                super::super::bind_keys(cx);
                let options = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        Default::default(),
                        size(px(800.), px(1000.)),
                    ))),
                    ..Default::default()
                };
                gpui_kit::open_window(options, cx, move |window, cx| {
                    cx.new(|cx| Browser::new(path.clone(), path, window, cx))
                })
            })
            .await
            .unwrap();
        cx.run_until_parked();
        result
    }

    fn frame(
        cx: &mut TestAppContext,
        handle: AnyWindowHandle,
        inspect: impl FnOnce(&mut Window, &mut App),
    ) {
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            inspect(window, cx);
        })
        .unwrap();
    }

    /// Lets the preview's short pause pass and the background work finish.
    fn settle(cx: &mut TestAppContext) {
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(300));
        cx.run_until_parked();
    }

    fn tag(name: &str, color: TagColor) -> ItemTag {
        ItemTag {
            name: name.into(),
            color,
        }
    }

    #[test]
    fn adding_keeps_every_tag_and_ignores_a_repeated_name() {
        let current = [tag("Work", TagColor::None), tag("Red", TagColor::Red)];
        let added = TagEdit::Add(tag("Later", TagColor::Blue))
            .apply(&current)
            .unwrap();
        assert_eq!(added[..2], current);
        assert_eq!(added[2], tag("Later", TagColor::Blue));
        assert_eq!(
            TagEdit::Add(tag("RED", TagColor::Green)).apply(&current),
            None
        );
    }

    #[test]
    fn removing_drops_only_the_named_tag() {
        let current = [
            tag("Work", TagColor::None),
            tag("Red", TagColor::Red),
            tag("Home", TagColor::Blue),
        ];
        assert_eq!(
            TagEdit::Remove("Red".into()).apply(&current).unwrap(),
            [current[0].clone(), current[2].clone()]
        );
        assert_eq!(TagEdit::Remove("Missing".into()).apply(&current), None);
    }

    /// A pretend Finder: tags in a map, packages by extension, and a record of
    /// what was opened.
    #[derive(Default)]
    struct PretendFinder {
        tags: Mutex<HashMap<PathBuf, Vec<ItemTag>>>,
        opened: Mutex<Vec<PathBuf>>,
        writes: AtomicUsize,
        refuse_writes: AtomicBool,
        damaged: AtomicBool,
    }

    impl PretendFinder {
        fn install(self, cx: &mut TestAppContext) -> Arc<Self> {
            let finder = Arc::new(self);
            let services = finder.services();
            cx.update(|cx| cx.set_global(services));
            finder
        }

        fn services(self: &Arc<Self>) -> FinderServices {
            let opens = self.clone();
            let reads = self.clone();
            let writes = self.clone();
            FinderServices {
                inspects_packages: true,
                describe_package: Arc::new(|path| match path.extension()?.to_str()? {
                    "app" => Some(PackageSummary {
                        application: true,
                        name: "Calc".into(),
                    }),
                    "pages" => Some(PackageSummary {
                        application: false,
                        name: "Letter".into(),
                    }),
                    _ => None,
                }),
                open_package: Arc::new(move |path| {
                    opens.opened.lock().unwrap().push(path.to_owned());
                    Ok(())
                }),
                read_tags: Arc::new(move |path| {
                    if reads.damaged.load(Ordering::Relaxed) {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "garbled"));
                    }
                    Ok(reads
                        .tags
                        .lock()
                        .unwrap()
                        .get(path)
                        .cloned()
                        .unwrap_or_default())
                }),
                write_tags: Arc::new(move |path, tags| {
                    if writes.refuse_writes.load(Ordering::Relaxed) {
                        return Err(io::Error::other("Permission denied"));
                    }
                    writes.writes.fetch_add(1, Ordering::Relaxed);
                    writes
                        .tags
                        .lock()
                        .unwrap()
                        .insert(path.to_owned(), tags.to_vec());
                    Ok(())
                }),
                tag_color_rgb: Arc::new(|_| Some(0x33_66_99)),
            }
        }

        fn tags_of(&self, path: &Path) -> Vec<ItemTag> {
            self.tags
                .lock()
                .unwrap()
                .get(path)
                .cloned()
                .unwrap_or_default()
        }

        fn opened(&self) -> Vec<PathBuf> {
            self.opened.lock().unwrap().clone()
        }
    }

    fn show_properties(browser: &Entity<Browser>, cx: &mut TestAppContext) {
        browser.update(cx, |browser, cx| {
            browser.media.open = true;
            browser.media.properties = true;
            browser.update_preview(cx);
        });
        settle(cx);
    }

    fn click_label(window: &mut Window, label: &str, cx: &mut App) {
        let id = window.find_by_label(label).path().last().unwrap().clone();
        window.click(id, cx);
    }

    fn shown(browser: &Entity<Browser>, cx: &App) -> PathBuf {
        browser.read(cx).path().to_owned()
    }

    #[gpui_kit::test]
    async fn a_package_opens_through_the_system_and_a_plain_folder_is_entered(
        cx: &mut TestAppContext,
    ) {
        let root = tempdir().unwrap();
        let package = root.path().join("Calc.app");
        let plain = root.path().join("Plain");
        std::fs::create_dir(&package).unwrap();
        std::fs::create_dir(&plain).unwrap();
        let finder = PretendFinder::default().install(cx);
        let (window, browser) = open(root.path(), cx).await;

        frame(cx, window, |window, cx| {
            window.press("down", cx);
            assert_eq!(window.find_by_label("Calc.app").selected(), Some(true));
            window.press("enter", cx);
        });
        frame(cx, window, |window, cx| {
            // Finder opens the package and Folio stays where it was.
            assert_eq!(finder.opened(), std::slice::from_ref(&package));
            assert_eq!(shown(&browser, cx), root.path());
            window.press("down", cx);
            window.press("enter", cx);
        });
        frame(cx, window, |_, cx| {
            assert_eq!(shown(&browser, cx), plain);
            assert_eq!(finder.opened().len(), 1);
        });
    }

    #[gpui_kit::test]
    async fn leaving_before_the_package_answer_arrives_neither_opens_nor_navigates(
        cx: &mut TestAppContext,
    ) {
        let root = tempdir().unwrap();
        let package = root.path().join("Calc.app");
        let plain = root.path().join("Plain");
        std::fs::create_dir(&package).unwrap();
        std::fs::create_dir(&plain).unwrap();
        let finder = PretendFinder::default().install(cx);
        let (window, browser) = open(root.path(), cx).await;

        cx.update_window(window, |_, window, cx| {
            browser.update(cx, |browser, cx| {
                // The question about the package is still pending when the
                // user goes somewhere else.
                browser.open_folder(package.clone(), window, cx);
                browser.visit(plain.clone(), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(cx.update(|cx| shown(&browser, cx)), plain);
        assert!(finder.opened().is_empty());

        // The newest activation wins over an older pending one.
        let other = root.path().join("Letter.pages");
        std::fs::create_dir(&other).unwrap();
        cx.update_window(window, |_, window, cx| {
            browser.update(cx, |browser, cx| {
                browser.open_folder(other.clone(), window, cx);
                browser.open_folder(package.clone(), window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(finder.opened(), [package]);
    }

    #[gpui_kit::test]
    async fn properties_can_browse_a_package_on_purpose(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        let package = root.path().join("Letter.pages");
        std::fs::create_dir(&package).unwrap();
        std::fs::write(package.join("index.xml"), b"<doc/>").unwrap();
        let finder = PretendFinder::default().install(cx);
        let (window, browser) = open(root.path(), cx).await;

        frame(cx, window, |window, cx| window.press("down", cx));
        show_properties(&browser, cx);
        frame(cx, window, |window, cx| {
            assert!(window.find("package-open").visible());
            window.click("package-browse", cx);
        });
        frame(cx, window, |window, cx| {
            assert_eq!(shown(&browser, cx), package);
            assert!(window.try_find_by_label("index.xml").is_some());
            assert!(finder.opened().is_empty());
        });
    }

    #[gpui_kit::test]
    async fn properties_open_a_package_with_the_system(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        let package = root.path().join("Calc.app");
        std::fs::create_dir(&package).unwrap();
        let finder = PretendFinder::default().install(cx);
        let (window, browser) = open(root.path(), cx).await;

        frame(cx, window, |window, cx| window.press("down", cx));
        show_properties(&browser, cx);
        frame(cx, window, |window, cx| window.click("package-open", cx));
        frame(cx, window, |_, cx| {
            assert_eq!(finder.opened(), std::slice::from_ref(&package));
            assert_eq!(shown(&browser, cx), root.path());
        });
    }

    #[gpui_kit::test]
    async fn a_system_without_tags_shows_no_tag_controls(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        std::fs::write(root.path().join("note.txt"), b"x").unwrap();
        let (window, browser) = open(root.path(), cx).await;

        frame(cx, window, |window, cx| window.press("down", cx));
        show_properties(&browser, cx);
        frame(cx, window, |window, _| {
            assert!(window.try_find("tag-name").is_none());
            assert!(window.try_find("add-tag").is_none());
        });
    }

    fn select_note_with_tags(finder: &PretendFinder, root: &Path, tags: Vec<ItemTag>) -> PathBuf {
        let note = root.join("note.txt");
        finder.tags.lock().unwrap().insert(note.clone(), tags);
        note
    }

    #[gpui_kit::test]
    async fn tags_are_added_by_color_and_by_typed_name(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        std::fs::write(root.path().join("note.txt"), b"x").unwrap();
        let finder = PretendFinder::default().install(cx);
        let note = select_note_with_tags(&finder, root.path(), vec![tag("Work", TagColor::None)]);
        let (window, browser) = open(root.path(), cx).await;

        frame(cx, window, |window, cx| window.press("down", cx));
        show_properties(&browser, cx);
        frame(cx, window, |window, cx| {
            assert!(window.try_find_by_label("Remove tag Work").is_some());
            click_label(window, "Add Red tag", cx);
        });
        settle(cx);
        frame(cx, window, |window, cx| {
            assert!(window.try_find_by_label("Remove tag Red").is_some());
            window.click("tag-name", cx);
            window.input("Projekt Łódź", cx);
            window.click("add-tag", cx);
        });
        settle(cx);
        frame(cx, window, |window, cx| {
            assert!(
                window
                    .try_find_by_label("Remove tag Projekt Łódź")
                    .is_some()
            );
            let typed = browser.read(cx).finder.tag_name.read(cx).value();
            assert_eq!(typed.as_ref(), "");
            window.click("tag-name", cx);
            window.input("blue", cx);
            window.press("enter", cx);
        });
        settle(cx);
        assert_eq!(
            finder.tags_of(&note),
            [
                tag("Work", TagColor::None),
                tag("Red", TagColor::Red),
                tag("Projekt Łódź", TagColor::None),
                tag("Blue", TagColor::Blue),
            ]
        );
    }

    #[gpui_kit::test]
    async fn an_edit_never_discards_tags_added_elsewhere(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        std::fs::write(root.path().join("note.txt"), b"x").unwrap();
        let finder = PretendFinder::default().install(cx);
        let note = select_note_with_tags(
            &finder,
            root.path(),
            vec![tag("Work", TagColor::None), tag("Old", TagColor::Gray)],
        );
        let (window, browser) = open(root.path(), cx).await;

        frame(cx, window, |window, cx| window.press("down", cx));
        show_properties(&browser, cx);
        // Properties shows Work and Old. Meanwhile Finder tags the item again.
        finder
            .tags
            .lock()
            .unwrap()
            .get_mut(&note)
            .unwrap()
            .push(tag("From Finder", TagColor::Green));
        frame(cx, window, |window, cx| {
            click_label(window, "Remove tag Old", cx);
        });
        settle(cx);
        assert_eq!(
            finder.tags_of(&note),
            [
                tag("Work", TagColor::None),
                tag("From Finder", TagColor::Green)
            ]
        );
        // The panel now shows what is stored, including the outside tag.
        frame(cx, window, |window, _| {
            assert!(window.try_find_by_label("Remove tag From Finder").is_some());
            assert!(window.try_find_by_label("Remove tag Old").is_none());
        });
    }

    #[gpui_kit::test]
    async fn unreadable_tags_are_left_alone(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        std::fs::write(root.path().join("note.txt"), b"x").unwrap();
        let finder = PretendFinder::default().install(cx);
        finder.damaged.store(true, Ordering::Relaxed);
        let (window, browser) = open(root.path(), cx).await;

        frame(cx, window, |window, cx| window.press("down", cx));
        show_properties(&browser, cx);
        frame(cx, window, |window, _| {
            assert!(window.find("tags-unreadable").visible());
            assert!(window.try_find("add-tag").is_none());
            assert!(window.try_find("tag-name").is_none());
        });
        // Even a direct request cannot write over tags that were not understood.
        let result = change_tags(
            &finder.services(),
            &root.path().join("note.txt"),
            &TagEdit::Add(tag("New", TagColor::None)),
        );
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert_eq!(finder.writes.load(Ordering::Relaxed), 0);
    }

    #[gpui_kit::test]
    async fn a_refused_edit_is_reported_and_changes_nothing(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        std::fs::write(root.path().join("note.txt"), b"x").unwrap();
        let finder = PretendFinder::default().install(cx);
        finder.refuse_writes.store(true, Ordering::Relaxed);
        let note = select_note_with_tags(&finder, root.path(), vec![tag("Work", TagColor::None)]);
        let (window, browser) = open(root.path(), cx).await;

        frame(cx, window, |window, cx| window.press("down", cx));
        show_properties(&browser, cx);
        frame(cx, window, |window, cx| {
            click_label(window, "Add Blue tag", cx);
        });
        settle(cx);
        settle(cx);
        frame(cx, window, |_, cx| {
            let notice = browser.read(cx).notice.clone().unwrap();
            assert!(notice.contains("Could not change Finder tags"), "{notice}");
            assert!(notice.contains("Permission denied"), "{notice}");
        });
        assert_eq!(finder.tags_of(&note), [tag("Work", TagColor::None)]);
    }

    #[gpui_kit::test]
    async fn only_one_tag_edit_runs_at_a_time(cx: &mut TestAppContext) {
        let root = tempdir().unwrap();
        std::fs::write(root.path().join("note.txt"), b"x").unwrap();
        let finder = PretendFinder::default().install(cx);
        let note = select_note_with_tags(&finder, root.path(), Vec::new());
        let (window, browser) = open(root.path(), cx).await;

        frame(cx, window, |window, cx| window.press("down", cx));
        show_properties(&browser, cx);
        cx.update_window(window, |_, window, cx| {
            browser.update(cx, |browser, cx| {
                for color in [TagColor::Red, TagColor::Blue] {
                    let tag = tag(color.label(), color);
                    browser.edit_tags(note.clone(), TagEdit::Add(tag), false, window, cx);
                }
            });
        })
        .unwrap();
        settle(cx);
        // The second request arrived while the first was still being written.
        assert_eq!(finder.tags_of(&note), [tag("Red", TagColor::Red)]);
        assert_eq!(finder.writes.load(Ordering::Relaxed), 1);
    }
}
