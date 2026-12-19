//! High contrast on Windows: the flag from `SystemParametersInfo` and the
//! system colors that the active theme defines. Also whether Mica can draw.

use super::{ContrastColors, HighContrast};
use windows::{
    Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW},
    core::w,
};
use windows_sys::Win32::{
    Graphics::Gdi::{
        COLOR_BTNFACE, COLOR_BTNTEXT, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_HOTLIGHT,
        COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor, SYS_COLOR_INDEX,
    },
    UI::{
        Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW},
        WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SystemParametersInfoW},
    },
};

pub(super) fn high_contrast() -> HighContrast {
    if !high_contrast_theme_is_on() {
        return HighContrast::Off;
    }
    // SAFETY: `GetSysColor` takes a plain index and reads no memory of ours.
    HighContrast::Theme(contrast_colors(|index| unsafe { GetSysColor(index) }))
}

fn high_contrast_theme_is_on() -> bool {
    let mut settings = HIGHCONTRASTW {
        cbSize: size_of::<HIGHCONTRASTW>() as u32,
        dwFlags: 0,
        lpszDefaultScheme: std::ptr::null_mut(),
    };
    // SAFETY: SPI_GETHIGHCONTRAST fills the HIGHCONTRASTW that `pvParam`
    // points to, after `cbSize` was set and `uiParam` given as its size. The
    // struct outlives the call, and the scheme name pointer is only written
    // when the caller supplies a buffer, which this one does not.
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            size_of::<HIGHCONTRASTW>() as u32,
            (&mut settings as *mut HIGHCONTRASTW).cast(),
            0,
        )
    };
    read != 0 && settings.dwFlags & HCF_HIGHCONTRASTON != 0
}

/// The first Windows build with `DWMWA_SYSTEMBACKDROP_TYPE`. GPUI silently
/// skips Mica Alt before it, which would leave a window background unpainted.
const FIRST_BUILD_WITH_MICA_ALT: u32 = 22621;

/// Mica needs Windows 11 22H2 and the "Transparency effects" setting, which
/// Windows stores as `EnableTransparency` (absent means on).
pub(super) fn transparency_enabled() -> bool {
    windows_version::OsVersion::current().build >= FIRST_BUILD_WITH_MICA_ALT
        && transparency_effects_setting().unwrap_or(true)
}

fn transparency_effects_setting() -> Option<bool> {
    let mut value = 0_u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: `RegGetValueW` writes at most `size` bytes into `value`, a
    // `u32` that outlives the call, and restricted to REG_DWORD values.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut value as *mut u32).cast()),
            Some(&mut size),
        )
    };
    status.is_ok().then_some(value != 0)
}

/// Builds the palette from a lookup of Windows system colors. Taking the
/// lookup keeps the mapping testable without a high contrast theme.
fn contrast_colors(system_color: impl Fn(SYS_COLOR_INDEX) -> u32) -> ContrastColors {
    let rgb = |index| rgb_from_colorref(system_color(index));
    ContrastColors {
        window: rgb(COLOR_WINDOW),
        window_text: rgb(COLOR_WINDOWTEXT),
        highlight: rgb(COLOR_HIGHLIGHT),
        highlight_text: rgb(COLOR_HIGHLIGHTTEXT),
        hyperlink: rgb(COLOR_HOTLIGHT),
        button_face: rgb(COLOR_BTNFACE),
        button_text: rgb(COLOR_BTNTEXT),
    }
}

/// Windows stores a color as `0x00BBGGRR`; the rest of Folio uses `0xRRGGBB`.
fn rgb_from_colorref(colorref: u32) -> u32 {
    let red = colorref & 0xFF;
    let green = (colorref >> 8) & 0xFF;
    let blue = (colorref >> 16) & 0xFF;
    (red << 16) | (green << 8) | blue
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_references_swap_red_and_blue() {
        assert_eq!(rgb_from_colorref(0x00_33_22_11), 0x11_22_33);
        assert_eq!(rgb_from_colorref(0x00_FF_FF_FF), 0xFF_FF_FF);
        assert_eq!(rgb_from_colorref(0), 0);
    }

    #[test]
    fn each_palette_entry_reads_its_own_system_color() {
        let colors = contrast_colors(|index| match index {
            COLOR_WINDOW => 0x00_00_00_01,
            COLOR_WINDOWTEXT => 0x00_00_00_02,
            COLOR_HIGHLIGHT => 0x00_00_00_03,
            COLOR_HIGHLIGHTTEXT => 0x00_00_00_04,
            COLOR_HOTLIGHT => 0x00_00_00_05,
            COLOR_BTNFACE => 0x00_00_00_06,
            COLOR_BTNTEXT => 0x00_00_00_07,
            other => panic!("unexpected system color {other}"),
        });
        assert_eq!(
            [
                colors.window,
                colors.window_text,
                colors.highlight,
                colors.highlight_text,
                colors.hyperlink,
                colors.button_face,
                colors.button_text,
            ]
            .map(|color| color >> 16),
            [1, 2, 3, 4, 5, 6, 7]
        );
    }
}
