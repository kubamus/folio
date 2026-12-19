//! Follows the operating system's accessibility preferences.
//!
//! - **Reduced motion:** GPUI Kit's components and transitions check
//!   `cx.reduce_motion()`, and it reads the system setting when the app starts.
//!   Folio draws no animation of its own, so this module only reads the
//!   setting again when the user may have changed it.
//! - **High contrast:** a Windows high contrast theme or macOS "Increase
//!   contrast" replaces the theme's colors with a small high contrast palette.
//!
//! Neither platform tells a GPUI app when these settings change, so
//! [`refresh`] runs whenever one of Folio's windows is activated. That is when
//! the user returns from the system settings.

use folio_platform::{ContrastColors, HighContrast};
use gpui_kit::{
    component::{ActiveTheme, Theme, ThemeColor},
    *,
};

use crate::workspace::Workspace;

/// The high contrast preference the theme was last built for.
#[derive(Default)]
struct HighContrastPreference(HighContrast);

impl Global for HighContrastPreference {}

/// Palette for "Increase contrast" on a light appearance. macOS defines no
/// palette of its own, so Folio uses black on white with a dark blue selection.
const INCREASED_CONTRAST_LIGHT: ContrastColors = ContrastColors {
    window: 0xFF_FF_FF,
    window_text: 0x00_00_00,
    highlight: 0x0A_3C_8A,
    highlight_text: 0xFF_FF_FF,
    hyperlink: 0x00_00_CC,
    button_face: 0xFF_FF_FF,
    button_text: 0x00_00_00,
};

/// Palette for "Increase contrast" on a dark appearance.
const INCREASED_CONTRAST_DARK: ContrastColors = ContrastColors {
    window: 0x00_00_00,
    window_text: 0xFF_FF_FF,
    highlight: 0x66_B3_FF,
    highlight_text: 0x00_00_00,
    hyperlink: 0x80_C0_FF,
    button_face: 0x00_00_00,
    button_text: 0xFF_FF_FF,
};

/// Reads the system's high contrast preference and keeps watching for changes.
/// Call once at startup, before the first theme is applied.
pub(crate) fn install(cx: &mut App) {
    cx.set_global(HighContrastPreference(folio_platform::high_contrast()));
    cx.observe_new(|_: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        cx.observe_window_activation(window, |_, window, cx| {
            if window.is_window_active() {
                refresh(cx);
            }
        })
        .detach();
    })
    .detach();
}

/// Reads the system's preferences again and applies what changed.
pub(crate) fn refresh(cx: &mut App) {
    gpui_kit::base::apply_system_reduce_motion(cx);
    set_high_contrast(folio_platform::high_contrast(), cx);
}

/// Rebuilds the theme when the preference differs from the one it was built for.
fn set_high_contrast(preference: HighContrast, cx: &mut App) {
    if high_contrast(cx) == preference {
        return;
    }
    cx.set_global(HighContrastPreference(preference));
    // Loading the regular theme again is the only way back from a palette.
    crate::apply_appearance(crate::appearance(cx), None, cx);
}

fn high_contrast(cx: &App) -> HighContrast {
    cx.try_global::<HighContrastPreference>()
        .map(|preference| preference.0)
        .unwrap_or_default()
}

/// Paints the theme with the high contrast palette, if one is wanted. Call after
/// every theme load, because loading a theme replaces all of its colors.
pub(crate) fn apply_high_contrast(cx: &mut App) {
    let palette = match high_contrast(cx) {
        HighContrast::Off => return,
        HighContrast::Theme(palette) => palette,
        HighContrast::Increased if cx.theme().is_dark() => INCREASED_CONTRAST_DARK,
        HighContrast::Increased => INCREASED_CONTRAST_LIGHT,
    };
    Theme::update(cx, |theme| apply_palette(&mut theme.colors, palette));
}

/// Maps the palette onto the theme's roles: content and chrome use the window
/// colors, selection and primary actions use the highlight colors, and every
/// border and focus ring is drawn in a color that stands out.
///
/// Each background keeps its matching foreground pair, because Folio and the
/// components paint text with the pair of the surface it sits on.
fn apply_palette(colors: &mut ThemeColor, palette: ContrastColors) {
    let color = |hex: u32| -> Hsla { rgb(hex).into() };
    let window = color(palette.window);
    let text = color(palette.window_text);
    let highlight = color(palette.highlight);
    let highlight_text = color(palette.highlight_text);
    let button_face = color(palette.button_face);
    let button_text = color(palette.button_text);
    let link = color(palette.hyperlink);
    // A slight tint for hover feedback. Light enough to keep `text` readable.
    let hover = color(mix(palette.window, palette.window_text, 20));
    let button_hover = color(mix(palette.button_face, palette.button_text, 20));

    for surface in [
        &mut colors.background,
        &mut colors.accordion,
        &mut colors.group_box,
        &mut colors.list,
        &mut colors.list_even,
        &mut colors.list_head,
        &mut colors.popover,
        &mut colors.secondary,
        &mut colors.sidebar,
        &mut colors.status_bar,
        &mut colors.tab,
        &mut colors.tab_bar,
        &mut colors.tab_bar_segmented,
        &mut colors.table,
        &mut colors.table_even,
        &mut colors.table_head,
        &mut colors.table_foot,
        &mut colors.title_bar,
        &mut colors.description_list_label,
        &mut colors.scrollbar,
    ] {
        *surface = window;
    }

    // Hover and quiet backgrounds, the same tint wherever they appear.
    for quiet in [
        &mut colors.muted,
        &mut colors.skeleton,
        &mut colors.list_hover,
        &mut colors.table_hover,
        &mut colors.secondary_hover,
        &mut colors.secondary_active,
    ] {
        *quiet = hover;
    }

    for foreground in [
        &mut colors.foreground,
        &mut colors.muted_foreground,
        &mut colors.caret,
        &mut colors.group_box_foreground,
        &mut colors.popover_foreground,
        &mut colors.secondary_foreground,
        &mut colors.sidebar_foreground,
        &mut colors.tab_foreground,
        &mut colors.table_head_foreground,
        &mut colors.table_foot_foreground,
        &mut colors.description_list_label_foreground,
        &mut colors.list_highlight_foreground,
        &mut colors.scrollbar_thumb,
        &mut colors.slider_thumb,
    ] {
        *foreground = text;
    }

    for border in [
        &mut colors.border,
        &mut colors.input,
        &mut colors.sidebar_border,
        &mut colors.title_bar_border,
        &mut colors.status_bar_border,
        &mut colors.table_row_border,
        &mut colors.window_border,
        &mut colors.list_active_border,
        &mut colors.table_active_border,
        &mut colors.chart_grid,
    ] {
        *border = text;
    }

    // Selected rows, active tabs, menu highlights and primary actions.
    for selected in [
        &mut colors.primary,
        &mut colors.primary_hover,
        &mut colors.primary_active,
        &mut colors.accent,
        &mut colors.list_active,
        &mut colors.table_active,
        &mut colors.tab_active,
        &mut colors.sidebar_accent,
        &mut colors.sidebar_primary,
        &mut colors.button_primary,
        &mut colors.button_primary_hover,
        &mut colors.button_primary_active,
        &mut colors.progress_bar,
        &mut colors.slider_bar,
        &mut colors.scrollbar_thumb_hover,
        &mut colors.drag_border,
        &mut colors.drop_target,
        &mut colors.ring,
    ] {
        *selected = highlight;
    }
    for on_selected in [
        &mut colors.primary_foreground,
        &mut colors.accent_foreground,
        &mut colors.tab_active_foreground,
        &mut colors.sidebar_accent_foreground,
        &mut colors.sidebar_primary_foreground,
        &mut colors.button_primary_foreground,
    ] {
        *on_selected = highlight_text;
    }
    // Text selection keeps the text's own color, so the highlight lets the
    // surface show through.
    colors.selection = highlight.opacity(0.5);

    // Buttons and switches.
    for button in [
        &mut colors.button,
        &mut colors.button_secondary,
        &mut colors.button_danger,
        &mut colors.button_info,
        &mut colors.button_success,
        &mut colors.button_warning,
        &mut colors.switch,
    ] {
        *button = button_face;
    }
    for hovered_button in [
        &mut colors.button_hover,
        &mut colors.button_active,
        &mut colors.button_secondary_hover,
        &mut colors.button_secondary_active,
        &mut colors.button_danger_hover,
        &mut colors.button_danger_active,
        &mut colors.button_info_hover,
        &mut colors.button_info_active,
        &mut colors.button_success_hover,
        &mut colors.button_success_active,
        &mut colors.button_warning_hover,
        &mut colors.button_warning_active,
    ] {
        *hovered_button = button_hover;
    }
    for button_foreground in [
        &mut colors.button_foreground,
        &mut colors.button_secondary_foreground,
        &mut colors.button_danger_foreground,
        &mut colors.button_info_foreground,
        &mut colors.button_success_foreground,
        &mut colors.button_warning_foreground,
        &mut colors.switch_thumb,
    ] {
        *button_foreground = button_text;
    }

    // Status colors cannot rely on hue alone, and the system palette has none.
    // Messages and badges carry words, so they use the text colors.
    for status in [
        &mut colors.danger,
        &mut colors.danger_hover,
        &mut colors.danger_active,
        &mut colors.info,
        &mut colors.info_hover,
        &mut colors.info_active,
        &mut colors.success,
        &mut colors.success_hover,
        &mut colors.success_active,
        &mut colors.warning,
        &mut colors.warning_hover,
        &mut colors.warning_active,
    ] {
        *status = text;
    }
    for on_status in [
        &mut colors.danger_foreground,
        &mut colors.info_foreground,
        &mut colors.success_foreground,
        &mut colors.warning_foreground,
    ] {
        *on_status = window;
    }

    for hyperlink in [
        &mut colors.link,
        &mut colors.link_hover,
        &mut colors.link_active,
    ] {
        *hyperlink = link;
    }
}

/// The color `percent` of the way from `from` to `to`, both `0xRRGGBB`.
fn mix(from: u32, to: u32, percent: u32) -> u32 {
    let channel = |shift: u32| {
        let from = (from >> shift) & 0xFF;
        let to = (to >> shift) & 0xFF;
        let mixed = (from * (100 - percent) + to * percent) / 100;
        mixed << shift
    };
    channel(16) | channel(8) | channel(0)
}

#[cfg(test)]
mod tests {
    // Not `super::*`: it would bring in GPUI Kit's own `test` attribute.
    use super::{
        ContrastColors, HighContrast, INCREASED_CONTRAST_DARK, INCREASED_CONTRAST_LIGHT,
        high_contrast, install, mix, refresh, set_high_contrast,
    };
    use crate::Appearance;
    use gpui_kit::{
        Hsla, TestAppContext,
        component::{ActiveTheme, Theme, ThemeColor},
        rgb,
    };

    /// A palette with every color distinct, so a wrong mapping shows.
    const WINDOWS_PALETTE: ContrastColors = ContrastColors {
        window: 0x10_20_30,
        window_text: 0xF0_E0_D0,
        highlight: 0x1A_EB_FF,
        highlight_text: 0x00_00_01,
        hyperlink: 0xFF_FF_00,
        button_face: 0x20_20_21,
        button_text: 0xEE_EE_EE,
    };

    fn init(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::apply_appearance(Appearance::Light, None, cx);
        });
    }

    fn colors(cx: &mut TestAppContext) -> ThemeColor {
        cx.update(|cx| cx.theme().colors)
    }

    fn hex(color: Hsla) -> u32 {
        let color = color.to_rgb();
        let channel = |value: f32| (value * 255.0).round() as u32;
        (channel(color.r) << 16) | (channel(color.g) << 8) | channel(color.b)
    }

    /// WCAG contrast ratio between two `0xRRGGBB` colors.
    fn contrast_ratio(first: u32, second: u32) -> f32 {
        let luminance = |color: u32| {
            let linear = |shift: u32| {
                let value = ((color >> shift) & 0xFF) as f32 / 255.0;
                if value <= 0.03928 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(16) + 0.7152 * linear(8) + 0.0722 * linear(0)
        };
        let (lighter, darker) = (luminance(first), luminance(second));
        let (lighter, darker) = (lighter.max(darker), lighter.min(darker));
        (lighter + 0.05) / (darker + 0.05)
    }

    #[test]
    fn mixing_moves_each_channel_the_given_share_of_the_way() {
        assert_eq!(mix(0x00_00_00, 0xFF_FF_FF, 0), 0x00_00_00);
        assert_eq!(mix(0x00_00_00, 0xFF_FF_FF, 100), 0xFF_FF_FF);
        assert_eq!(mix(0x00_80_FF, 0x80_FF_00, 50), 0x40_BF_7F);
    }

    #[test]
    fn the_fallback_palettes_meet_the_enhanced_contrast_ratio() {
        for palette in [INCREASED_CONTRAST_LIGHT, INCREASED_CONTRAST_DARK] {
            for (foreground, background) in [
                (palette.window_text, palette.window),
                (palette.highlight_text, palette.highlight),
                (palette.hyperlink, palette.window),
                (palette.button_text, palette.button_face),
            ] {
                let ratio = contrast_ratio(foreground, background);
                assert!(
                    ratio >= 7.0,
                    "{foreground:06x} on {background:06x} is only {ratio:.1}:1"
                );
            }
        }
    }

    #[gpui_kit::test]
    fn the_system_theme_colors_reach_every_role(cx: &mut TestAppContext) {
        init(cx);
        cx.update(|cx| set_high_contrast(HighContrast::Theme(WINDOWS_PALETTE), cx));
        let colors = colors(cx);
        let palette = WINDOWS_PALETTE;
        assert_eq!(hex(colors.background), palette.window);
        assert_eq!(hex(colors.list), palette.window);
        assert_eq!(hex(colors.foreground), palette.window_text);
        assert_eq!(hex(colors.muted_foreground), palette.window_text);
        assert_eq!(hex(colors.border), palette.window_text);
        // Selected rows are painted with `primary` and `primary_foreground`.
        assert_eq!(hex(colors.primary), palette.highlight);
        assert_eq!(hex(colors.primary_foreground), palette.highlight_text);
        assert_eq!(hex(colors.ring), palette.highlight);
        assert_eq!(hex(colors.link), palette.hyperlink);
        assert_eq!(hex(colors.button_secondary), palette.button_face);
        assert_eq!(hex(colors.button_secondary_foreground), palette.button_text);
        // Hover feedback stays visible without hiding the text on it.
        assert_ne!(hex(colors.muted), palette.window);
        assert!(contrast_ratio(palette.window_text, hex(colors.muted)) >= 7.0);
    }

    #[gpui_kit::test]
    fn status_colors_do_not_depend_on_hue(cx: &mut TestAppContext) {
        init(cx);
        cx.update(|cx| set_high_contrast(HighContrast::Theme(WINDOWS_PALETTE), cx));
        let colors = colors(cx);
        for status in [colors.danger, colors.warning, colors.success, colors.info] {
            assert_eq!(hex(status), WINDOWS_PALETTE.window_text);
        }
    }

    #[gpui_kit::test]
    fn increased_contrast_follows_the_light_or_dark_appearance(cx: &mut TestAppContext) {
        init(cx);
        cx.update(|cx| set_high_contrast(HighContrast::Increased, cx));
        assert_eq!(hex(colors(cx).background), INCREASED_CONTRAST_LIGHT.window);

        cx.update(|cx| crate::apply_appearance(Appearance::Dark, None, cx));
        assert_eq!(hex(colors(cx).background), INCREASED_CONTRAST_DARK.window);
        assert_eq!(
            hex(colors(cx).foreground),
            INCREASED_CONTRAST_DARK.window_text
        );
    }

    #[gpui_kit::test]
    fn changing_the_appearance_keeps_high_contrast(cx: &mut TestAppContext) {
        init(cx);
        cx.update(|cx| set_high_contrast(HighContrast::Theme(WINDOWS_PALETTE), cx));
        for appearance in [Appearance::Dark, Appearance::Light, Appearance::System] {
            cx.update(|cx| crate::apply_appearance(appearance, None, cx));
            assert_eq!(hex(colors(cx).background), WINDOWS_PALETTE.window);
        }
    }

    #[gpui_kit::test]
    fn turning_high_contrast_off_restores_the_regular_theme(cx: &mut TestAppContext) {
        init(cx);
        let regular = colors(cx);
        cx.update(|cx| set_high_contrast(HighContrast::Theme(WINDOWS_PALETTE), cx));
        assert_ne!(colors(cx).background, regular.background);

        cx.update(|cx| set_high_contrast(HighContrast::Off, cx));
        let restored = colors(cx);
        assert_eq!(restored.background, regular.background);
        assert_eq!(restored.primary, regular.primary);
        assert_eq!(restored.border, regular.border);
    }

    #[gpui_kit::test]
    fn an_unchanged_preference_leaves_the_theme_alone(cx: &mut TestAppContext) {
        init(cx);
        cx.update(|cx| set_high_contrast(HighContrast::Theme(WINDOWS_PALETTE), cx));
        // A color the palette does not set would be rewritten by a reload.
        cx.update(|cx| Theme::update(cx, |theme| theme.colors.red = rgb(0x12_34_56).into()));
        cx.update(|cx| set_high_contrast(HighContrast::Theme(WINDOWS_PALETTE), cx));
        assert_eq!(hex(colors(cx).red), 0x12_34_56);
    }

    #[gpui_kit::test]
    fn refreshing_applies_what_the_system_reports(cx: &mut TestAppContext) {
        init(cx);
        cx.update(install);
        // `install` reads the real system. Whatever it says, refreshing must
        // leave the theme in the state for that preference.
        cx.update(refresh);
        let expected = cx.update(|cx| high_contrast(cx));
        assert_eq!(expected, folio_platform::high_contrast());
        let background = hex(colors(cx).background);
        match expected {
            HighContrast::Theme(palette) => assert_eq!(background, palette.window),
            HighContrast::Increased => assert_eq!(background, INCREASED_CONTRAST_LIGHT.window),
            HighContrast::Off => {}
        }
    }
}
