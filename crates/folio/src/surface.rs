//! The layers of a window and what each one is filled with.
//!
//! The window material (acrylic on Windows 11, vibrancy on macOS) is drawn by
//! the system behind everything. Two layers sit on it:
//!
//! - the **chrome**, which is the title bar with the tabs, the navigation row
//!   and the sidebar. A thin neutral veil keeps the material visible while
//!   keeping text legible over a vivid wallpaper or window behind it.
//! - the **content**, which is the command bar, the file list and the status
//!   bar. It is a readable surface over the material.
//!
//! Without a material (high contrast, transparency effects off, a Windows
//! build before 22621, a theme that differs from the system appearance) both
//! layers are solid theme colors.

use gpui_kit::{
    component::{ActiveTheme, Theme},
    *,
};

/// How much of the material the content layer covers, as the opacity of the
/// theme's background. The material has its own tint and luminosity, so a
/// light veil is enough to keep file names readable.
const CONTENT_OPACITY_DARK: f32 = 0.90;
const CONTENT_OPACITY_LIGHT: f32 = 0.92;

/// How much of the material the chrome covers. System acrylic lets saturated
/// colors behind the window through, which muted sidebar text cannot always
/// stand against; a neutral veil this light still reads as glass.
const CHROME_OPACITY_DARK: f32 = 0.30;
const CHROME_OPACITY_LIGHT: f32 = 0.35;

/// The active tab is lighter than the content below it, so that it reads as
/// part of the title bar while still joining the content visually.
const ACTIVE_TAB_OPACITY: f32 = 0.70;

fn over_material(cx: &App) -> bool {
    crate::backdrop(cx) != WindowBackgroundAppearance::Opaque
}

/// Fill of the title bar, the navigation row and the sidebar.
pub(crate) fn chrome_fill(cx: &App) -> Hsla {
    let theme = cx.theme();
    if !over_material(cx) {
        return theme.sidebar;
    }
    theme.sidebar.opacity(if theme.is_dark() {
        CHROME_OPACITY_DARK
    } else {
        CHROME_OPACITY_LIGHT
    })
}

/// Fill of the command bar, the file list and the status bar.
pub(crate) fn content_fill(cx: &App) -> Hsla {
    content_fill_for(cx.theme(), over_material(cx))
}

fn content_fill_for(theme: &Theme, over_material: bool) -> Hsla {
    if !over_material {
        return theme.background;
    }
    theme.background.opacity(if theme.is_dark() {
        CONTENT_OPACITY_DARK
    } else {
        CONTENT_OPACITY_LIGHT
    })
}

/// Fill of the selected tab.
pub(crate) fn active_tab_fill(cx: &App) -> Hsla {
    let background = cx.theme().background;
    if over_material(cx) {
        background.opacity(ACTIVE_TAB_OPACITY)
    } else {
        background
    }
}

/// Fill of a tab the pointer is over.
pub(crate) fn hovered_tab_fill(cx: &App) -> Hsla {
    cx.theme().foreground.opacity(0.08)
}

#[cfg(test)]
mod tests {
    use super::{ActiveTheme as _, content_fill_for};
    use gpui_kit::{
        TestAppContext,
        component::{Theme, ThemeMode},
    };

    #[gpui_kit::test]
    async fn the_content_layer_is_solid_without_a_material_and_a_veil_over_one(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            for mode in [ThemeMode::Dark, ThemeMode::Light] {
                Theme::change(mode, None, cx);
                let theme = cx.theme();
                assert_eq!(content_fill_for(theme, false), theme.background);
                let veil = content_fill_for(theme, true);
                assert!(
                    (0.88..=0.94).contains(&veil.a),
                    "{mode:?} content veil {} is outside 0.88-0.94",
                    veil.a
                );
            }
        });
    }
}
