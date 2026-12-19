//! Shell thumbnails: the pictures Explorer shows for documents, videos and
//! other files, produced by the thumbnail providers installed on this PC.

use std::{io, path::Path};

use ::windows::Win32::{
    Foundation::SIZE,
    Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
        DeleteObject, GetDIBits, GetObjectW, HBITMAP,
    },
    UI::Shell::{IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_THUMBNAILONLY},
};
use ::windows::core::HSTRING;

use super::shell_thread::run_on_shell_thread;

const MIN_EDGE: u32 = 32;
const MAX_EDGE: u32 = 1024;

/// Ask the installed thumbnail provider for a picture of `path`, as PNG bytes.
/// Fails when the file type has no provider, so callers keep their own
/// fallback. Never touches online-only files, because reading one would make
/// its provider download it.
pub(super) fn shell_thumbnail(path: &Path, edge: u32) -> io::Result<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path)?;
    if crate::is_placeholder(path, &metadata) {
        return Err(io::Error::other(
            "This item is stored online only. Folio does not download files for thumbnails.",
        ));
    }
    let edge = edge.clamp(MIN_EDGE, MAX_EDGE) as i32;
    // Providers can schedule callbacks after GetImage returns. Keep their COM
    // apartment alive even when the caller is a short-lived preview worker.
    let path = path.to_owned();
    run_on_shell_thread(move || provider_thumbnail(&path, edge))?
}

fn provider_thumbnail(path: &Path, edge: i32) -> io::Result<Vec<u8>> {
    let item: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None) }
            .map_err(io::Error::other)?;
    // A thumbnail only: without this flag Windows answers with the file type icon.
    let bitmap = unsafe { item.GetImage(SIZE { cx: edge, cy: edge }, SIIGBF_THUMBNAILONLY) }
        .map_err(io::Error::other)?;
    let picture = OwnedBitmap(bitmap);
    encode_png(&picture)
}

/// A GDI bitmap that is deleted when it goes out of scope.
struct OwnedBitmap(HBITMAP);

impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        unsafe {
            let _ = DeleteObject(self.0.into());
        }
    }
}

fn encode_png(bitmap: &OwnedBitmap) -> io::Result<Vec<u8>> {
    let mut description = BITMAP::default();
    // `description` is exactly the size that GetObjectW is told to fill.
    let read = unsafe {
        GetObjectW(
            bitmap.0.into(),
            size_of::<BITMAP>() as i32,
            Some(std::ptr::from_mut(&mut description).cast()),
        )
    };
    let (width, height) = (description.bmWidth, description.bmHeight);
    if read == 0 || width <= 0 || height <= 0 {
        return Err(io::Error::other("Windows returned an empty thumbnail"));
    }
    if width as u32 > MAX_EDGE || height as u32 > MAX_EDGE {
        return Err(io::Error::other("Windows returned an oversized thumbnail"));
    }

    let mut format = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            // A negative height asks for rows from top to bottom.
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut pixels = vec![0u8; width as usize * height as usize * 4];
    let device = unsafe { CreateCompatibleDC(None) };
    // The buffer holds exactly `width * height` 32-bit pixels, as requested.
    let rows = unsafe {
        GetDIBits(
            device,
            bitmap.0,
            0,
            height as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut format,
            DIB_RGB_COLORS,
        )
    };
    unsafe {
        let _ = DeleteDC(device);
    }
    if rows != height {
        return Err(io::Error::other("Windows could not read the thumbnail"));
    }
    bgra_to_png(&mut pixels, width as u32, height as u32)
}

/// Convert the Shell's premultiplied BGRA pixels to straight RGBA and encode
/// them. Providers that draw without transparency leave every alpha at zero.
fn bgra_to_png(pixels: &mut [u8], width: u32, height: u32) -> io::Result<Vec<u8>> {
    let has_transparency_data = pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0);
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let alpha = if has_transparency_data { pixel[3] } else { 255 };
        let straight = |channel: u8| {
            if alpha == 0 || alpha == 255 {
                channel
            } else {
                (u16::from(channel) * 255 / u16::from(alpha)).min(255) as u8
            }
        };
        let (blue, green, red) = (straight(pixel[0]), straight(pixel[1]), straight(pixel[2]));
        pixel.copy_from_slice(&[red, green, blue, alpha]);
    }
    let image = image::RgbaImage::from_raw(width, height, pixels.to_vec())
        .ok_or_else(|| io::Error::other("Unexpected thumbnail size"))?;
    let mut encoded = io::Cursor::new(Vec::new());
    image
        .write_to(&mut encoded, image::ImageFormat::Png)
        .map_err(io::Error::other)?;
    Ok(encoded.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplied_pixels_become_straight_rgba() {
        // Half-transparent red, premultiplied, then fully opaque blue.
        let mut pixels = [0, 0, 64, 128, 255, 0, 0, 255];
        let png = bgra_to_png(&mut pixels, 2, 1).unwrap();
        let decoded = image::load_from_memory(&png).unwrap().into_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0, [127, 0, 0, 128]);
        assert_eq!(decoded.get_pixel(1, 0).0, [0, 0, 255, 255]);
    }

    #[test]
    fn pictures_without_alpha_are_not_made_invisible() {
        let mut pixels = [10, 20, 30, 0, 40, 50, 60, 0];
        let png = bgra_to_png(&mut pixels, 2, 1).unwrap();
        let decoded = image::load_from_memory(&png).unwrap().into_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0, [30, 20, 10, 255]);
    }

    #[test]
    fn the_shell_draws_a_thumbnail_for_an_image() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("red.png");
        image::RgbaImage::from_pixel(64, 32, image::Rgba([255, 0, 0, 255]))
            .save(&file)
            .unwrap();
        let png = shell_thumbnail(&file, 128).unwrap();
        let thumbnail = image::load_from_memory(&png).unwrap().into_rgba8();
        assert!(thumbnail.width() > 0 && thumbnail.height() > 0);
        let center = thumbnail.get_pixel(thumbnail.width() / 2, thumbnail.height() / 2);
        assert!(
            center.0[0] > 200 && center.0[1] < 60,
            "mostly red: {center:?}"
        );
    }

    #[test]
    fn missing_files_and_unknown_types_report_an_error() {
        let folder = tempfile::tempdir().unwrap();
        assert!(shell_thumbnail(&folder.path().join("missing.docx"), 256).is_err());
        let unknown = folder.path().join("data.folio-unknown-type");
        std::fs::write(&unknown, b"plain bytes").unwrap();
        assert!(shell_thumbnail(&unknown, 256).is_err());
    }

    #[test]
    fn online_only_files_are_never_read() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("report.docx");
        std::fs::write(&file, b"placeholder").unwrap();
        // The offline attribute marks a file whose content lives in the cloud.
        let marked = std::process::Command::new("attrib.exe")
            .arg("+O")
            .arg(&file)
            .status()
            .unwrap();
        assert!(marked.success());
        let error = shell_thumbnail(&file, 256).unwrap_err();
        assert!(error.to_string().contains("online only"), "{error}");
    }
}
