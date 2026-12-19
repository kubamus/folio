//! The folder listing as a view of its own.
//!
//! Scrolling and hovering a row notify the view that painted the row. When
//! the listing shared a view with the toolbar, the sidebar and the banners,
//! every wheel step and every row crossed by the pointer built all of them
//! again. As a separate view, those events only build the listing.

use super::Browser;
use gpui_kit::{component::v_flex, *};

/// Shows what [`Browser::folder_contents`] builds, and builds it again
/// whenever the browser changes.
pub(super) struct FolderContents {
    browser: WeakEntity<Browser>,
    _follow_browser: Subscription,
}

impl FolderContents {
    pub(super) fn new(browser: &Entity<Browser>, cx: &mut Context<Self>) -> Self {
        Self {
            browser: browser.downgrade(),
            _follow_browser: cx.observe(browser, |_, _, cx| cx.notify()),
        }
    }
}

impl Render for FolderContents {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.browser.upgrade() {
            Some(browser) => v_flex()
                .size_full()
                .child(browser.update(cx, |browser, cx| browser.folder_contents(cx)))
                .into_any_element(),
            None => Empty.into_any_element(),
        }
    }
}

impl Browser {
    /// Builds only the listing again, for a change that shows nowhere else,
    /// such as the icons and details of rows that scrolled into view. Anything
    /// else shown beside the listing (the preview panel) needs a full notify.
    pub(super) fn notify_listing(&mut self, cx: &mut Context<Self>) {
        match &self.contents {
            Some(contents) if !self.media.open && !self.media.quick_look => {
                contents.update(cx, |_, cx| cx.notify());
            }
            _ => cx.notify(),
        }
    }
}
