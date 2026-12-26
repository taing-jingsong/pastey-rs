//! One line of the history list.

use std::cell::{Cell, OnceCell};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSBackgroundStyle, NSButton, NSColor, NSFont, NSImage, NSImageView, NSLineBreakMode,
    NSTableCellView, NSTableRowView, NSTextField, NSView,
};
use objc2_foundation::{
    NSDate, NSDateFormatter, NSDateFormatterStyle, NSPoint, NSRect, NSSize, NSString,
};

use crate::color;
use crate::store::{Clip, Kind};

pub fn symbol(name: &str, description: &str) -> Retained<NSImage> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        Some(&NSString::from_str(description)),
    )
    .unwrap_or_else(|| panic!("SF Symbol {name} exists since macOS 11"))
}

/// Borderless button showing an SF Symbol.
pub fn icon_button(
    name: &str,
    description: &str,
    target: &AnyObject,
    action: Sel,
    mtm: MainThreadMarker,
) -> Retained<NSButton> {
    // SAFETY: callers pass a target that implements `action` with one sender argument.
    let button = unsafe {
        NSButton::buttonWithImage_target_action(
            &symbol(name, description),
            Some(target),
            Some(action),
            mtm,
        )
    };
    button.setBordered(false);
    button.setToolTip(Some(&NSString::from_str(description)));
    button
}

pub fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

/// "just now", "5m ago", "3h ago", "Yesterday", or a date.
pub fn age(created_at: i64, now: i64) -> String {
    match (now - created_at).max(0) / 60_000 {
        0 => "just now".into(),
        minutes @ 1..60 => format!("{minutes}m ago"),
        minutes @ 60..1440 => format!("{}h ago", minutes / 60),
        _ => format_date(created_at, NSDateFormatterStyle::NoStyle),
    }
}

fn format_date(created_at: i64, time: NSDateFormatterStyle) -> String {
    let formatter = NSDateFormatter::new();
    formatter.setDateStyle(NSDateFormatterStyle::MediumStyle);
    formatter.setTimeStyle(time);
    formatter.setDoesRelativeDateFormatting(true);
    let date = NSDate::dateWithTimeIntervalSince1970(created_at as f64 / 1000.0);
    formatter.stringFromDate(&date).to_string()
}

define_class!(
    // SAFETY: NSTableRowView allows subclassing, and this type does not implement Drop.
    #[unsafe(super(NSTableRowView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PasteyRow"]
    pub struct RowView;

    impl RowView {
        /// Accent colour even though the search field, not the list, has the focus.
        #[unsafe(method(isEmphasized))]
        fn is_emphasized(&self) -> bool {
            true
        }
    }
);

impl RowView {
    pub fn new(mtm: MainThreadMarker) -> Retained<Self> {
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

struct Parts {
    badge: Retained<NSTextField>,
    icon: Retained<NSImageView>,
    text: Retained<NSTextField>,
    time: Retained<NSTextField>,
    preview: Retained<NSButton>,
    pin: Retained<NSButton>,
}

#[derive(Default)]
pub struct Ivars {
    parts: OnceCell<Parts>,
    pinned: Cell<bool>,
    selected: Cell<bool>,
}

define_class!(
    // SAFETY: NSTableCellView allows subclassing, and this type does not implement Drop.
    #[unsafe(super(NSTableCellView))]
    #[thread_kind = MainThreadOnly]
    #[name = "PasteyCell"]
    #[ivars = Ivars]
    pub struct ClipCell;

    impl ClipCell {
        /// AppKit reports selection this way; it also turns the labels white.
        #[unsafe(method(setBackgroundStyle:))]
        fn set_background_style(&self, style: NSBackgroundStyle) {
            unsafe { msg_send![super(self), setBackgroundStyle: style] }
            self.ivars().selected.set(style == NSBackgroundStyle::Emphasized);
            self.setNeedsLayout(true);
        }

        #[unsafe(method(layout))]
        fn layout(&self) {
            unsafe { msg_send![super(self), layout] }
            self.arrange();
        }
    }
);

impl ClipCell {
    /// `target` must implement `previewRow:` and `pinRow:`.
    pub fn new(target: &AnyObject, mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars::default());
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        let label = |size: f64, color: &NSColor| {
            let label = NSTextField::labelWithString(&NSString::new(), mtm);
            label.setFont(Some(&NSFont::systemFontOfSize(size)));
            label.setTextColor(Some(color));
            label
        };
        let parts = Parts {
            badge: label(11.0, &NSColor::secondaryLabelColor()),
            icon: NSImageView::new(mtm),
            text: label(13.0, &NSColor::labelColor()),
            time: label(11.0, &NSColor::secondaryLabelColor()),
            preview: icon_button("chevron.right", "Preview", target, sel!(previewRow:), mtm),
            pin: icon_button("star", "Pin", target, sel!(pinRow:), mtm),
        };
        let views: [&NSView; 6] = [
            &parts.badge,
            &parts.icon,
            &parts.text,
            &parts.time,
            &parts.preview,
            &parts.pin,
        ];
        for view in views {
            this.addSubview(view);
        }
        let _ = this.ivars().parts.set(parts);
        this
    }

    fn parts(&self) -> &Parts {
        self.ivars().parts.get().expect("set in new")
    }

    pub fn show(&self, clip: &Clip, row: usize, lines: u32, now: i64) {
        let parts = self.parts();
        let badge = if row < 9 {
            format!("⌘{}", row + 1)
        } else {
            String::new()
        };
        parts.badge.setStringValue(&NSString::from_str(&badge));

        let swatch = match clip.kind {
            Kind::Text => color::parse(&clip.preview),
            Kind::Image(_) => None,
        };
        let icon = match (&clip.kind, swatch) {
            (Kind::Image(_), _) => Some(symbol("photo", "Image")),
            (Kind::Text, Some(_)) => Some(symbol("square.fill", "Colour")),
            (Kind::Text, None) => None,
        };
        parts.icon.setImage(icon.as_deref());
        let tint = swatch.map(|c| {
            NSColor::colorWithSRGBRed_green_blue_alpha(
                f64::from(c.r) / 255.0,
                f64::from(c.g) / 255.0,
                f64::from(c.b) / 255.0,
                c.alpha,
            )
        });
        parts.icon.setContentTintColor(tint.as_deref());

        let text = match clip.kind {
            Kind::Image(_) => "Image".into(),
            Kind::Text if lines == 1 => clip
                .preview
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            // Leading blank lines would show as an empty row.
            Kind::Text => clip.preview.trim_start().to_owned(),
        };
        parts.text.setStringValue(&NSString::from_str(&text));
        parts.text.setMaximumNumberOfLines(lines as isize);
        parts.text.setLineBreakMode(if lines == 1 {
            NSLineBreakMode::ByTruncatingTail
        } else {
            NSLineBreakMode::ByWordWrapping
        });
        if let Some(cell) = parts.text.cell() {
            cell.setTruncatesLastVisibleLine(true);
        }

        parts
            .time
            .setStringValue(&NSString::from_str(&age(clip.created_at, now)));
        let full = format_date(clip.created_at, NSDateFormatterStyle::ShortStyle);
        parts.time.setToolTip(Some(&NSString::from_str(&full)));

        let (name, action) = if clip.pinned {
            ("star.fill", "Unpin")
        } else {
            ("star", "Pin")
        };
        parts.pin.setImage(Some(&symbol(name, action)));
        parts.pin.setToolTip(Some(&NSString::from_str(action)));
        parts
            .pin
            .setContentTintColor(clip.pinned.then(NSColor::systemYellowColor).as_deref());
        self.ivars().pinned.set(clip.pinned);
        self.setNeedsLayout(true);
    }

    /// The time and buttons only show on the selected row; the star also on pinned rows.
    fn arrange(&self) {
        let (parts, NSSize { width, height }) = (self.parts(), self.bounds().size);
        let selected = self.ivars().selected.get();
        parts.time.setHidden(!selected);
        parts.preview.setHidden(!selected);
        parts.pin.setHidden(!selected && !self.ivars().pinned.get());

        let centred = |x: f64, w: f64, h: f64| rect(x, (height - h) / 2.0, w, h);
        parts.badge.setFrame(centred(0.0, 26.0, 14.0));
        parts.icon.setFrame(centred(28.0, 16.0, 16.0));
        let left = if parts.icon.image().is_some() {
            50.0
        } else {
            28.0
        };

        let mut right = width - 20.0;
        parts.pin.setFrame(centred(right, 20.0, 20.0));
        if selected {
            parts.preview.setFrame(centred(right - 20.0, 20.0, 20.0));
            let time = parts.time.fittingSize();
            right -= 24.0 + time.width;
            parts.time.setFrame(centred(right, time.width, time.height));
        } else if parts.pin.isHidden() {
            right = width;
        }

        let room = (right - 6.0 - left).max(0.0);
        let fit = parts.text.sizeThatFits(NSSize::new(room, height));
        parts
            .text
            .setFrame(centred(left, room, fit.height.min(height)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ages() {
        let now = 1_800_000_000_000;
        let minute = 60_000;
        assert_eq!(age(now + minute, now), "just now");
        assert_eq!(age(now - minute + 1, now), "just now");
        assert_eq!(age(now - 59 * minute, now), "59m ago");
        assert_eq!(age(now - 1439 * minute, now), "23h ago");
        assert!(age(now - 400 * 1440 * minute, now).contains("2025"));
    }
}
