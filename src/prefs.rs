//! Preferences window. Every change is saved and applied at once.

use std::cell::{OnceCell, RefCell};
use std::path::Path;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::app::App;
use crate::row::{rect, symbol};
use crate::settings::{self as keys, SHORTCUTS, Settings};
use crate::system;

const WIDTH: f64 = 580.0;
const LAUNCH_AT_LOGIN: &str = "launchAtLogin";
const REPOSITORY: &str = "https://github.com/TaingJingSong/pastey";

/// Key, unit, smallest and largest value.
const NUMBERS: [(&str, &str, u32, u32); 4] = [
    (keys::MAX_ITEMS, "clips", 1, 100_000),
    (keys::MAX_AGE_DAYS, "days", 1, 365),
    (keys::MAX_IMAGE_MB, "MB", 1, 100),
    (keys::AUTO_PASTE_DELAY, "ms", 1, 1000),
];

type Row = (&'static str, Retained<NSView>, &'static str);

pub struct Ivars {
    app: Retained<App>,
    window: OnceCell<Retained<NSWindow>>,
    excluded: RefCell<Option<Retained<NSTextView>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and Prefs does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PasteyPrefs"]
    #[ivars = Ivars]
    pub struct Prefs;

    unsafe impl NSObjectProtocol for Prefs {}

    unsafe impl NSWindowDelegate for Prefs {
        #[unsafe(method(windowWillClose:))]
        fn will_close(&self, _notification: &NSNotification) {
            // Ends editing, which saves a half-typed value.
            self.window().makeFirstResponder(None);
            NSApplication::sharedApplication(self.mtm()).hide(None);
        }
    }

    unsafe impl NSTextDelegate for Prefs {
        #[unsafe(method(textDidEndEditing:))]
        fn did_end_editing(&self, _notification: &NSNotification) {
            self.save_excluded();
        }
    }

    unsafe impl NSTextViewDelegate for Prefs {}

    // Each control's identifier is the preference it changes.
    impl Prefs {
        #[unsafe(method(toggled:))]
        fn toggled(&self, sender: &NSButton) {
            let on = sender.state() == NSControlStateValueOn;
            let key = identifier(sender);
            if key == LAUNCH_AT_LOGIN {
                if let Err(error) = system::set_launch_at_login(on) {
                    sender.setState(if on { NSControlStateValueOff } else { NSControlStateValueOn });
                    self.alert("Could not change launch at login", &error);
                }
                return;
            }
            if key == keys::AUTO_PASTE && on {
                system::ask_to_paste();
            }
            keys::set_bool(self.defaults(), &key, on);
            self.ivars().app.settings_changed();
        }

        #[unsafe(method(chosen:))]
        fn chosen(&self, sender: &NSSegmentedControl) {
            let (defaults, choice) = (self.defaults(), sender.selectedSegment() as usize);
            match identifier(sender).as_str() {
                keys::SHORTCUT_KEY => {
                    let (_, key, modifiers) = SHORTCUTS[choice];
                    keys::set_number(defaults, keys::SHORTCUT_KEY, key);
                    keys::set_number(defaults, keys::SHORTCUT_MODIFIERS, modifiers);
                }
                keys::PREVIEW_LINES => {
                    keys::set_number(defaults, keys::PREVIEW_LINES, choice as u32 + 1);
                }
                keys::THEME => {
                    keys::set_string(defaults, keys::THEME, ["system", "light", "dark"][choice]);
                }
                _ => {
                    keys::set_string(defaults, keys::HISTORY_POSITION, ["menubar", "mouse"][choice]);
                }
            }
            self.ivars().app.settings_changed();
        }

        #[unsafe(method(numberChanged:))]
        fn number_changed(&self, sender: &NSTextField) {
            let key = identifier(sender);
            let Some((_, _, min, max)) = NUMBERS.iter().find(|n| n.0 == key) else { return };
            // Not a number: put the saved value back.
            let typed = sender.stringValue().to_string().trim().parse::<i64>().ok();
            if let Some(typed) = typed {
                let value = typed.clamp((*min).into(), (*max).into()) as u32;
                keys::set_number(self.defaults(), &key, value);
                self.ivars().app.settings_changed();
            }
            let saved = number(&self.ivars().app.settings(), &key);
            sender.setStringValue(&NSString::from_str(&saved.to_string()));
        }

        #[unsafe(method(resetSize:))]
        fn reset_size(&self, _sender: Option<&AnyObject>) {
            for key in [keys::WIDTH, keys::HEIGHT] {
                self.defaults().removeObjectForKey(&NSString::from_str(key));
            }
            self.ivars().app.settings_changed();
        }

        #[unsafe(method(clearHistory:))]
        fn clear_history(&self, _sender: Option<&AnyObject>) {
            self.ivars().app.ask_to_clear();
        }

        #[unsafe(method(exportHistory:))]
        fn export_history(&self, _sender: Option<&AnyObject>) {
            let panel = NSSavePanel::savePanel(self.mtm());
            panel.setNameFieldStringValue(ns_string!("Clipboard History.pastey"));
            panel.setMessage(Some(ns_string!("The file is not encrypted and holds everything you copied.")));
            if panel.runModal() == NSModalResponseOK
                && let Some(path) = panel.URL().and_then(|url| url.path())
                && let Err(error) = self.ivars().app.export(Path::new(&path.to_string()))
            {
                self.alert("Could not export the history", &error.to_string());
            }
        }

        #[unsafe(method(importHistory:))]
        fn import_history(&self, _sender: Option<&AnyObject>) {
            let panel = NSOpenPanel::openPanel(self.mtm());
            if panel.runModal() != NSModalResponseOK {
                return;
            }
            let Some(path) = panel.URL().and_then(|url| url.path()) else { return };
            match self.ivars().app.import(Path::new(&path.to_string())) {
                Ok(added) => self.alert(
                    &format!("{added} clips added"),
                    "Clips you already had, or beyond the limits set above, are left out.",
                ),
                Err(error) => self.alert("Could not import the file", &error.to_string()),
            }
        }

        #[unsafe(method(addApp:))]
        fn add_app(&self, _sender: Option<&AnyObject>) {
            let panel = NSOpenPanel::openPanel(self.mtm());
            panel.setDirectoryURL(Some(&NSURL::fileURLWithPath(ns_string!("/Applications"))));
            panel.setAllowsMultipleSelection(true);
            if panel.runModal() != NSModalResponseOK {
                return;
            }
            let Some(view) = self.ivars().excluded.borrow().clone() else { return };
            let mut text = view.string().to_string();
            for url in panel.URLs() {
                match NSBundle::bundleWithURL(&url).and_then(|b| b.bundleIdentifier()) {
                    Some(id) => text = format!("{}\n{id}", text.trim_end()),
                    None => self.alert("That is not an app", "Choose an app, such as one in Applications."),
                }
            }
            view.setString(&NSString::from_str(text.trim_start()));
            self.save_excluded();
        }

        #[unsafe(method(openRepository:))]
        fn open_repository(&self, _sender: Option<&AnyObject>) {
            if let Some(url) = NSURL::URLWithString(&NSString::from_str(REPOSITORY)) {
                NSWorkspace::sharedWorkspace().openURL(&url);
            }
        }

        #[unsafe(method(resetAll:))]
        fn reset_all(&self, _sender: Option<&AnyObject>) {
            let alert = NSAlert::new(self.mtm());
            alert.setMessageText(ns_string!("Reset all settings?"));
            alert.setInformativeText(ns_string!("Your clipboard history is kept."));
            alert.addButtonWithTitle(ns_string!("Reset"));
            alert.addButtonWithTitle(ns_string!("Cancel"));
            if alert.runModal() == NSAlertFirstButtonReturn {
                keys::reset(self.defaults());
                self.ivars().app.settings_changed();
                self.fill();
            }
        }
    }
);

fn identifier(view: &NSView) -> String {
    view.identifier()
        .map(|id| id.to_string())
        .unwrap_or_default()
}

fn number(settings: &Settings, key: &str) -> u32 {
    match key {
        keys::MAX_ITEMS => settings.max_items,
        keys::MAX_AGE_DAYS => settings.max_age_days,
        keys::MAX_IMAGE_MB => settings.max_image_mb,
        _ => settings.auto_paste_delay_ms,
    }
}

impl Prefs {
    pub fn new(app: &App, mtm: MainThreadMarker) -> Retained<Self> {
        use objc2::Message;
        let this = Self::alloc(mtm).set_ivars(Ivars {
            app: app.retain(),
            window: OnceCell::new(),
            excluded: RefCell::new(None),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect(0.0, 0.0, WIDTH, 320.0),
                NSWindowStyleMask::Titled | NSWindowStyleMask::Closable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        // SAFETY: we hold a reference, so closing must not release the window.
        unsafe { window.setReleasedWhenClosed(false) };
        window.setToolbarStyle(NSWindowToolbarStyle::Preference);
        window.setDelegate(Some(ProtocolObject::from_ref(&*this)));
        let _ = this.ivars().window.set(window);
        this.fill();
        this
    }

    pub fn open(&self) {
        self.window().center();
        #[allow(deprecated)] // its replacement needs macOS 14
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
        self.window().makeKeyAndOrderFront(None);
    }

    pub fn window(&self) -> &NSWindow {
        self.ivars().window.get().expect("set in open")
    }

    pub fn is_open(&self) -> bool {
        self.window().isVisible()
    }

    fn defaults(&self) -> &NSUserDefaults {
        self.ivars().app.defaults()
    }

    fn alert(&self, title: &str, details: &str) {
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(details));
        alert.runModal();
    }

    /// One bundle ID per line.
    fn save_excluded(&self) {
        let Some(view) = self.ivars().excluded.borrow().clone() else {
            return;
        };
        let mut apps: Vec<String> = vec![];
        for line in view.string().to_string().lines().map(str::trim) {
            if !line.is_empty() && !apps.iter().any(|a| a.eq_ignore_ascii_case(line)) {
                apps.push(line.into());
            }
        }
        keys::set_strings(self.defaults(), keys::EXCLUDED_APPS, &apps);
        self.ivars().app.settings_changed();
    }

    /// Builds all sections from the current values.
    fn fill(&self) {
        let s = self.ivars().app.settings();
        let theme = ["system", "light", "dark"]
            .iter()
            .position(|t| *t == s.theme)
            .unwrap_or(0);
        let shortcut = SHORTCUTS.iter().position(|p| (p.1, p.2) == s.shortcut);
        let shortcuts = SHORTCUTS.map(|p| p.0);

        let tabs = NSTabViewController::new(self.mtm());
        tabs.setTabStyle(NSTabViewControllerTabStyle::Toolbar);
        let add = |name: &str, icon: &str, rows: Vec<Row>| {
            let controller = NSViewController::new(self.mtm());
            let view = self.section(rows);
            // The window takes this size when the section is chosen.
            controller.setPreferredContentSize(view.fittingSize());
            controller.setView(&view);
            controller.setTitle(Some(&NSString::from_str(name)));
            let item = NSTabViewItem::tabViewItemWithViewController(&controller);
            item.setImage(Some(&symbol(icon, name)));
            tabs.addTabViewItem(&item);
        };

        add(
            "General",
            "gearshape",
            vec![
                (
                    "Launch at login:",
                    self.checkbox(LAUNCH_AT_LOGIN, system::launches_at_login()),
                    "",
                ),
                (
                    "Show history at:",
                    self.choice(
                        keys::HISTORY_POSITION,
                        &["Menu bar", "Mouse position"],
                        Some(s.at_mouse.into()),
                    ),
                    "",
                ),
                (
                    "Window size:",
                    self.button("Reset to 420 × 520", sel!(resetSize:)),
                    "Drag the edges of the history window to resize it.",
                ),
                (
                    "Auto-paste:",
                    self.checkbox(keys::AUTO_PASTE, s.auto_paste),
                    if s.auto_paste && !system::can_paste() {
                        "Not working yet: turn on Pastey in System Settings, under Privacy & Security, Accessibility."
                    } else {
                        "Pastes the chosen clip into the app you were using. Needs the Accessibility permission."
                    },
                ),
                (
                    "Paste delay:",
                    self.number(keys::AUTO_PASTE_DELAY, &s),
                    "Raise this if auto-paste misses in some apps.",
                ),
            ],
        );
        add(
            "Appearance",
            "paintbrush",
            vec![
                (
                    "Theme:",
                    self.choice(keys::THEME, &["System", "Light", "Dark"], Some(theme)),
                    "",
                ),
                (
                    "Preview lines:",
                    self.choice(
                        keys::PREVIEW_LINES,
                        &["1", "2", "3"],
                        Some(s.preview_lines as usize - 1),
                    ),
                    "Lines shown for each clip in the history.",
                ),
            ],
        );
        add(
            "History",
            "clock",
            vec![
                (
                    "Clips kept:",
                    self.number(keys::MAX_ITEMS, &s),
                    "Older clips are deleted when you next copy something. Pinned clips stay.",
                ),
                (
                    "Delete after:",
                    self.number(keys::MAX_AGE_DAYS, &s),
                    "Pinned clips stay.",
                ),
                (
                    "Save images:",
                    self.checkbox(keys::CAPTURE_IMAGES, s.capture_images),
                    "",
                ),
                (
                    "Largest image:",
                    self.number(keys::MAX_IMAGE_MB, &s),
                    "Larger images are not saved.",
                ),
                (
                    "Clear:",
                    self.button("Clear History…", sel!(clearHistory:)),
                    "",
                ),
                (
                    "Backup:",
                    self.button("Export…", sel!(exportHistory:)),
                    "One file with all clips and images, not encrypted.",
                ),
                ("", self.button("Import…", sel!(importHistory:)), ""),
            ],
        );
        add(
            "Shortcuts",
            "keyboard",
            vec![(
                "Show history:",
                self.choice(keys::SHORTCUT_KEY, &shortcuts, shortcut),
                "Works in every app.",
            )],
        );
        add(
            "Privacy",
            "hand.raised",
            vec![
                (
                    "Never save from:",
                    self.excluded_list(&s),
                    "One app bundle ID per line. Copies marked private by password managers are always skipped.",
                ),
                ("", self.button("Add App…", sel!(addApp:)), ""),
            ],
        );
        let version = format!("Pastey {}", env!("CARGO_PKG_VERSION"));
        let version = NSTextField::labelWithString(&NSString::from_str(&version), self.mtm());
        add(
            "About",
            "info.circle",
            vec![
                (
                    "Version:",
                    Retained::into_super(Retained::into_super(version)),
                    "Your history stays on this Mac. Pastey never uses the network.",
                ),
                (
                    "Source code:",
                    self.button("Open GitHub", sel!(openRepository:)),
                    "",
                ),
                (
                    "Settings:",
                    self.button("Reset All Settings…", sel!(resetAll:)),
                    "",
                ),
            ],
        );
        self.window().setContentViewController(Some(&tabs));
    }

    fn section(&self, rows: Vec<Row>) -> Retained<NSView> {
        let mtm = self.mtm();
        let mut cells: Vec<Retained<NSArray<NSView>>> = vec![];
        for (label, control, hint) in rows {
            control.setAccessibilityLabel(Some(&NSString::from_str(label.trim_end_matches(':'))));
            let label = NSTextField::labelWithString(&NSString::from_str(label), mtm);
            cells.push(NSArray::from_slice(&[&*label as &NSView, &control]));
            if !hint.is_empty() {
                let hint = NSTextField::wrappingLabelWithString(&NSString::from_str(hint), mtm);
                hint.setFont(Some(&NSFont::systemFontOfSize(11.0)));
                hint.setTextColor(Some(&NSColor::secondaryLabelColor()));
                hint.setPreferredMaxLayoutWidth(360.0);
                let blank = NSGridCell::emptyContentView(mtm);
                cells.push(NSArray::from_slice(&[&*blank, &*hint as &NSView]));
            }
        }
        let grid = NSGridView::gridViewWithViews(&NSArray::from_retained_slice(&cells), mtm);
        grid.setRowSpacing(8.0);
        grid.setColumnSpacing(10.0);
        grid.setRowAlignment(NSGridRowAlignment::FirstBaseline);
        grid.columnAtIndex(0)
            .setXPlacement(NSGridCellPlacement::Trailing);
        grid.columnAtIndex(0).setWidth(130.0);

        let view = NSView::new(mtm);
        view.addSubview(&grid);
        grid.setTranslatesAutoresizingMaskIntoConstraints(false);
        let (top, bottom) = (grid.topAnchor(), grid.bottomAnchor());
        for constraint in [
            top.constraintEqualToAnchor_constant(&view.topAnchor(), 20.0),
            bottom.constraintLessThanOrEqualToAnchor_constant(&view.bottomAnchor(), -20.0),
            grid.leadingAnchor()
                .constraintEqualToAnchor_constant(&view.leadingAnchor(), 20.0),
            view.widthAnchor().constraintEqualToConstant(WIDTH),
        ] {
            constraint.setActive(true);
        }
        view
    }

    fn checkbox(&self, key: &str, on: bool) -> Retained<NSView> {
        let button = unsafe {
            NSButton::checkboxWithTitle_target_action(
                ns_string!("On"),
                Some(self),
                Some(sel!(toggled:)),
                self.mtm(),
            )
        };
        button.setIdentifier(Some(&NSString::from_str(key)));
        button.setState(if on {
            NSControlStateValueOn
        } else {
            NSControlStateValueOff
        });
        Retained::into_super(Retained::into_super(button))
    }

    fn choice(&self, key: &str, labels: &[&str], selected: Option<usize>) -> Retained<NSView> {
        let labels: Vec<_> = labels.iter().map(|l| NSString::from_str(l)).collect();
        let control = unsafe {
            NSSegmentedControl::segmentedControlWithLabels_trackingMode_target_action(
                &NSArray::from_retained_slice(&labels),
                NSSegmentSwitchTracking::SelectOne,
                Some(self),
                Some(sel!(chosen:)),
                self.mtm(),
            )
        };
        control.setIdentifier(Some(&NSString::from_str(key)));
        control.setSelectedSegment(selected.map_or(-1, |i| i as isize));
        Retained::into_super(Retained::into_super(control))
    }

    fn number(&self, key: &str, settings: &Settings) -> Retained<NSView> {
        let value = number(settings, key).to_string();
        let field = NSTextField::textFieldWithString(&NSString::from_str(&value), self.mtm());
        field.setIdentifier(Some(&NSString::from_str(key)));
        field.setAlignment(NSTextAlignment::Right);
        field
            .widthAnchor()
            .constraintEqualToConstant(70.0)
            .setActive(true);
        unsafe {
            field.setTarget(Some(self));
            field.setAction(Some(sel!(numberChanged:)));
        }
        // Also save when the user clicks elsewhere, not only on Return.
        if let Some(cell) = field.cell() {
            cell.setSendsActionOnEndEditing(true);
        }
        let unit = NUMBERS.iter().find(|n| n.0 == key).map_or("", |n| n.1);
        let unit = NSTextField::labelWithString(&NSString::from_str(unit), self.mtm());
        let views = NSArray::from_slice(&[&*field as &NSView, &unit]);
        Retained::into_super(NSStackView::stackViewWithViews(&views, self.mtm()))
    }

    fn button(&self, title: &str, action: objc2::runtime::Sel) -> Retained<NSView> {
        let button = unsafe {
            NSButton::buttonWithTitle_target_action(
                &NSString::from_str(title),
                Some(self),
                Some(action),
                self.mtm(),
            )
        };
        Retained::into_super(Retained::into_super(button))
    }

    fn excluded_list(&self, settings: &Settings) -> Retained<NSView> {
        let scroll = NSTextView::scrollableTextView(self.mtm());
        let text = scroll
            .documentView()
            .and_then(|v| v.downcast::<NSTextView>().ok())
            .expect("scrollableTextView holds a text view");
        text.setRichText(false);
        text.setFont(NSFont::userFixedPitchFontOfSize(12.0).as_deref());
        text.setString(&NSString::from_str(&settings.excluded_apps.join("\n")));
        text.setDelegate(Some(ProtocolObject::from_ref(self)));
        self.ivars().excluded.replace(Some(text));
        scroll.setBorderType(NSBorderType::BezelBorder);
        scroll
            .widthAnchor()
            .constraintEqualToConstant(360.0)
            .setActive(true);
        scroll
            .heightAnchor()
            .constraintEqualToConstant(130.0)
            .setActive(true);
        Retained::into_super(scroll)
    }
}
