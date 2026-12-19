use super::{
    Browser,
    finder::{FinderDetails, FinderServices},
    projection::{Layout, bytes, timestamp},
    syntax::{self, CodeLine, TokenKind},
};
use folio_core::EntryKind;
use gpui_kit::{
    assets::IconName,
    component::{
        ActiveTheme, Icon, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        h_flex,
        scroll::ScrollableElement,
        text::TextView,
        v_flex,
    },
    prelude::FluentBuilder,
    *,
};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read},
    ops::Range,
    path::{Path, PathBuf},
    process::Child,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TEXT: usize = 64 * 1024;
const MAX_CODE_LINES: usize = 300;
const CACHE_LIMIT: usize = 512;

#[derive(Default)]
pub(super) struct Media {
    pub preview: Option<Preview>,
    pub open: bool,
    pub properties: bool,
    pub quick_look: bool,
    preview_task: Option<Task<()>>,
    preview_cancel: Option<Arc<AtomicBool>>,
    pub details: HashMap<usize, Details>,
    icons: HashMap<String, Option<Arc<RenderImage>>>,
    loading: Option<Task<()>>,
    audio_player: Option<Child>,
    pub audio_playing: bool,
}

#[derive(Default)]
pub(super) struct Details {
    pub size: String,
    pub date: String,
    pub link_target: Option<String>,
    /// The cloud sync state, for items a provider manages.
    pub cloud: Option<folio_platform::CloudState>,
    icon_key: String,
    thumbnail: Option<Arc<RenderImage>>,
    meta_checked: bool,
    thumb_checked: bool,
}

pub(super) enum PreviewBody {
    Plain,
    Markdown(String),
    Code {
        language: &'static str,
        lines: Vec<CodeLine>,
    },
    Font {
        format: &'static str,
        outline: String,
    },
    Audio {
        format: &'static str,
        path: PathBuf,
    },
    Video {
        format: &'static str,
        path: PathBuf,
    },
    Office {
        format: &'static str,
    },
    /// The content is only in the cloud. Nothing was read.
    OnlineOnly {
        path: PathBuf,
    },
    Properties {
        path: PathBuf,
        attrs: Option<folio_platform::FileAttributes>,
        extended: Vec<(String, String)>,
        open_with_apps: Vec<folio_platform::OpenWithApp>,
        /// Packages and Finder tags, on systems that have them.
        finder: FinderDetails,
        is_dir: bool,
    },
}

pub(super) struct Preview {
    pub title: String,
    pub text: String,
    pub image: Option<Arc<RenderImage>>,
    pub body: PreviewBody,
    pub path: Option<PathBuf>,
}

impl Media {
    #[cfg(feature = "native-benchmark")]
    pub(super) fn has_thumbnail(&self, id: usize) -> bool {
        self.details
            .get(&id)
            .is_some_and(|detail| detail.thumbnail.is_some())
    }

    #[cfg(feature = "native-benchmark")]
    pub(super) fn has_image_preview(&self) -> bool {
        self.preview
            .as_ref()
            .is_some_and(|preview| preview.image.is_some())
    }

    pub(super) fn stop_audio(&mut self) {
        if let Some(mut child) = self.audio_player.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.audio_playing = false;
    }

    pub(super) fn cancel_preview(&mut self) {
        if let Some(flag) = self.preview_cancel.take() {
            flag.store(true, Ordering::Relaxed);
        }
        self.preview_task = None;
    }

    pub(super) fn cancel_loading(&mut self) {
        self.loading = None;
    }

    pub(super) fn reset(&mut self, cx: &mut App) {
        self.loading = None;
        self.cancel_preview();
        self.stop_audio();
        self.clear_details(cx);
        if let Some(preview) = self.preview.take()
            && let Some(image) = preview.image
        {
            cx.drop_image(image, None);
        }
    }

    fn clear_details(&mut self, cx: &mut App) {
        for (_, detail) in self.details.drain() {
            if let Some(image) = detail.thumbnail {
                cx.drop_image(image, None);
            }
        }
    }

    pub(super) fn release(&mut self, cx: &mut App) {
        self.reset(cx);
        for image in self.icons.drain().filter_map(|(_, image)| image) {
            cx.drop_image(image, None);
        }
    }

    pub(super) fn image(&self, id: usize, grid: bool) -> Option<Arc<RenderImage>> {
        let detail = self.details.get(&id)?;
        if grid && detail.thumbnail.is_some() {
            return detail.thumbnail.clone();
        }
        self.icons.get(&detail.icon_key)?.clone()
    }
}

fn render_image(mut pixels: image::RgbaImage) -> Arc<RenderImage> {
    // GPUI's texture atlas consumes BGRA.
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new([image::Frame::new(pixels)]))
}

fn decode(data: Vec<u8>, edge: u32) -> io::Result<Arc<RenderImage>> {
    let mut reader = image::ImageReader::new(io::Cursor::new(data)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().map_err(io::Error::other)?;
    let reduced = if image.width() > edge || image.height() > edge {
        image.thumbnail(edge, edge)
    } else {
        image
    };
    Ok(render_image(reduced.into_rgba8()))
}

fn supported_image(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "png" | "jpeg" | "jpg" | "bmp" | "gif" | "webp"
    )
}

fn read_image(path: &Path, edge: u32) -> io::Result<Arc<RenderImage>> {
    let mut data = Vec::new();
    fs::File::open(path)?
        .take(MAX_DECODE_BYTES + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > MAX_DECODE_BYTES {
        return Err(io::Error::other("Image exceeds preview limit"));
    }
    decode(data, edge)
}

fn read_limited_text(path: &Path) -> io::Result<(String, bool, bool)> {
    let mut data = vec![];
    fs::File::open(path)?
        .take(MAX_TEXT as u64 + 1)
        .read_to_end(&mut data)?;
    let truncated = data.len() > MAX_TEXT;
    data.truncate(MAX_TEXT);
    let binary = data.contains(&0);
    let text = if binary {
        String::new()
    } else {
        String::from_utf8_lossy(&data).into_owned()
    };
    Ok((text, truncated, binary))
}

#[cfg(test)]
pub(super) fn inspect(path: &Path, properties: bool) -> io::Result<Preview> {
    inspect_cancellable(
        path,
        properties,
        &AtomicBool::new(false),
        &FinderServices::system(),
    )
}

fn inspect_cancellable(
    path: &Path,
    properties: bool,
    cancelled: &AtomicBool,
    finder: &FinderServices,
) -> io::Result<Preview> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    let title = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let meta = fs::symlink_metadata(path)?;
    let mut result = Preview {
        title,
        text: String::new(),
        image: None,
        body: PreviewBody::Plain,
        path: Some(path.to_owned()),
    };
    if properties {
        let link = folio_platform::inspect_link(path);
        let kind = if let Some(ref info) = link {
            info.kind.label()
        } else if folio_platform::is_redirect(&meta) {
            "Link or reparse point"
        } else if meta.is_dir() {
            "Folder"
        } else {
            "File"
        };
        let modified = meta.modified().map(timestamp).unwrap_or_default();
        let created = meta.created().map(timestamp).unwrap_or_default();
        let access = if meta.permissions().readonly() {
            "Read-only"
        } else {
            "Read-only flag off"
        };
        let size = if meta.is_file() {
            bytes(meta.len())
        } else {
            "—".to_string()
        };
        result.text = format!(
            "{kind}  ·  {size}\n\nLocation\n{}\n\nCreated\n{created}\n\nModified\n{modified}\n\n{access}",
            path.display()
        );
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            result
                .text
                .push_str(&format!("\nAttributes  0x{:X}", meta.file_attributes()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            result
                .text
                .push_str(&format!("\nMode  {:o}", meta.permissions().mode()));
        }
        let mut extended = folio_platform::extended_metadata(path);
        if let Some(state) = folio_platform::cloud_state(path, &meta) {
            extended.push(("Cloud status".into(), cloud_summary(&state)));
        }
        if let Some(original) =
            folio_core::cloud::conflict_original(&result.title, computer_name().as_deref())
        {
            extended.push((
                "Sync conflict".into(),
                format!("This looks like a conflicting copy of “{original}”."),
            ));
        }
        result.body = PreviewBody::Properties {
            path: path.to_owned(),
            attrs: folio_platform::read_attributes(path).ok(),
            extended,
            open_with_apps: if meta.is_file() && !folio_platform::is_placeholder(path, &meta) {
                folio_platform::list_open_with_apps(path)
            } else {
                Vec::new()
            },
            finder: finder.inspect(path, &meta),
            is_dir: meta.is_dir() && !folio_platform::is_redirect(&meta),
        };
        return Ok(result);
    }

    if let Some(link) = folio_platform::inspect_link(path) {
        let target = link
            .target
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "Unresolved target".into());
        let state = if link.broken { " (broken)" } else { "" };
        result.text = format!("{}\nTarget: {target}{state}", link.kind.label());
        return Ok(result);
    }

    if folio_platform::is_placeholder(path, &meta) {
        // Never read it: that would make the provider download the file.
        result.text =
            "This item is stored online only. Folio does not download files to preview them."
                .into();
        result.body = PreviewBody::OnlineOnly {
            path: path.to_owned(),
        };
    } else if !meta.is_file() || folio_platform::is_redirect(&meta) {
        result.text = "Preview unavailable for folders and links.".into();
    } else if supported_image(path) {
        if meta.len() > MAX_DECODE_BYTES {
            return Err(io::Error::other("Image exceeds preview limit"));
        }
        result.image = Some(read_image(path, 1024)?);
        result.text = format!("Image · {}", bytes(meta.len()));
    } else if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
    {
        if meta.len() > MAX_DECODE_BYTES {
            return Err(io::Error::other("PDF exceeds preview limit"));
        }
        result.image = Some(decode(folio_platform::pdf_page(path)?, 1024)?);
        result.text = format!("PDF document · {}", bytes(meta.len()));
    } else if let Some(format) = syntax::is_audio(path) {
        result.text = format!("{format} · {}", bytes(meta.len()));
        result.body = PreviewBody::Audio {
            format,
            path: path.to_owned(),
        };
    } else if let Some(format) = syntax::is_video(path) {
        result.text = format!("{format} · {}", bytes(meta.len()));
        if meta.len() <= MAX_DECODE_BYTES
            && let Ok(thumb) = folio_platform::quick_look_thumbnail(path, 512)
        {
            result.image = decode(thumb, 512).ok();
        }
        result.body = PreviewBody::Video {
            format,
            path: path.to_owned(),
        };
    } else if let Some(format) = syntax::is_font(path) {
        let outline = syntax::inspect_font_summary(path).unwrap_or_else(|_| "Font".into());
        result.text = format!("{format} · {}", bytes(meta.len()));
        result.body = PreviewBody::Font { format, outline };
    } else if let Some(format) = syntax::is_office(path) {
        if meta.len() > MAX_DECODE_BYTES {
            return Err(io::Error::other("Document exceeds preview limit"));
        }
        if let Ok(thumb) = folio_platform::quick_look_thumbnail(path, 512) {
            result.image = decode(thumb, 512).ok();
        }
        result.text = syntax::extract_office_excerpt(path, 8_000)?;
        result.body = PreviewBody::Office { format };
    } else if folio_core::archive::is_supported_archive(path) {
        let format =
            folio_core::archive::ArchiveFormat::detect(path).map_or("Archive", |f| f.label());
        match folio_core::archive::list_entries(
            path,
            None,
            &folio_core::archive::ArchiveLimits::default(),
        ) {
            Ok(entries) => {
                let sample: Vec<String> = entries
                    .iter()
                    .take(15)
                    .map(|e| {
                        if e.is_dir {
                            format!("{}/", e.path)
                        } else {
                            format!("{} ({})", e.path, bytes(e.size))
                        }
                    })
                    .collect();
                let more = if entries.len() > 15 {
                    format!("\n… and {} more entries", entries.len() - 15)
                } else {
                    String::new()
                };
                result.text = format!(
                    "{format} archive · {} entries · {}\n\n{}{more}",
                    entries.len(),
                    bytes(meta.len()),
                    sample.join("\n")
                );
            }
            Err(err) => {
                result.text = format!("{format} archive · {}\n{err}", bytes(meta.len()));
            }
        }
    } else if syntax::is_markdown(path) {
        let (mut text, truncated, binary) = read_limited_text(path)?;
        if binary {
            result.text = "No text preview available.".into();
        } else {
            if truncated {
                text.push_str("\n\n… Preview limited to 64 KiB.");
            }
            result.text = text.clone();
            result.body = PreviewBody::Markdown(text);
        }
    } else if let Some(language) = syntax::detect_code_language(path) {
        let (mut text, truncated, binary) = read_limited_text(path)?;
        if binary {
            result.text = "No text preview available.".into();
        } else {
            let lines = syntax::highlight_code(&text, MAX_CODE_LINES);
            if truncated {
                text.push_str("\n… Preview limited to 64 KiB.");
            }
            result.text = text;
            result.body = PreviewBody::Code { language, lines };
        }
    } else {
        let (text, truncated, binary) = read_limited_text(path)?;
        result.text = if binary {
            "No text preview available.".into()
        } else if text.is_empty() {
            "Empty file".into()
        } else {
            text
        };
        if truncated {
            result.text.push_str("\n… Preview limited to 64 KiB.")
        }
    }
    Ok(result)
}

impl Browser {
    pub(super) fn request_media(&mut self, visible: Range<usize>, cx: &mut Context<Self>) {
        if self.media.loading.is_some() || self.archive_view.is_some() {
            return;
        }
        let grid = matches!(self.options.layout, Layout::Grid | Layout::Gallery);
        let details = self.options.layout == Layout::Details;
        let visible_ids: HashSet<usize> = visible
            .clone()
            .filter_map(|row| self.rows.get(row).copied())
            .collect();
        let mut requests = vec![];
        let mut missing = HashSet::new();
        for row in visible {
            let Some(&id) = self.rows.get(row) else {
                continue;
            };
            if let Some(existing) = self.media.details.get(&id) {
                let needs_thumb = grid && !existing.thumb_checked;
                let needs_meta = details && !existing.meta_checked;
                if !needs_thumb && !needs_meta {
                    continue;
                }
            }
            let entry = self.directory.entry(id);
            let folder = entry.kind() == EntryKind::Folder;
            let is_link = entry.kind() == EntryKind::Link;
            let key = if folder {
                "/".into()
            } else {
                entry.extension().to_string_lossy().to_ascii_lowercase()
            };
            let icon = !self.media.icons.contains_key(&key) && missing.insert(key.clone());
            requests.push((
                id,
                self.path().join(entry.name()),
                key,
                folder,
                is_link,
                icon,
            ));
        }
        if requests.is_empty() {
            return;
        }
        let work = cx.background_spawn(async move {
            let mut loaded = Vec::new();
            for (id, path, key, folder, is_link, icon) in requests {
                let mut detail = Details {
                    icon_key: key,
                    meta_checked: details || grid,
                    thumb_checked: grid,
                    ..Default::default()
                };
                if is_link && let Some(link) = folio_platform::inspect_link(&path) {
                    detail.link_target = link.target.map(|t| {
                        if link.broken {
                            format!("→ {} (broken)", t.display())
                        } else {
                            format!("→ {}", t.display())
                        }
                    });
                }
                // The cloud state needs the item's attributes, so they are read
                // for every visible row.
                if let Ok(meta) = fs::symlink_metadata(&path) {
                    detail.cloud = folio_platform::cloud_state(&path, &meta);
                    if meta.is_file() {
                        detail.size = bytes(meta.len());
                    }
                    if let Ok(date) = meta.modified() {
                        detail.date = timestamp(date);
                    }
                    if grid
                        && meta.is_file()
                        && meta.len() <= 8 * 1024 * 1024
                        && supported_image(&path)
                        && !folio_platform::is_redirect(&meta)
                        && !folio_platform::is_placeholder(&path, &meta)
                    {
                        detail.thumbnail = read_image(&path, 128).ok();
                    }
                }
                let native = icon.then(|| {
                    folio_platform::icon(&path, folder)
                        .ok()
                        .and_then(|(w, h, pixels)| image::RgbaImage::from_raw(w, h, pixels))
                        .map(render_image)
                });
                loaded.push((id, detail, native));
            }
            loaded
        });
        self.media.loading = Some(cx.spawn(async move |this, cx| {
            let loaded = work.await;
            let _ = this.update(cx, |this, cx| {
                let media = &mut this.media;
                if media.details.len() + loaded.len() > CACHE_LIMIT {
                    // Evict off-screen entries only so visible icons and thumbnails never flash.
                    let mut dropped = Vec::new();
                    media.details.retain(|id, detail| {
                        let keep = visible_ids.contains(id);
                        if !keep && let Some(image) = detail.thumbnail.take() {
                            dropped.push(image);
                        }
                        keep
                    });
                    for image in dropped {
                        cx.drop_image(image, None);
                    }
                }
                if media.icons.len() >= CACHE_LIMIT {
                    let active_keys: HashSet<String> =
                        media.details.values().map(|d| d.icon_key.clone()).collect();
                    let mut dropped = Vec::new();
                    media.icons.retain(|key, image| {
                        let keep = active_keys.contains(key);
                        if !keep && let Some(img) = image.take() {
                            dropped.push(img);
                        }
                        keep
                    });
                    for image in dropped {
                        cx.drop_image(image, None);
                    }
                }
                for (id, detail, icon) in loaded {
                    if let Some(icon) = icon {
                        media.icons.insert(detail.icon_key.clone(), icon);
                    }
                    media.details.insert(id, detail);
                }
                media.loading = None;
                this.notify_listing(cx);
            });
        }));
    }

    pub(super) fn toggle_quick_look(&mut self, cx: &mut Context<Self>) {
        self.media.quick_look = !self.media.quick_look;
        if self.media.quick_look {
            self.media.properties = false;
            self.update_preview(cx);
        } else {
            self.media.stop_audio();
        }
        cx.notify();
    }

    pub(super) fn toggle_audio_playback(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.media.audio_playing {
            self.media.stop_audio();
            cx.notify();
            return;
        }
        #[cfg(target_os = "macos")]
        {
            match std::process::Command::new("/usr/bin/afplay")
                .arg(&path)
                .spawn()
            {
                Ok(child) => {
                    self.media.audio_player = Some(child);
                    self.media.audio_playing = true;
                }
                Err(err) => {
                    self.notice = Some(format!("Audio playback failed: {err}"));
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            if let Err(err) = folio_platform::open_default(&path) {
                self.notice = Some(format!("Could not open audio file: {err}"));
            }
        }
        cx.notify();
    }

    pub(super) fn update_preview(&mut self, cx: &mut Context<Self>) {
        self.media.cancel_preview();
        self.media.stop_audio();
        if let Some(preview) = self.media.preview.take()
            && let Some(image) = preview.image
        {
            cx.drop_image(image, None);
        }
        let needs_preview =
            self.media.open || self.media.quick_look || self.options.layout == Layout::Gallery;
        if !needs_preview {
            return;
        }
        if let Some(archive) = &self.archive_view {
            let Some(pos) = self.cursor else { return };
            let Some(entry) = archive.visible.get(pos).cloned() else {
                return;
            };
            if entry.is_dir {
                self.media.preview = Some(Preview {
                    title: entry.name,
                    text: "Folder inside archive".into(),
                    image: None,
                    body: PreviewBody::Plain,
                    path: None,
                });
                cx.notify();
                return;
            }
            let archive_path = archive.archive_path.clone();
            let password = archive.password.clone();
            let full_path = entry.full_path.clone();
            let title = entry.name.clone();
            self.media.preview_task = Some(cx.spawn(async move |this, cx| {
                let preview = cx
                    .background_spawn(async move {
                        match folio_core::archive::read_entry_preview(
                            &archive_path,
                            &full_path,
                            password.as_deref(),
                            MAX_TEXT,
                        ) {
                            Ok(bytes) => {
                                let text = if bytes.contains(&0) {
                                    format!("Binary archive entry ({} bytes read)", bytes.len())
                                } else {
                                    String::from_utf8_lossy(&bytes).into_owned()
                                };
                                Preview {
                                    title,
                                    text,
                                    image: None,
                                    body: PreviewBody::Plain,
                                    path: None,
                                }
                            }
                            Err(err) => Preview {
                                title,
                                text: format!("Could not preview entry: {err}"),
                                image: None,
                                body: PreviewBody::Plain,
                                path: None,
                            },
                        }
                    })
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.media.preview = Some(preview);
                    cx.notify();
                });
            }));
            return;
        }
        let Some(id) = self.selected_id() else { return };
        let path: PathBuf = self.path().join(self.directory.entry(id).name());
        let properties = self.media.properties && !self.media.quick_look;
        let finder = FinderServices::from_cx(cx);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.media.preview_cancel = Some(cancelled.clone());
        self.media.preview_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(80))
                .await;
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            let flag = cancelled.clone();
            let preview = cx
                .background_spawn(async move {
                    inspect_cancellable(&path, properties, &flag, &finder).unwrap_or_else(|error| {
                        Preview {
                            title: "Preview unavailable".into(),
                            text: error.to_string(),
                            image: None,
                            body: PreviewBody::Plain,
                            path: Some(path),
                        }
                    })
                })
                .await;
            if cancelled.load(Ordering::Relaxed) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.media.preview = Some(preview);
                cx.notify();
            });
        }));
    }

    pub(super) fn render_preview_content(
        &self,
        preview: &Preview,
        large: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // Built first because it needs `cx` for its handlers, which `theme`
        // keeps borrowed below.
        let mut finder_section = match &preview.body {
            PreviewBody::Properties { path, finder, .. } => {
                self.render_finder_details(path, finder, cx)
            }
            _ => None,
        };
        let theme = cx.theme();
        let mut content = v_flex().gap_3().w_full();
        if let Some(image) = &preview.image {
            content = content.child(
                img(image.clone())
                    .object_fit(ObjectFit::Contain)
                    .w_full()
                    .h(if large { rems(24.) } else { rems(14.) }),
            );
        }
        match &preview.body {
            PreviewBody::Plain => {
                content = content.child(div().text_sm().child(preview.text.clone()));
            }
            PreviewBody::OnlineOnly { path } => {
                let download = path.clone();
                content = content
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(IconName::Cloud).text_color(theme.muted_foreground))
                            .child(div().text_sm().child("Online only")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(preview.text.clone()),
                    )
                    .child(
                        Button::new("preview-download")
                            .primary()
                            .small()
                            .icon(Icon::new(IconName::Download))
                            .label("Download")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.download_paths(vec![download.clone()], cx);
                            })),
                    );
            }
            PreviewBody::Markdown(md) => {
                content = content.child(TextView::markdown("preview-md", md.clone()));
            }
            PreviewBody::Code { language, lines } => {
                let mut code_box = v_flex()
                    .p_2()
                    .rounded_md()
                    .bg(theme.muted)
                    .gap_0p5()
                    .text_xs()
                    .child(
                        div()
                            .text_color(theme.muted_foreground)
                            .pb_1()
                            .child(format!("{language} · {} lines", lines.len())),
                    );
                for line in lines {
                    let mut row = h_flex().gap_2().w_full().child(
                        div()
                            .w_8()
                            .text_right()
                            .flex_shrink_0()
                            .text_color(theme.muted_foreground)
                            .child(line.number.to_string()),
                    );
                    let mut spans = h_flex().flex_wrap().flex_1().min_w_0();
                    for (kind, text) in &line.tokens {
                        let color = match kind {
                            TokenKind::Plain => theme.foreground,
                            TokenKind::Keyword => theme.primary,
                            TokenKind::StringLit => theme.success,
                            TokenKind::Comment => theme.muted_foreground,
                            TokenKind::Number => theme.warning,
                        };
                        spans = spans.child(div().text_color(color).child(text.clone()));
                    }
                    row = row.child(spans);
                    code_box = code_box.child(row);
                }
                content = content.child(code_box);
            }
            PreviewBody::Font { format, outline } => {
                content = content.child(
                    v_flex()
                        .p_3()
                        .rounded_md()
                        .bg(theme.muted)
                        .gap_2()
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("{format} · {outline}")),
                        )
                        .child(
                            div()
                                .text_2xl()
                                .font_weight(FontWeight::BOLD)
                                .child("Aa Bb Cc Dd Ee Ff"),
                        )
                        .child(
                            div()
                                .text_lg()
                                .child("The quick brown fox jumps over the lazy dog."),
                        )
                        .child(div().text_sm().child("0123456789 !@#$%^&*() []{}"))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(preview.text.clone()),
                        ),
                );
            }
            PreviewBody::Audio { format, path } => {
                let play_path = path.clone();
                let playing = self.media.audio_playing;
                content = content.child(
                    v_flex()
                        .p_3()
                        .rounded_md()
                        .bg(theme.muted)
                        .gap_2()
                        .child(div().font_weight(FontWeight::MEDIUM).child(*format))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(preview.text.clone()),
                        )
                        .child(
                            h_flex().gap_2().child(
                                Button::new("audio-play-toggle")
                                    .primary()
                                    .small()
                                    .label(if playing { "Stop audio" } else { "Play audio" })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.toggle_audio_playback(play_path.clone(), cx);
                                    })),
                            ),
                        ),
                );
            }
            PreviewBody::Video { format, path } => {
                let open_path = path.clone();
                content = content.child(
                    v_flex()
                        .p_3()
                        .rounded_md()
                        .bg(theme.muted)
                        .gap_2()
                        .child(div().font_weight(FontWeight::MEDIUM).child(*format))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(preview.text.clone()),
                        )
                        .child(
                            Button::new("video-open-player")
                                .primary()
                                .small()
                                .label("Play in default player")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_default_app(open_path.clone(), cx);
                                })),
                        ),
                );
            }
            PreviewBody::Office { format } => {
                content = content
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(*format),
                    )
                    .child(div().text_sm().child(preview.text.clone()));
            }
            PreviewBody::Properties {
                path,
                attrs,
                extended,
                open_with_apps,
                is_dir,
                ..
            } => {
                content = content.child(div().text_sm().child(preview.text.clone()));
                if *is_dir {
                    let size_path = path.clone();
                    let computed = self.folder_sizes.get(path).cloned();
                    let size_label = computed.unwrap_or_else(|| "Not calculated".into());
                    content = content.child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .flex_1()
                                    .child(format!("Folder size: {size_label}")),
                            )
                            .child(
                                Button::new("calc-prop-size")
                                    .outline()
                                    .xsmall()
                                    .label("Calculate")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.calculate_folder_size_for(size_path.clone(), cx);
                                    })),
                            ),
                    );
                }
                if let Some(section) = finder_section.take() {
                    content = content.child(section);
                }
                if let Some(attrs) = attrs {
                    let ro_path = path.clone();
                    let readonly = attrs.readonly;
                    content = content.child(
                        v_flex()
                            .gap_1()
                            .pt_2()
                            .border_t_1()
                            .border_color(theme.border)
                            .child(
                                div()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Permissions & attributes"),
                            )
                            .child(
                                Checkbox::new("prop-readonly")
                                    .small()
                                    .label("Read-only")
                                    .checked(readonly)
                                    .on_change(cx.listener(move |this, _, _, cx| {
                                        this.toggle_readonly_attribute(
                                            ro_path.clone(),
                                            !readonly,
                                            cx,
                                        );
                                    })),
                            ),
                    );
                    if let Some(mode) = attrs.unix_mode {
                        let exec_path = path.clone();
                        let executable = mode & 0o111 != 0;
                        let new_mode = if executable {
                            mode & !0o111
                        } else {
                            mode | 0o111
                        };
                        content = content.child(
                            Checkbox::new("prop-executable")
                                .small()
                                .label(format!("Executable (mode {:04o})", mode))
                                .checked(executable)
                                .on_change(cx.listener(move |this, _, _, cx| {
                                    this.set_unix_mode_attribute(exec_path.clone(), new_mode, cx);
                                })),
                        );
                    }
                }
                if !extended.is_empty() {
                    let mut meta_box = v_flex()
                        .gap_1()
                        .pt_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Extended metadata"),
                        );
                    for (key, value) in extended {
                        meta_box = meta_box.child(
                            v_flex()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(key.clone()),
                                )
                                .child(div().text_xs().child(value.clone())),
                        );
                    }
                    content = content.child(meta_box);
                }
                if !open_with_apps.is_empty() {
                    let mut open_box = v_flex()
                        .gap_1()
                        .pt_2()
                        .border_t_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Open with"),
                        );
                    for (idx, app) in open_with_apps.iter().take(6).enumerate() {
                        let app_path = app.path.clone();
                        open_box = open_box.child(
                            Button::new(("open-with-app", idx))
                                .ghost()
                                .xsmall()
                                .w_full()
                                .justify_start()
                                .label(app.name.clone())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open_with_selected(app_path.clone(), cx);
                                })),
                        );
                    }
                    content = content.child(open_box);
                }
            }
        }
        content.into_any_element()
    }

    pub(super) fn preview_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = v_flex()
            .id("preview-panel")
            .bg(
                if crate::backdrop(cx) == WindowBackgroundAppearance::Opaque {
                    cx.theme().background
                } else {
                    cx.theme().background.opacity(0.84)
                },
            )
            .w_72()
            .h_full()
            .border_l_1()
            .border_color(cx.theme().border)
            .p_3()
            .gap_3()
            .text_sm();
        if let Some(preview) = &self.media.preview {
            panel = panel
                .child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(preview.title.clone()),
                        )
                        .child(
                            Button::new("close-preview")
                                .ghost()
                                .xsmall()
                                .icon(Icon::new(IconName::Close))
                                .accessibility_label("Close preview")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.media.open = false;
                                    this.media.stop_audio();
                                    cx.notify();
                                })),
                        ),
                )
                .child(self.render_preview_content(preview, false, cx));
        } else {
            panel = panel.child(if self.cursor.is_some() {
                "Loading preview…"
            } else {
                "Select an item"
            });
        }
        panel.overflow_y_scrollbar()
    }

    pub(super) fn quick_look_overlay(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.media.quick_look {
            return None;
        }
        let title = self
            .media
            .preview
            .as_ref()
            .map(|p| p.title.clone())
            .unwrap_or_else(|| "Quick Look".into());
        let open_path = self.media.preview.as_ref().and_then(|p| p.path.clone());
        let body = if let Some(preview) = &self.media.preview {
            self.render_preview_content(preview, true, cx)
        } else {
            div()
                .text_color(cx.theme().muted_foreground)
                .child("Loading Quick Look…")
                .into_any_element()
        };
        let theme = cx.theme();
        Some(
            div()
                .id("quick-look-backdrop")
                .absolute()
                .inset_0()
                .bg(theme.background.opacity(0.48))
                .flex()
                .items_center()
                .justify_center()
                .p_6()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.media.quick_look = false;
                    this.media.stop_audio();
                    cx.notify();
                }))
                .child(
                    v_flex()
                        .id("quick-look-modal")
                        .w(rems(42.))
                        .max_h(rems(34.))
                        .bg(theme.popover)
                        .border_1()
                        .border_color(theme.border)
                        .rounded_lg()
                        .p_4()
                        .gap_3()
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .border_b_1()
                                .border_color(theme.border)
                                .pb_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(title),
                                )
                                .when_some(open_path, |bar, path| {
                                    bar.child(
                                        Button::new("ql-open-default")
                                            .outline()
                                            .xsmall()
                                            .label("Open")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.open_default_app(path.clone(), cx);
                                            })),
                                    )
                                })
                                .child(
                                    Button::new("ql-close")
                                        .ghost()
                                        .xsmall()
                                        .icon(Icon::new(IconName::Close))
                                        .accessibility_label("Close Quick Look")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.media.quick_look = false;
                                            this.media.stop_audio();
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .id("quick-look-body")
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scrollbar()
                                .child(body),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_TEXT, PreviewBody, inspect};
    use std::fs;

    #[test]
    fn text_and_image_previews_have_limits_and_report_decode_errors() {
        let root = tempfile::tempdir().unwrap();
        let text = root.path().join("report.txt");
        fs::write(&text, "x".repeat(MAX_TEXT + 100)).unwrap();
        let preview = inspect(&text, false).unwrap();
        assert!(preview.text.contains("limited"));
        assert!(preview.text.len() < MAX_TEXT + 100);
        let image = root.path().join("sample.png");
        image::RgbaImage::new(700, 20).save(&image).unwrap();
        assert!(inspect(&image, false).unwrap().image.is_some());
        fs::write(&image, b"this is not a PNG").unwrap();
        assert!(inspect(&image, false).is_err());
        assert!(inspect(&image, true).unwrap().text.contains("Modified"));
    }

    #[test]
    fn phase2_previews_classify_code_markdown_font_and_audio() {
        let root = tempfile::tempdir().unwrap();
        let rs = root.path().join("lib.rs");
        fs::write(&rs, "pub fn demo() { let x = 42; }\n").unwrap();
        let code = inspect(&rs, false).unwrap();
        assert!(matches!(
            code.body,
            PreviewBody::Code {
                language: "Rust",
                ..
            }
        ));

        let md = root.path().join("notes.md");
        fs::write(&md, "# Heading\n\nBody text").unwrap();
        assert!(matches!(
            inspect(&md, false).unwrap().body,
            PreviewBody::Markdown(_)
        ));

        let font = root.path().join("sample.otf");
        fs::write(&font, b"OTTO\x00\x00\x00\x00\x00\x00\x00\x00").unwrap();
        assert!(matches!(
            inspect(&font, false).unwrap().body,
            PreviewBody::Font { .. }
        ));

        let audio = root.path().join("track.mp3");
        fs::write(&audio, b"ID3").unwrap();
        assert!(matches!(
            inspect(&audio, false).unwrap().body,
            PreviewBody::Audio { .. }
        ));
    }
}

#[cfg(test)]
mod native_tests {
    use super::inspect;
    use std::{fmt::Write as _, fs};

    fn document() -> String {
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 160 160] /Resources << >> /Contents 4 0 R >>",
            "<< /Length 21 >>\nstream\n10 10 100 100 re f\nendstream",
        ];
        let mut pdf = String::from("%PDF-1.4\n");
        let mut table = String::from("xref\n0 5\n0000000000 65535 f \n");
        for (index, object) in objects.iter().enumerate() {
            writeln!(table, "{:010} 00000 n ", pdf.len()).unwrap();
            writeln!(pdf, "{} 0 obj\n{object}\nendobj", index + 1).unwrap();
        }
        let offset = pdf.len();
        write!(
            pdf,
            "{table}trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{offset}\n%%EOF\n"
        )
        .unwrap();
        pdf
    }

    #[test]
    #[ignore = "Requires the platform PDF renderer in a desktop session"]
    fn native_pdf_preview_renders_pixels() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("diagram.pdf");
        fs::write(&path, document()).unwrap();
        let image = inspect(&path, false).unwrap().image.unwrap();
        let pixels = image.as_bytes(0).unwrap();
        assert!(pixels.len() > 1024);
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[0] < 50 && pixel[3] > 200)
        );
    }
}

/// The computer's name, used to recognize OneDrive conflict copies.
pub(super) fn computer_name() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
}

/// A sentence for the properties view.
pub(super) fn cloud_summary(state: &folio_platform::CloudState) -> String {
    let mut text = folio_core::cloud::availability_label(state).to_owned();
    if let Some(error) = &state.error {
        text.push_str(&format!(". {error}"));
    }
    text
}
