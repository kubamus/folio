//! "Increase contrast" in System Settings → Accessibility → Display.

use super::HighContrast;
use objc2_app_kit::NSWorkspace;

pub(super) fn high_contrast() -> HighContrast {
    if NSWorkspace::sharedWorkspace().accessibilityDisplayShouldIncreaseContrast() {
        HighContrast::Increased
    } else {
        HighContrast::Off
    }
}

pub(super) fn transparency_enabled() -> bool {
    !NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency()
}
