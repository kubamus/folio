use super::{
    Browser,
    projection::{Layout, bytes, timestamp},
};
use folio_core::EntryKind;
use gpui_kit::{
    component::{ActiveTheme, scroll::ScrollableElement, v_flex},
    *,
};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

const MAX_DECODE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TEXT: usize = 64 * 1024;
const CACHE_LIMIT: usize = 256;

#[derive(Default)]
pub(super) struct Media {
    pub preview: Option<Preview>,
    pub open: bool,
    pub properties: bool,
    preview_task: Option<Task<()>>,
    pub details: HashMap<usize, Details>,
    icons: HashMap<String, Option<Arc<RenderImage>>>,
    loading: Option<Task<()>>,
}

#[derive(Default)]
pub(super) struct Details {
    pub size: String,
    pub date: String,
    icon_key: String,
    thumbnail: Option<Arc<RenderImage>>,
}

pub(super) struct Preview {
    title: String,
    text: String,
    image: Option<Arc<RenderImage>>,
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
    pub(super) fn reset(&mut self, cx: &mut App) {
        self.loading = None;
        self.preview_task = None;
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

fn inspect(path: &Path, properties: bool) -> io::Result<Preview> {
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
    };
    if properties {
        let kind = if folio_platform::is_redirect(&meta) {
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
    } else if !meta.is_file()
        || folio_platform::is_redirect(&meta)
        || folio_platform::is_placeholder(path, &meta)
    {
        result.text = "Preview unavailable for folders, links and online-only files.".into();
    } else if supported_image(path) {
        if meta.len() > MAX_DECODE_BYTES {
            return Err(io::Error::other("Image exceeds preview limit"));
        }
        result.image = Some(read_image(path, 1024)?);
    } else if path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
    {
        if meta.len() > MAX_DECODE_BYTES {
            return Err(io::Error::other("PDF exceeds preview limit"));
        }
        result.image = Some(decode(folio_platform::pdf_page(path)?, 1024)?);
    } else {
        let mut data = vec![];
        fs::File::open(path)?
            .take(MAX_TEXT as u64 + 1)
            .read_to_end(&mut data)?;
        let truncated = data.len() > MAX_TEXT;
        data.truncate(MAX_TEXT);
        result.text = if data.contains(&0) {
            "No text preview available.".into()
        } else if data.is_empty() {
            "Empty file".into()
        } else {
            String::from_utf8_lossy(&data).into_owned()
        };
        if truncated {
            result.text.push_str("\n… Preview limited to 64 KiB.")
        }
    }
    Ok(result)
}

impl Browser {
    pub(super) fn request_media(&mut self, visible: Range<usize>, cx: &mut Context<Self>) {
        if self.media.loading.is_some() {
            return;
        }
        let grid = self.options.layout == Layout::Grid;
        let details = self.options.layout == Layout::Details;
        let mut requests = vec![];
        let mut missing = HashSet::new();
        for row in visible {
            let Some(&id) = self.rows.get(row) else {
                continue;
            };
            if self.media.details.contains_key(&id) {
                continue;
            }
            let entry = self.directory.entry(id);
            let folder = entry.kind() == EntryKind::Folder;
            let key = if folder {
                "/".into()
            } else {
                entry.extension().to_string_lossy().to_ascii_lowercase()
            };
            let icon = !self.media.icons.contains_key(&key) && missing.insert(key.clone());
            requests.push((id, self.path().join(entry.name()), key, folder, icon));
        }
        if requests.is_empty() {
            return;
        }
        let work = cx.background_spawn(async move {
            let mut loaded = Vec::new();
            for (id, path, key, folder, icon) in requests {
                let mut detail = Details {
                    icon_key: key,
                    ..Default::default()
                };
                let meta = if details || grid {
                    fs::symlink_metadata(&path).ok()
                } else {
                    None
                };
                if let Some(meta) = meta {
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
                    media.clear_details(cx);
                }
                if media.icons.len() >= CACHE_LIMIT {
                    for image in media.icons.drain().filter_map(|(_, image)| image) {
                        cx.drop_image(image, None);
                    }
                    media.clear_details(cx);
                }
                for (id, detail, icon) in loaded {
                    if let Some(icon) = icon {
                        media.icons.insert(detail.icon_key.clone(), icon);
                    }
                    media.details.insert(id, detail);
                }
                media.loading = None;
                cx.notify();
            });
        }));
    }

    pub(super) fn update_preview(&mut self, cx: &mut Context<Self>) {
        self.media.preview_task = None;
        if let Some(preview) = self.media.preview.take()
            && let Some(image) = preview.image
        {
            cx.drop_image(image, None);
        }
        if !self.media.open {
            return;
        }
        let Some(id) = self.selected_id() else { return };
        let path: PathBuf = self.path().join(self.directory.entry(id).name());
        let properties = self.media.properties;
        self.media.preview_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(80))
                .await;
            let preview = cx
                .background_spawn(async move {
                    inspect(&path, properties).unwrap_or_else(|error| Preview {
                        title: "Preview unavailable".into(),
                        text: error.to_string(),
                        image: None,
                    })
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.media.preview = Some(preview);
                cx.notify();
            });
        }));
    }

    pub(super) fn preview_view(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut panel = v_flex()
            .id("preview-panel")
            .w_64()
            .h_full()
            .border_l_1()
            .border_color(cx.theme().border)
            .p_3()
            .gap_3()
            .text_sm();
        if let Some(preview) = &self.media.preview {
            panel = panel.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(preview.title.clone()),
            );
            if let Some(image) = &preview.image {
                panel = panel.child(
                    img(image.clone())
                        .object_fit(ObjectFit::Contain)
                        .w_full()
                        .h_64(),
                );
            }
            panel = panel.child(preview.text.clone());
        } else {
            panel = panel.child(if self.cursor.is_some() {
                "Loading preview…"
            } else {
                "Select an item"
            });
        }
        panel.overflow_y_scrollbar()
    }
}

#[cfg(test)]
mod tests {
    use super::{MAX_TEXT, inspect};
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
