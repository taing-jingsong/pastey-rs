//! Side panel with the full contents of one clip.

use std::cell::Cell;
use std::path::Path;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{AnyThread, MainThreadMarker, sel};
use objc2_app_kit::{
    NSAutoresizingMaskOptions as Resize, NSButton, NSColor, NSFont, NSImage, NSImageScaling,
    NSImageView, NSLineBreakMode, NSScrollView, NSStandardKeyBindingResponding, NSTextField,
    NSTextView, NSView, NSWindow, NSWindowOrderingMode,
};
use objc2_foundation::{NSRect, NSSize, NSString};

use crate::app::{Panel, app_name, make_panel, screen_area};
use crate::row::{age, icon_button, rect, symbol};
use crate::store::{Clip, Kind};

const WIDTH: f64 = 380.0;
const HEADER: f64 = 40.0;
const GAP: f64 = 8.0;

pub struct Preview {
    pub panel: Retained<Panel>,
    title: Retained<NSTextField>,
    pin: Retained<NSButton>,
    scroll: Retained<NSScrollView>,
    text: Retained<NSTextView>,
    image: Retained<NSImageView>,
    shown: Cell<Option<i64>>,
    /// Kept so that re-showing the same clip does not load it again.
    loaded: Cell<Option<i64>>,
}

impl Preview {
    /// `target` must implement `pinPreview:`, `copyPreview:` and `closePreview:`.
    pub fn new(target: &AnyObject, mtm: MainThreadMarker) -> Self {
        let size = NSSize::new(WIDTH, 520.0);
        let (panel, content) = make_panel(size, mtm);
        let top = size.height - HEADER;

        let title = NSTextField::labelWithString(&NSString::new(), mtm);
        title.setFrame(rect(14.0, top + 11.0, WIDTH - 110.0, 17.0));
        title.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        title.setTextColor(Some(&NSColor::secondaryLabelColor()));
        title.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        title.setAutoresizingMask(Resize::ViewMinYMargin);
        content.addSubview(&title);

        let button = |slot: f64, name: &str, label: &str, action| {
            let button = icon_button(name, label, target, action, mtm);
            button.setFrame(rect(WIDTH - 8.0 - 28.0 * slot, top + 8.0, 24.0, 24.0));
            button.setAutoresizingMask(Resize::ViewMinYMargin);
            content.addSubview(&button);
            button
        };
        let pin = button(3.0, "star", "Pin", sel!(pinPreview:));
        button(2.0, "doc.on.doc", "Copy", sel!(copyPreview:));
        button(1.0, "xmark", "Close preview", sel!(closePreview:));

        let body = rect(0.0, 0.0, WIDTH, top);
        let scroll = NSTextView::scrollableTextView(mtm);
        let text = scroll
            .documentView()
            .and_then(|v| v.downcast::<NSTextView>().ok())
            .expect("scrollableTextView holds a text view");
        text.setEditable(false);
        text.setRichText(false);
        text.setDrawsBackground(false);
        text.setTextContainerInset(NSSize::new(10.0, 8.0));
        text.setFont(NSFont::userFixedPitchFontOfSize(12.0).as_deref());
        scroll.setDrawsBackground(false);
        scroll.setAutomaticallyAdjustsContentInsets(false);
        let image = NSImageView::new(mtm);
        image.setImageScaling(NSImageScaling::ScaleProportionallyDown);
        for (view, frame) in [
            (&*scroll as &NSView, body),
            (&image, rect(12.0, 12.0, WIDTH - 24.0, top - 12.0)),
        ] {
            view.setFrame(frame);
            view.setAutoresizingMask(Resize::ViewWidthSizable | Resize::ViewHeightSizable);
            content.addSubview(view);
        }

        Self {
            panel,
            title,
            pin,
            scroll,
            text,
            image,
            shown: Cell::new(None),
            loaded: Cell::new(None),
        }
    }

    /// The clip on screen, if the preview is open.
    pub fn shown(&self) -> Option<i64> {
        self.shown.get()
    }

    /// `load` gives the full text of a text clip.
    pub fn show(&self, clip: &Clip, now: i64, parent: &NSWindow, load: impl FnOnce() -> String) {
        let (name, action) = if clip.pinned {
            ("star.fill", "Unpin")
        } else {
            ("star", "Pin")
        };
        self.pin.setImage(Some(&symbol(name, action)));
        self.pin.setToolTip(Some(&NSString::from_str(action)));
        self.pin
            .setContentTintColor(clip.pinned.then(NSColor::systemYellowColor).as_deref());

        if self.loaded.replace(Some(clip.id)) != Some(clip.id) {
            let details = match &clip.kind {
                Kind::Text | Kind::Files => self.fill_text(&load()),
                Kind::Image(path) => self.fill_image(path),
            };
            let mut title = format!("{details} · {}", age(clip.created_at, now));
            if let Some(app) = &clip.app {
                title = format!("{title} · {}", app_name(app));
            }
            self.title.setStringValue(&NSString::from_str(&title));
            let is_image = matches!(clip.kind, Kind::Image(_));
            self.scroll.setHidden(is_image);
            self.image.setHidden(!is_image);
        }

        self.panel
            .setFrame_display(place(parent.frame(), screen_area(parent)), true);
        if self.shown.replace(Some(clip.id)).is_none() {
            // SAFETY: the preview is a different window from its parent.
            unsafe { parent.addChildWindow_ordered(&self.panel, NSWindowOrderingMode::Above) };
        }
    }

    fn fill_text(&self, text: &str) -> String {
        self.text.setString(&NSString::from_str(text));
        // SAFETY: the sender may be nil.
        unsafe { self.text.scrollToBeginningOfDocument(None) };
        let (lines, chars) = (text.lines().count(), text.chars().count());
        format!(
            "{lines} line{}, {chars} characters",
            if lines == 1 { "" } else { "s" }
        )
    }

    fn fill_image(&self, path: &Path) -> String {
        let name = NSString::from_str(&path.to_string_lossy());
        let image = NSImage::initWithContentsOfFile(NSImage::alloc(), &name);
        self.image.setImage(image.as_deref());
        if image.is_some() {
            "Image".into()
        } else {
            "Image file unavailable".into()
        }
    }

    pub fn hide(&self) {
        if self.shown.take().is_some() {
            if let Some(parent) = self.panel.parentWindow() {
                parent.removeChildWindow(&self.panel);
            }
            self.panel.orderOut(None);
            // Do not keep a large image or text in memory while hidden.
            self.loaded.replace(None);
            self.image.setImage(None);
            self.text.setString(&NSString::new());
        }
    }
}

/// Right of the history window, or left of it when there is no room.
fn place(parent: NSRect, screen: NSRect) -> NSRect {
    let mut x = parent.max().x + GAP;
    if x + WIDTH > screen.max().x {
        x = (parent.origin.x - GAP - WIDTH).max(screen.origin.x);
    }
    rect(x, parent.origin.y, WIDTH, parent.size.height)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flips_to_the_left_at_the_screen_edge() {
        let screen = rect(0.0, 0.0, 1440.0, 900.0);
        assert_eq!(
            place(rect(100.0, 50.0, 420.0, 520.0), screen).origin.x,
            528.0
        );
        assert_eq!(
            place(rect(1000.0, 50.0, 420.0, 520.0), screen).origin.x,
            612.0
        );
        assert_eq!(place(rect(300.0, 50.0, 900.0, 520.0), screen).origin.x, 0.0);
    }
}
