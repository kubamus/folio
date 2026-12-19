//! The operating system's high contrast and transparency preferences.
//!
//! Reduced motion is not read here: GPUI Kit already reads it from the same
//! system settings (see `gpui_kit::base::apply_system_reduce_motion`).

#[cfg(target_os = "macos")]
mod macos_contrast;
#[cfg(windows)]
mod windows_contrast;

#[cfg(target_os = "macos")]
use macos_contrast as system;
#[cfg(windows)]
use windows_contrast as system;

/// The colors of the active Windows high contrast theme, as `0xRRGGBB`.
///
/// Windows promises that text in `window_text` is readable on `window`, that
/// `highlight_text` is readable on `highlight`, and that `button_text` is
/// readable on `button_face`. Other pairings are not guaranteed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ContrastColors {
    pub window: u32,
    pub window_text: u32,
    pub highlight: u32,
    pub highlight_text: u32,
    pub hyperlink: u32,
    pub button_face: u32,
    pub button_text: u32,
}

/// Whether the user asked for more contrast, and the palette if the system
/// defines one.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum HighContrast {
    #[default]
    Off,
    /// The system asks apps for more contrast but has no palette of its own
    /// (macOS "Increase contrast"). The app picks its own colors.
    Increased,
    /// A high contrast theme is active and supplies these colors (Windows).
    Theme(ContrastColors),
}

impl HighContrast {
    pub fn is_on(self) -> bool {
        self != Self::Off
    }
}

/// Whether the system lets windows show a translucent material behind their
/// content: Mica on Windows 11 (build 22621 and later, "Transparency effects"
/// on), vibrancy on macOS unless "Reduce transparency" is on.
///
/// This reads the registry or AppKit, so sample it when a window opens or is
/// activated rather than while rendering.
pub fn transparency_enabled() -> bool {
    #[cfg(any(windows, target_os = "macos"))]
    {
        system::transparency_enabled()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

/// Reads the current high contrast preference.
///
/// This is a few system calls that neither block nor touch the file system, so
/// it is fine to call while handling a window event. Nothing notifies the app
/// when the user changes the setting: read it again when a window is
/// activated.
pub fn high_contrast() -> HighContrast {
    #[cfg(any(windows, target_os = "macos"))]
    {
        system::high_contrast()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        HighContrast::Off
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_is_the_default_and_is_not_on() {
        assert_eq!(HighContrast::default(), HighContrast::Off);
        assert!(!HighContrast::Off.is_on());
        assert!(HighContrast::Increased.is_on());
    }

    #[test]
    fn reading_the_preference_does_not_fail_and_is_stable() {
        // The answer depends on the machine running the test; reading twice
        // without a settings change must agree.
        assert_eq!(high_contrast(), high_contrast());
    }

    #[test]
    fn reading_transparency_does_not_fail_and_is_stable() {
        assert_eq!(transparency_enabled(), transparency_enabled());
    }
}
