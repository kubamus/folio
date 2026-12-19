//! How much room a browser pane has, which decides what its bars show.
//!
//! A pane's width depends on the window, the split, the sidebar and the
//! preview panel, which only layout knows. The pane measures itself once after
//! layout ([`measure_pane_width`]), and every render derives its bar layouts
//! from that width, so a split pane adapts to its own width and not the
//! window's.

use super::Browser;
use gpui_kit::*;

/// Width of the sidebar, in rems.
pub(super) const SIDEBAR_REMS: f32 = 12.;
/// Width of the preview panel, in rems.
pub(super) const PREVIEW_REMS: f32 = 18.;

/// Content pane widths, in rems, from which each toolbar stage fits. The full
/// set of buttons needs about 31 rems and the reduced set about 24.
const FULL_TOOLBAR_REMS: f32 = 34.;
const REDUCED_TOOLBAR_REMS: f32 = 25.;

/// Pane widths, in rems, from which the navigation row has room for a wide or
/// medium filter field next to the trail.
const WIDE_HEADER_REMS: f32 = 52.;
const MEDIUM_HEADER_REMS: f32 = 34.;

/// Which commands the command bar shows as buttons. The rest are in its
/// "More" menu, least used first.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum ToolbarFit {
    /// New, the clipboard commands, Sort, View, More and the details pane
    /// toggle are all in the bar.
    #[default]
    Full,
    /// Sort and the details pane toggle are in "More". The clipboard
    /// commands stay.
    Reduced,
    /// Only New, View and More stay: the clipboard commands, rename and
    /// delete join the others in "More".
    Minimal,
}

impl ToolbarFit {
    /// The fit for a command bar of `rems` width.
    pub(super) fn for_width(rems: f32) -> Self {
        if rems >= FULL_TOOLBAR_REMS {
            Self::Full
        } else if rems >= REDUCED_TOOLBAR_REMS {
            Self::Reduced
        } else {
            Self::Minimal
        }
    }
}

/// How the navigation row (back, trail, refresh, filter) uses its width.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum HeaderFit {
    /// A wide filter field and up to three folders of the trail.
    #[default]
    Wide,
    /// A shorter filter field and two folders of the trail.
    Medium,
    /// The filter moves to its own row below, and the trail keeps only the
    /// current folder. Every other ancestor is in the "…" menu.
    Narrow,
}

impl HeaderFit {
    /// The fit for a pane of `rems` width.
    pub(super) fn for_width(rems: f32) -> Self {
        if rems >= WIDE_HEADER_REMS {
            Self::Wide
        } else if rems >= MEDIUM_HEADER_REMS {
            Self::Medium
        } else {
            Self::Narrow
        }
    }

    /// How many folders of the path the trail shows, counting the current one.
    pub(super) fn visible_crumbs(self) -> usize {
        match self {
            Self::Wide => 3,
            Self::Medium => 2,
            Self::Narrow => 1,
        }
    }

    /// Width of the filter field in the navigation row, in rems. `None` when
    /// the filter has a row of its own.
    pub(super) fn inline_filter_rems(self) -> Option<f32> {
        match self {
            Self::Wide => Some(12.),
            Self::Medium => Some(8.),
            Self::Narrow => None,
        }
    }
}

impl Browser {
    // Keep an explicit choice in a narrow split independent of the full window.
    pub(super) fn sidebar_visible(&self) -> bool {
        if self.header_fit == HeaderFit::Narrow {
            self.narrow_sidebar
        } else {
            self.sidebar
        }
    }

    pub(super) fn set_sidebar_visible(&mut self, visible: bool) {
        if self.header_fit == HeaderFit::Narrow {
            self.narrow_sidebar = visible;
        } else {
            self.sidebar = visible;
        }
    }
}

/// An invisible element that records the pane's width. The browser renders
/// again with the matching layout when the width changes.
pub(super) fn measure_pane_width(browser: Entity<Browser>) -> impl IntoElement {
    canvas(
        move |bounds, window, cx| {
            let width = bounds.size.width;
            if browser.read(cx).pane_width != Some(width) {
                let browser = browser.clone();
                window.defer(cx, move |_, cx| {
                    browser.update(cx, |browser, cx| {
                        browser.pane_width = Some(width);
                        cx.notify();
                    });
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::{HeaderFit, ToolbarFit};

    #[test]
    fn the_toolbar_gives_up_buttons_in_stages() {
        assert_eq!(ToolbarFit::for_width(60.), ToolbarFit::Full);
        assert_eq!(ToolbarFit::for_width(33.9), ToolbarFit::Reduced);
        assert_eq!(ToolbarFit::for_width(25.), ToolbarFit::Reduced);
        assert_eq!(ToolbarFit::for_width(24.9), ToolbarFit::Minimal);
    }

    #[test]
    fn a_narrower_header_shows_fewer_folders_and_a_smaller_filter() {
        assert_eq!(HeaderFit::for_width(60.), HeaderFit::Wide);
        assert_eq!(HeaderFit::for_width(40.), HeaderFit::Medium);
        assert_eq!(HeaderFit::for_width(20.), HeaderFit::Narrow);
        assert!(HeaderFit::Wide.visible_crumbs() > HeaderFit::Narrow.visible_crumbs());
        assert_eq!(HeaderFit::Narrow.inline_filter_rems(), None);
    }
}
