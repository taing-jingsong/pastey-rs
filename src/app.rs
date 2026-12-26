//! Menu bar item and history window.

use std::cell::{Cell, OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, Message, define_class, msg_send, sel,
};
use objc2_app_kit::*;
use objc2_foundation::*;

use crate::clipboard::{Clipboard, Copied, Rules};
use crate::ocr;
use crate::prefs::Prefs;
use crate::preview::Preview;
use crate::row::{ClipCell, RowView, icon_button, rect, symbol};
use crate::settings::{self, Settings, is_dev};
use crate::store::{Clip, Filter, Kind, Store};
use crate::system::{self, Hotkey};

const PAGE: u32 = 200;
const POLL_SECONDS: f64 = 0.4;
const HOVER_SECONDS: f64 = 2.0;
const FOLLOW_SECONDS: f64 = 0.15;
/// Menu title and clip type.
const KINDS: [(&str, Option<&str>); 4] = [
    ("All Types", None),
    ("Text", Some("text")),
    ("Images", Some("image")),
    ("Files", Some("files")),
];
const FILTER_OFF: &str = "line.3.horizontal.decrease.circle";
const FILTER_ON: &str = "line.3.horizontal.decrease.circle.fill";
const TOP_BAR: f64 = 46.0;
/// Key codes of 1 to 9 on the main keyboard, whatever the layout prints on them.
const DIGIT_KEYS: [u16; 9] = [18, 19, 20, 21, 23, 22, 26, 28, 25];

define_class!(
    /// A window that takes key presses while the user's app stays the active one.
    /// Its delegate must be the [`App`].
    // SAFETY: NSPanel allows subclassing, and this type does not implement Drop.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[name = "PasteyPanel"]
    pub struct Panel;

    impl Panel {
        #[unsafe(method(cancelOperation:))]
        fn cancel_operation(&self, _sender: Option<&AnyObject>) {
            if let Some(app) = self.app() {
                app.escape();
            }
        }

        #[unsafe(method(performKeyEquivalent:))]
        fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
            let wanted = NSEventModifierFlags::DeviceIndependentFlagsMask;
            if event.modifierFlags() & wanted == NSEventModifierFlags::Command
                && let Some(row) = DIGIT_KEYS.iter().position(|k| *k == event.keyCode())
                && let Some(app) = self.app()
            {
                app.choose(row, false);
                true
            } else {
                unsafe { msg_send![super(self), performKeyEquivalent: event] }
            }
        }
    }
);

impl Panel {
    fn app(&self) -> Option<Retained<App>> {
        let delegate: Retained<AnyObject> = self.delegate()?.into();
        delegate.downcast().ok()
    }
}

/// A floating window with a see-through background, and the view to put its contents in.
pub fn make_panel(size: NSSize, mtm: MainThreadMarker) -> (Retained<Panel>, Retained<NSView>) {
    let frame = NSRect::new(NSPoint::ZERO, size);
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::FullSizeContentView
        | NSWindowStyleMask::NonactivatingPanel;
    let panel: Retained<Panel> = unsafe {
        msg_send![
            Panel::alloc(mtm),
            initWithContentRect: frame,
            styleMask: style,
            backing: NSBackingStoreType::Buffered,
            defer: false
        ]
    };
    panel.setTitleVisibility(NSWindowTitleVisibility::Hidden);
    panel.setTitlebarAppearsTransparent(true);
    panel.setLevel(NSFloatingWindowLevel);
    panel.setHidesOnDeactivate(false);
    panel.setCollectionBehavior(
        NSWindowCollectionBehavior::MoveToActiveSpace
            | NSWindowCollectionBehavior::FullScreenAuxiliary,
    );
    // SAFETY: we hold a reference, so closing must not release the window.
    unsafe { panel.setReleasedWhenClosed(false) };

    let effect = NSVisualEffectView::initWithFrame(NSVisualEffectView::alloc(mtm), frame);
    effect.setMaterial(NSVisualEffectMaterial::Popover);
    effect.setState(NSVisualEffectState::Active);
    panel.setContentView(Some(&effect));
    (panel, Retained::into_super(effect))
}

/// The part of the window's screen not covered by the menu bar or Dock.
pub fn screen_area(window: &NSWindow) -> NSRect {
    window
        .screen()
        .or_else(|| NSScreen::mainScreen(window.mtm()))
        .map_or(window.frame(), |s| s.visibleFrame())
}

struct Ui {
    panel: Retained<Panel>,
    search: Retained<NSSearchField>,
    table: Retained<NSTableView>,
    empty: Retained<NSTextField>,
    filter: Retained<NSButton>,
    preview: Preview,
}

pub struct Ivars {
    store: RefCell<Store>,
    clipboard: RefCell<Clipboard>,
    defaults: Retained<NSUserDefaults>,
    settings: RefCell<Settings>,
    /// Type and app to show. The query in it is unused: the search field has it.
    filter: RefCell<Filter>,
    /// Bundle IDs in the filter menu, by item tag.
    filter_apps: RefCell<Vec<String>>,
    /// Tells the image reader that there is a new image.
    new_image: OnceCell<Sender<()>>,
    /// The rows on screen: the first part of the history that matches the search.
    clips: RefCell<Vec<Clip>>,
    /// Whether the history has more matches than `clips`.
    more: Cell<bool>,
    hidden_at: Cell<Option<Instant>>,
    ui: OnceCell<Ui>,
    hotkey: OnceCell<Hotkey>,
    status: OnceCell<(Retained<NSStatusItem>, Retained<NSMenu>)>,
    prefs: RefCell<Option<Retained<Prefs>>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and App does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "PasteyApp"]
    #[ivars = Ivars]
    pub struct App;

    unsafe impl NSObjectProtocol for App {}

    unsafe impl NSApplicationDelegate for App {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            self.launch();
        }

        #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
        fn should_handle_reopen(&self, _app: &NSApplication, _visible: bool) -> bool {
            self.show();
            true
        }
    }

    unsafe impl NSTableViewDataSource for App {
        #[unsafe(method(numberOfRowsInTableView:))]
        fn number_of_rows(&self, _table: &NSTableView) -> isize {
            self.ivars().clips.borrow().len() as isize
        }
    }

    unsafe impl NSTableViewDelegate for App {
        #[unsafe(method_id(tableView:viewForTableColumn:row:))]
        fn view_for_row(
            &self,
            table: &NSTableView,
            _column: Option<&NSTableColumn>,
            row: isize,
        ) -> Option<Retained<NSView>> {
            self.make_cell(table, row as usize)
        }

        #[unsafe(method_id(tableView:rowViewForRow:))]
        fn row_view(&self, _table: &NSTableView, _row: isize) -> Option<Retained<NSTableRowView>> {
            Some(RowView::new(self.mtm()).into_super())
        }

        #[unsafe(method(tableViewSelectionDidChange:))]
        fn selection_did_change(&self, _notification: &NSNotification) {
            self.cancel(sel!(previewSelected));
            if self.ui().preview.shown().is_some() {
                self.schedule(sel!(previewSelected), FOLLOW_SECONDS);
            }
        }
    }

    unsafe impl NSControlTextEditingDelegate for App {
        #[unsafe(method(controlTextDidChange:))]
        fn search_changed(&self, _notification: &NSNotification) {
            self.load(PAGE, None);
        }

        /// Keys arrive here only after an input method (Khmer, Japanese…) is done with them.
        #[unsafe(method(control:textView:doCommandBySelector:))]
        fn search_command(&self, _control: &NSControl, _text: &NSTextView, command: Sel) -> bool {
            self.run_command(command)
        }
    }

    unsafe impl NSTextFieldDelegate for App {}
    unsafe impl NSSearchFieldDelegate for App {}

    unsafe impl NSWindowDelegate for App {
        #[unsafe(method(windowDidResignKey:))]
        fn did_resign_key(&self, _notification: &NSNotification) {
            // Later: the history and preview windows may be handing the focus to each other.
            self.schedule(sel!(hideIfUnfocused), 0.0);
        }

        #[unsafe(method(windowDidEndLiveResize:))]
        fn did_end_resize(&self, _notification: &NSNotification) {
            let (ivars, size) = (self.ivars(), self.ui().panel.frame().size);
            settings::set_number(&ivars.defaults, settings::WIDTH, size.width as u32);
            settings::set_number(&ivars.defaults, settings::HEIGHT, size.height as u32);
            ivars.settings.borrow_mut().size = (size.width, size.height);
            if self.ui().preview.shown().is_some() {
                self.preview_selected();
            }
        }
    }

    impl App {
        #[unsafe(method(poll:))]
        fn poll_timer(&self, _timer: &NSTimer) {
            self.poll();
        }

        #[unsafe(method(loadMore))]
        fn load_more(&self) {
            let loaded = self.ivars().clips.borrow().len() as u32;
            let more = self.ivars().store.borrow().list(&self.filter(), PAGE, loaded);
            let Some(more) = report(more) else { return };
            self.ivars().more.set(more.len() == PAGE as usize);
            self.ivars().clips.borrow_mut().extend(more);
            self.ui().table.noteNumberOfRowsChanged();
        }

        #[unsafe(method(hideIfUnfocused))]
        fn hide_if_unfocused(&self) {
            let ui = self.ui();
            if !ui.panel.isKeyWindow() && !ui.preview.panel.isKeyWindow() {
                self.hide();
            }
        }

        #[unsafe(method(pressPaste))]
        fn press_paste(&self) {
            // With Preferences in front there is no other app to paste into.
            if !NSApplication::sharedApplication(self.mtm()).isActive() {
                system::press_paste();
            }
        }

        #[unsafe(method(previewSelected))]
        fn preview_selected_later(&self) {
            if self.is_visible() {
                self.preview_selected();
            }
        }

        // Mouse over the list: the tracking area reports to us directly.
        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let table = &self.ui().table;
            let row = table.rowAtPoint(table.convertPoint_fromView(event.locationInWindow(), None));
            if row >= 0 && row != table.selectedRow() {
                table.selectRowIndexes_byExtendingSelection(
                    &NSIndexSet::indexSetWithIndex(row as usize),
                    false,
                );
                if self.ui().preview.shown().is_none() {
                    self.schedule(sel!(previewSelected), HOVER_SECONDS);
                }
            }
        }

        #[unsafe(method(mouseEntered:))]
        fn mouse_entered(&self, _event: &NSEvent) {}

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.cancel(sel!(previewSelected));
        }

        #[unsafe(method(rowClicked:))]
        fn row_clicked(&self, _sender: Option<&AnyObject>) {
            if let Ok(row) = usize::try_from(self.ui().table.clickedRow()) {
                self.choose(row, self.shift_is_down());
            }
        }

        #[unsafe(method(copyPlain:))]
        fn copy_plain(&self, _sender: Option<&AnyObject>) {
            if let Ok(row) = usize::try_from(self.ui().table.clickedRow()) {
                self.choose(row, true);
            }
        }

        #[unsafe(method(openFilters:))]
        fn open_filters(&self, sender: &NSButton) {
            let menu = self.filter_menu();
            let below = NSPoint::new(0.0, sender.bounds().size.height + 4.0);
            menu.popUpMenuPositioningItem_atLocation_inView(None, below, Some(sender));
        }

        #[unsafe(method(filterKind:))]
        fn filter_kind(&self, item: &NSMenuItem) {
            let kind = KINDS.get(item.tag() as usize).and_then(|k| k.1);
            self.set_filter(Filter { kind, ..self.filter() });
        }

        /// Tag 0 is "All Apps".
        #[unsafe(method(filterApp:))]
        fn filter_app(&self, item: &NSMenuItem) {
            let index = (item.tag() as usize).checked_sub(1);
            let app = index.and_then(|i| self.ivars().filter_apps.borrow().get(i).cloned());
            self.set_filter(Filter { app, ..self.filter() });
        }

        #[unsafe(method(pinRow:))]
        fn pin_row(&self, sender: &AnyObject) {
            if let Some(clip) = self.clip_of(sender) {
                self.toggle_pin(clip.id);
            }
        }

        #[unsafe(method(previewRow:))]
        fn preview_row(&self, sender: &AnyObject) {
            let Some(clip) = self.clip_of(sender) else { return };
            if self.ui().preview.shown() == Some(clip.id) {
                self.ui().preview.hide();
            } else {
                self.preview(&clip);
            }
        }

        #[unsafe(method(deleteRow:))]
        fn delete_row(&self, sender: &AnyObject) {
            let Some(clip) = self.clip_of(sender) else { return };
            if self.ui().preview.shown() == Some(clip.id) {
                self.ui().preview.hide();
            }
            report(self.ivars().store.borrow().delete(clip.id));
            self.reload();
        }

        #[unsafe(method(pinPreview:))]
        fn pin_preview(&self, _sender: Option<&AnyObject>) {
            if let Some(id) = self.ui().preview.shown() {
                self.toggle_pin(id);
                self.preview_selected();
            }
        }

        #[unsafe(method(copyPreview:))]
        fn copy_preview(&self, _sender: Option<&AnyObject>) {
            let shown = self.ui().preview.shown();
            let row = self.ivars().clips.borrow().iter().position(|c| Some(c.id) == shown);
            if let Some(row) = row {
                self.choose(row, self.shift_is_down());
            }
        }

        #[unsafe(method(closePreview:))]
        fn close_preview(&self, _sender: Option<&AnyObject>) {
            self.leave_preview();
        }

        #[unsafe(method(statusClicked:))]
        fn status_clicked(&self, _sender: Option<&AnyObject>) {
            let event = NSApplication::sharedApplication(self.mtm()).currentEvent();
            let wants_menu = event.is_some_and(|e| {
                e.r#type() == NSEventType::RightMouseUp
                    || e.modifierFlags().contains(NSEventModifierFlags::Control)
            });
            if !wants_menu {
                self.toggle();
            } else if let Some((item, menu)) = self.ivars().status.get()
                && let Some(button) = item.button(self.mtm())
            {
                // With a menu set, a click opens it; without one, a click reaches this method.
                item.setMenu(Some(menu));
                unsafe { button.performClick(None) };
                item.setMenu(None);
            }
        }

        #[unsafe(method(toggleHistory:))]
        fn toggle_history(&self, _sender: Option<&AnyObject>) {
            self.toggle();
        }

        #[unsafe(method(openPreferences:))]
        fn open_preferences(&self, _sender: Option<&AnyObject>) {
            self.hide();
            // Always new, so that it shows the current values.
            let prefs = Prefs::new(self, self.mtm());
            prefs.open();
            self.ivars().prefs.replace(Some(prefs));
        }

        #[unsafe(method(exportHistory:))]
        fn export_history(&self, _sender: Option<&AnyObject>) {
            self.ask_to_export();
        }

        #[unsafe(method(importHistory:))]
        fn import_history(&self, _sender: Option<&AnyObject>) {
            self.ask_to_import();
        }

        #[unsafe(method(clearHistory:))]
        fn clear_history(&self, _sender: Option<&AnyObject>) {
            self.ask_to_clear();
        }
    }
);

impl App {
    pub fn new(
        store: Store,
        pasteboard: Retained<NSPasteboard>,
        defaults: Retained<NSUserDefaults>,
        mtm: MainThreadMarker,
    ) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            store: RefCell::new(store),
            clipboard: RefCell::new(Clipboard::new(pasteboard)),
            settings: RefCell::new(Settings::load(&defaults)),
            defaults,
            filter: RefCell::default(),
            filter_apps: RefCell::default(),
            new_image: OnceCell::new(),
            clips: RefCell::default(),
            more: Cell::new(false),
            hidden_at: Cell::new(None),
            ui: OnceCell::new(),
            hotkey: OnceCell::new(),
            status: OnceCell::new(),
            prefs: RefCell::new(None),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), init] };
        let ui = this.build();
        let _ = this.ivars().ui.set(ui);
        this.apply_look();
        this
    }

    fn ui(&self) -> &Ui {
        self.ivars().ui.get().expect("built in new")
    }

    pub fn defaults(&self) -> &NSUserDefaults {
        &self.ivars().defaults
    }

    pub fn settings(&self) -> Settings {
        self.ivars().settings.borrow().clone()
    }

    /// The history window, for tests.
    pub fn window(&self) -> &NSWindow {
        &self.ui().panel
    }

    /// Width of the list's cells, for tests.
    pub fn first_row_width(&self) -> f64 {
        self.ui().table.frameOfCellAtColumn_row(0, 0).size.width
    }

    /// The preview window, for tests.
    pub fn preview_window(&self) -> &NSWindow {
        &self.ui().preview.panel
    }

    fn launch(&self) {
        self.make_main_menu();
        self.make_status_item();

        let app = self.retain();
        let hotkey = Hotkey::new(Box::new(move || app.toggle()));
        if !hotkey.register(self.settings().shortcut) {
            self.alert_shortcut();
        }
        let _ = self.ivars().hotkey.set(hotkey);

        self.prune();
        let dir = self.ivars().store.borrow().dir().to_owned();
        let _ = self.ivars().new_image.set(ocr::start(dir));
        // SAFETY: `poll:` takes the timer as its only argument.
        let timer = unsafe {
            NSTimer::timerWithTimeInterval_target_selector_userInfo_repeats(
                POLL_SECONDS,
                self,
                sel!(poll:),
                None,
                true,
            )
        };
        timer.setTolerance(POLL_SECONDS / 4.0);
        // Common modes: keeps running while a menu is open or a window is resized.
        unsafe { NSRunLoop::mainRunLoop().addTimer_forMode(&timer, NSRunLoopCommonModes) };
    }

    fn build(&self) -> Ui {
        let mtm = self.mtm();
        let (width, height) = self.settings().size;
        let (panel, content) = make_panel(NSSize::new(width, height), mtm);
        panel.setStyleMask(panel.styleMask() | NSWindowStyleMask::Resizable);
        panel.setMinSize(NSSize::new(320.0, 360.0));
        panel.setMaxSize(NSSize::new(900.0, 1200.0));
        for button in [
            NSWindowButton::CloseButton,
            NSWindowButton::MiniaturizeButton,
            NSWindowButton::ZoomButton,
        ] {
            if let Some(button) = panel.standardWindowButton(button) {
                button.setHidden(true);
            }
        }
        panel.setDelegate(Some(ProtocolObject::from_ref(self)));

        use NSAutoresizingMaskOptions as Resize;
        let top = height - TOP_BAR;
        let search = NSSearchField::new(mtm);
        search.setFrame(rect(12.0, top + 9.0, width - 24.0 - 96.0, 28.0));
        search.setAutoresizingMask(Resize::ViewWidthSizable | Resize::ViewMinYMargin);
        search.setPlaceholderString(Some(ns_string!("Search clipboard…")));
        search.setFocusRingType(NSFocusRingType::None);
        unsafe { search.setDelegate(Some(ProtocolObject::from_ref(self))) };
        content.addSubview(&search);
        let button = |x: f64, symbol: &str, label: &str, action: Sel| {
            let button = icon_button(symbol, label, self, action, mtm);
            button.setFrame(rect(x, top + 10.0, 26.0, 26.0));
            button.setAutoresizingMask(Resize::ViewMinXMargin | Resize::ViewMinYMargin);
            content.addSubview(&button);
            button
        };
        let filter = button(
            width - 102.0,
            FILTER_OFF,
            "Filter by type or app",
            sel!(openFilters:),
        );
        button(width - 70.0, "trash", "Clear history", sel!(clearHistory:));
        button(
            width - 38.0,
            "gearshape",
            "Preferences",
            sel!(openPreferences:),
        );

        let table = NSTableView::new(mtm);
        let column =
            NSTableColumn::initWithIdentifier(NSTableColumn::alloc(mtm), ns_string!("clip"));
        table.addTableColumn(&column);
        table.setHeaderView(None);
        table.setStyle(NSTableViewStyle::Inset);
        table.setBackgroundColor(&NSColor::clearColor());
        table.setColumnAutoresizingStyle(
            NSTableViewColumnAutoresizingStyle::LastColumnOnlyAutoresizingStyle,
        );
        // The search field keeps the focus, so typing always searches.
        table.setRefusesFirstResponder(true);
        unsafe {
            table.setMenu(Some(&self.row_menu()));
            table.setDataSource(Some(ProtocolObject::from_ref(self)));
            table.setDelegate(Some(ProtocolObject::from_ref(self)));
            table.setTarget(Some(self));
            table.setAction(Some(sel!(rowClicked:)));
            let area = NSTrackingArea::initWithRect_options_owner_userInfo(
                NSTrackingArea::alloc(),
                NSRect::ZERO,
                NSTrackingAreaOptions::MouseMoved
                    | NSTrackingAreaOptions::MouseEnteredAndExited
                    | NSTrackingAreaOptions::ActiveAlways
                    | NSTrackingAreaOptions::InVisibleRect,
                Some(self),
                None,
            );
            table.addTrackingArea(&area);
        }

        let scroll = NSScrollView::new(mtm);
        scroll.setFrame(rect(0.0, 0.0, width, top));
        scroll.setAutoresizingMask(Resize::ViewWidthSizable | Resize::ViewHeightSizable);
        scroll.setAutomaticallyAdjustsContentInsets(false);
        scroll.setDrawsBackground(false);
        scroll.setHasVerticalScroller(true);
        scroll.setDocumentView(Some(&table));
        table.sizeLastColumnToFit();
        content.addSubview(&scroll);

        let empty = NSTextField::wrappingLabelWithString(&NSString::new(), mtm);
        empty.setFrame(rect(30.0, height / 2.0 - 40.0, width - 60.0, 60.0));
        empty.setAutoresizingMask(
            Resize::ViewWidthSizable | Resize::ViewMinYMargin | Resize::ViewMaxYMargin,
        );
        empty.setAlignment(NSTextAlignment::Center);
        empty.setTextColor(Some(&NSColor::secondaryLabelColor()));
        empty.setSelectable(false);
        content.addSubview(&empty);

        let preview = Preview::new(self, mtm);
        preview
            .panel
            .setDelegate(Some(ProtocolObject::from_ref(self)));
        Ui {
            panel,
            search,
            table,
            empty,
            filter,
            preview,
        }
    }

    fn row_menu(&self) -> Retained<NSMenu> {
        self.menu(&[
            Some(("Copy", sel!(rowClicked:), "")),
            Some(("Copy as Plain Text", sel!(copyPlain:), "")),
            Some(("Show or Hide Preview", sel!(previewRow:), "")),
            Some(("Pin or Unpin", sel!(pinRow:), "")),
            None,
            Some(("Delete", sel!(deleteRow:), "")),
        ])
    }

    /// `None` is a separator. The items call `self`.
    fn menu(&self, items: &[Option<(&str, Sel, &str)>]) -> Retained<NSMenu> {
        let menu = NSMenu::new(self.mtm());
        for item in items {
            let Some((title, action, key)) = item else {
                menu.addItem(&NSMenuItem::separatorItem(self.mtm()));
                continue;
            };
            let (title, key) = (NSString::from_str(title), NSString::from_str(key));
            // SAFETY: every action passed here takes one sender argument.
            unsafe {
                let item = menu.addItemWithTitle_action_keyEquivalent(&title, Some(*action), &key);
                if self.respondsToSelector(*action) {
                    item.setTarget(Some(self));
                }
            }
        }
        menu
    }

    /// Never visible for a menu bar app, but its shortcuts work, including those for editing text.
    fn make_main_menu(&self) {
        let main = NSMenu::new(self.mtm());
        let app = [
            Some(("Preferences…", sel!(openPreferences:), ",")),
            Some(("Close Window", sel!(performClose:), "w")),
            Some(("Quit Pastey", sel!(terminate:), "q")),
        ];
        let edit = [
            Some(("Undo", Sel::register(c"undo:"), "z")),
            Some(("Redo", Sel::register(c"redo:"), "Z")),
            Some(("Cut", sel!(cut:), "x")),
            Some(("Copy", sel!(copy:), "c")),
            Some(("Paste", sel!(paste:), "v")),
            Some(("Select All", sel!(selectAll:), "a")),
        ];
        for (title, items) in [("Pastey", &app[..]), ("Edit", &edit[..])] {
            let submenu = self.menu(items);
            submenu.setTitle(&NSString::from_str(title));
            let item = NSMenuItem::new(self.mtm());
            item.setSubmenu(Some(&submenu));
            main.addItem(&item);
        }
        NSApplication::sharedApplication(self.mtm()).setMainMenu(Some(&main));
    }

    fn make_status_item(&self) {
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSSquareStatusItemLength);
        if let Some(button) = item.button(self.mtm()) {
            let png = NSData::with_bytes(include_bytes!("../assets/StatusBarIcon@2x.png"));
            let icon = NSImage::initWithData(NSImage::alloc(), &png).expect("bundled PNG is valid");
            icon.setSize(NSSize::new(18.0, 18.0));
            icon.setTemplate(true);
            button.setImage(Some(&icon));
            let name = if is_dev() { "Pastey Dev" } else { "Pastey" };
            button.setToolTip(Some(&NSString::from_str(name)));
            unsafe {
                button.setTarget(Some(self));
                button.setAction(Some(sel!(statusClicked:)));
            }
            button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
        }
        let menu = self.menu(&[
            Some(("Show or Hide History", sel!(toggleHistory:), "")),
            None,
            Some(("Preferences…", sel!(openPreferences:), ",")),
            None,
            Some(("Export History…", sel!(exportHistory:), "")),
            Some(("Import History…", sel!(importHistory:), "")),
            None,
            Some(("Quit Pastey", sel!(terminate:), "q")),
        ]);
        let _ = self.ivars().status.set((item, menu));
    }

    // MARK: history

    pub fn poll(&self) {
        let ivars = self.ivars();
        let rules = {
            let settings = ivars.settings.borrow();
            Rules {
                capture_images: settings.capture_images,
                max_image_bytes: (settings.max_image_mb as usize) << 20,
                excluded_apps: settings.excluded_apps.clone(),
            }
        };
        let front = NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .and_then(|a| a.bundleIdentifier())
            .map(|id| id.to_string());
        let Some(copied) = ivars.clipboard.borrow_mut().poll(&rules, front.as_deref()) else {
            return;
        };
        let saved = ivars
            .store
            .borrow_mut()
            .add(&copied, front.as_deref(), now());
        if report(saved).is_some() {
            if let (Copied::Image { .. }, Some(reader)) = (&copied, ivars.new_image.get()) {
                let _ = reader.send(());
            }
            self.prune();
            if self.is_visible() {
                self.reload();
            }
        }
    }

    fn prune(&self) {
        let settings = self.settings();
        let oldest = now() - i64::from(settings.max_age_days) * 24 * 60 * 60 * 1000;
        report(
            self.ivars()
                .store
                .borrow()
                .prune(settings.max_items, oldest),
        );
    }

    fn filter(&self) -> Filter {
        Filter {
            query: self.ui().search.stringValue().to_string(),
            ..self.ivars().filter.borrow().clone()
        }
    }

    /// Shows only the clips of a type or app. The query in `filter` is ignored.
    pub fn set_filter(&self, filter: Filter) {
        let (name, tint) = if filter.kind.is_none() && filter.app.is_none() {
            (FILTER_OFF, None)
        } else {
            (FILTER_ON, Some(NSColor::controlAccentColor()))
        };
        let button = &self.ui().filter;
        button.setImage(Some(&symbol(name, "Filter by type or app")));
        button.setContentTintColor(tint.as_deref());
        self.ivars().filter.replace(filter);
        self.load(PAGE, None);
    }

    fn filter_menu(&self) -> Retained<NSMenu> {
        let filter = self.filter();
        let apps = report(self.ivars().store.borrow().apps()).unwrap_or_default();
        let menu = NSMenu::new(self.mtm());
        let add = |title: &str, action: Sel, tag: usize, on: bool| {
            // SAFETY: both filter actions take the menu item as their only argument.
            unsafe {
                let title = NSString::from_str(title);
                let item = menu.addItemWithTitle_action_keyEquivalent(
                    &title,
                    Some(action),
                    ns_string!(""),
                );
                item.setTarget(Some(self));
                item.setTag(tag as isize);
                item.setState(if on {
                    NSControlStateValueOn
                } else {
                    NSControlStateValueOff
                });
            }
        };
        for (i, (title, kind)) in KINDS.iter().enumerate() {
            add(title, sel!(filterKind:), i, filter.kind == *kind);
        }
        menu.addItem(&NSMenuItem::separatorItem(self.mtm()));
        add("All Apps", sel!(filterApp:), 0, filter.app.is_none());
        for (i, app) in apps.iter().enumerate() {
            add(
                &app_name(app),
                sel!(filterApp:),
                i + 1,
                filter.app.as_ref() == Some(app),
            );
        }
        self.ivars().filter_apps.replace(apps);
        menu
    }

    pub fn search(&self, query: &str) {
        self.ui().search.setStringValue(&NSString::from_str(query));
        self.load(PAGE, None);
    }

    /// Reads the first `limit` matches and selects the clip `keep`, or else the first one.
    fn load(&self, limit: u32, keep: Option<i64>) {
        let (ivars, ui) = (self.ivars(), self.ui());
        let clips = ivars.store.borrow().list(&self.filter(), limit, 0);
        let Some(clips) = report(clips) else { return };
        let row = clips.iter().position(|c| Some(c.id) == keep).unwrap_or(0);
        ui.empty.setHidden(!clips.is_empty());
        if clips.is_empty() {
            ui.empty
                .setStringValue(if ivars.clipboard.borrow().access_denied() {
                    ns_string!(
                        "Pastey may not read the clipboard. Allow it in System Settings, \
                     under Privacy & Security, Paste from Other Apps."
                    )
                } else if self.filter() == Filter::default() {
                    ns_string!("Clipboard history is empty")
                } else {
                    ns_string!("No matching clipboard history")
                });
        }
        ivars.more.set(clips.len() == limit as usize);
        // No borrow may be alive below: the table calls back into us.
        ivars.clips.replace(clips);
        ui.table.reloadData();
        self.select(row);
    }

    /// Reads the same rows again after a change, keeping the selected clip.
    pub fn reload(&self) {
        let selected = self.selected_clip();
        let row = self.selected_row();
        let loaded = self.ivars().clips.borrow().len() as u32;
        self.load(loaded.max(PAGE), selected.as_ref().map(|c| c.id));
        // The selected clip was deleted: stay at its place in the list.
        if let (Some(old), Some(row)) = (selected, row)
            && self.selected_clip().is_none_or(|c| c.id != old.id)
        {
            self.select(row);
        }
    }

    fn select(&self, row: usize) {
        let count = self.ivars().clips.borrow().len();
        if count > 0 {
            let (row, table) = (row.min(count - 1), &self.ui().table);
            table.selectRowIndexes_byExtendingSelection(&NSIndexSet::indexSetWithIndex(row), false);
            table.scrollRowToVisible(row as isize);
        }
    }

    pub fn move_selection(&self, by: isize) {
        self.select(
            self.selected_row()
                .map_or(0, |row| row.saturating_add_signed(by)),
        );
    }

    pub fn selected_row(&self) -> Option<usize> {
        usize::try_from(self.ui().table.selectedRow()).ok()
    }

    pub fn selected_clip(&self) -> Option<Clip> {
        self.ivars()
            .clips
            .borrow()
            .get(self.selected_row()?)
            .cloned()
    }

    /// The clip whose row holds the button `sender`, or that was right-clicked.
    fn clip_of(&self, sender: &AnyObject) -> Option<Clip> {
        let table = &self.ui().table;
        let row = match sender.downcast_ref::<NSView>() {
            Some(view) => table.rowForView(view),
            None => table.clickedRow(),
        };
        self.ivars()
            .clips
            .borrow()
            .get(usize::try_from(row).ok()?)
            .cloned()
    }

    fn toggle_pin(&self, id: i64) {
        report(self.ivars().store.borrow().toggle_pin(id));
        self.reload();
    }

    /// Copies the clip in `row`, closes the window and pastes if that is turned on.
    /// `plain` drops formatting, and gives the paths of files or the words in an image.
    pub fn choose(&self, row: usize, plain: bool) {
        let ivars = self.ivars();
        let Some(clip) = ivars.clips.borrow().get(row).cloned() else {
            return;
        };
        let written = match &clip.kind {
            Kind::Image(path) if !plain => {
                let result = ivars.clipboard.borrow_mut().write_image(path);
                report(result.map_err(Into::into)).unwrap_or(false)
            }
            Kind::Files if !plain => ivars
                .clipboard
                .borrow_mut()
                .write_files(self.full_text(&clip).lines()),
            Kind::Text if !plain => {
                let formats = report(ivars.store.borrow().formats(clip.id)).unwrap_or_default();
                ivars
                    .clipboard
                    .borrow_mut()
                    .write_text(&self.full_text(&clip), &formats)
            }
            _ => {
                let text = report(ivars.store.borrow().text(clip.id))
                    .flatten()
                    .unwrap_or_default();
                !text.is_empty() && ivars.clipboard.borrow_mut().write_text(&text, &[])
            }
        };
        if !written {
            // The window stays open, so it is clear that nothing was copied.
            NSBeep();
            return;
        }
        self.hide();
        let settings = self.settings();
        if settings.auto_paste && system::can_paste() {
            // The window server needs a moment to give the focus back to the other app.
            self.schedule(
                sel!(pressPaste),
                f64::from(settings.auto_paste_delay_ms) / 1000.0,
            );
        }
    }

    fn shift_is_down(&self) -> bool {
        NSApplication::sharedApplication(self.mtm())
            .currentEvent()
            .is_some_and(|e| e.modifierFlags().contains(NSEventModifierFlags::Shift))
    }

    /// Saves the whole history to a file.
    pub fn export(&self, file: &Path) -> crate::store::Result<()> {
        self.ivars().store.borrow().export(file)
    }

    /// Adds the clips of an exported file. Returns how many are new, within the limits set in
    /// Preferences.
    pub fn import(&self, file: &Path) -> crate::store::Result<u32> {
        let before = self.ivars().store.borrow().count()?;
        self.ivars().store.borrow_mut().import(file)?;
        self.prune();
        if let Some(reader) = self.ivars().new_image.get() {
            let _ = reader.send(());
        }
        Ok(self.ivars().store.borrow().count()?.saturating_sub(before))
    }

    fn full_text(&self, clip: &Clip) -> String {
        let text = report(self.ivars().store.borrow().text(clip.id)).flatten();
        text.unwrap_or_else(|| clip.preview.clone())
    }

    fn preview(&self, clip: &Clip) {
        self.ui()
            .preview
            .show(clip, now(), &self.ui().panel, || self.full_text(clip));
    }

    pub fn preview_selected(&self) {
        if let Some(clip) = self.selected_clip() {
            self.preview(&clip);
        }
    }

    pub fn clear(&self, include_pinned: bool) {
        report(self.ivars().store.borrow().clear(include_pinned));
        self.reload();
    }

    pub fn ask_to_clear(&self) {
        self.hide();
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(ns_string!("Clear clipboard history?"));
        alert.setInformativeText(ns_string!(
            "This cannot be undone. Pinned clips are kept unless you choose Clear All."
        ));
        alert.addButtonWithTitle(ns_string!("Clear Unpinned"));
        alert.addButtonWithTitle(ns_string!("Cancel"));
        alert
            .addButtonWithTitle(ns_string!("Clear All"))
            .setHasDestructiveAction(true);
        let answer = self.run_alert(&alert);
        if answer == NSAlertFirstButtonReturn {
            self.clear(false);
        } else if answer == NSAlertThirdButtonReturn {
            self.clear(true);
        }
    }

    fn make_cell(&self, table: &NSTableView, row: usize) -> Option<Retained<NSView>> {
        let ivars = self.ivars();
        let clips = ivars.clips.borrow();
        let clip = clips.get(row)?;
        if ivars.more.get() && row + 20 > clips.len() {
            self.schedule(sel!(loadMore), 0.0);
        }
        let id = ns_string!("clip");
        let cell = unsafe { table.makeViewWithIdentifier_owner(id, None) }
            .and_then(|v| v.downcast::<ClipCell>().ok())
            .unwrap_or_else(|| {
                let cell = ClipCell::new(self, self.mtm());
                cell.setIdentifier(Some(id));
                cell
            });
        cell.show(clip, row, ivars.settings.borrow().preview_lines, now());
        Some(cell.into_super().into_super())
    }

    /// Handles a key of the search field. False leaves it to the field.
    fn run_command(&self, command: Sel) -> bool {
        if command == sel!(moveDown:) {
            self.move_selection(1);
        } else if command == sel!(moveUp:) {
            self.move_selection(-1);
        } else if command == sel!(insertNewline:) {
            if let Some(row) = self.selected_row() {
                self.choose(row, self.shift_is_down());
            }
        } else if command == sel!(cancelOperation:) {
            self.escape();
        } else {
            return false;
        }
        true
    }

    fn leave_preview(&self) {
        self.ui().preview.hide();
        self.ui().panel.makeKeyWindow();
    }

    // MARK: windows

    pub fn is_visible(&self) -> bool {
        self.ui().panel.isVisible()
    }

    pub fn toggle(&self) {
        // Clicking the menu bar icon already hid the window by taking its focus.
        let just_hidden = self
            .ivars()
            .hidden_at
            .get()
            .is_some_and(|t| t.elapsed() < Duration::from_millis(250));
        if self.is_visible() {
            self.hide();
        } else if !just_hidden {
            self.show();
        }
    }

    pub fn show(&self) {
        let ui = self.ui();
        let app = NSApplication::sharedApplication(self.mtm());
        if app.isHidden() {
            app.unhideWithoutActivation();
        }
        ui.search.setStringValue(ns_string!(""));
        self.set_filter(Filter::default());
        ui.panel.setFrame_display(self.place(), true);
        ui.panel.makeKeyAndOrderFront(None);
        ui.panel.makeFirstResponder(Some(&ui.search));
    }

    pub fn hide(&self) {
        if self.is_visible() {
            self.cancel(sel!(previewSelected));
            self.ui().preview.hide();
            self.ui().panel.orderOut(None);
            self.ivars().hidden_at.set(Some(Instant::now()));
        }
    }

    fn escape(&self) {
        if self.ui().preview.shown().is_some() {
            self.leave_preview();
        } else {
            self.hide();
        }
    }

    /// Where to open: under the menu bar icon, or around the mouse pointer.
    fn place(&self) -> NSRect {
        let settings = self.settings();
        let icon = (!settings.at_mouse)
            .then(|| self.ivars().status.get()?.0.button(self.mtm())?.window())
            .flatten()
            .map(|w| w.frame());
        let mouse = NSEvent::mouseLocation();
        let (x, y) = match icon {
            Some(icon) => (icon.origin.x + icon.size.width / 2.0, icon.origin.y - 4.0),
            None => (mouse.x, mouse.y + 20.0),
        };
        let screens = NSScreen::screens(self.mtm());
        let screen = screens
            .iter()
            .find(|s| contains(s.frame(), x, y))
            .or_else(|| NSScreen::mainScreen(self.mtm()))
            .map_or(rect(0.0, 0.0, 1280.0, 800.0), |s| s.visibleFrame());
        fit(x, y, settings.size, screen)
    }

    /// Shows an alert in front of everything, then gives the focus back.
    fn run_alert(&self, alert: &NSAlert) -> NSModalResponse {
        self.come_to_front();
        let answer = alert.runModal();
        self.give_focus_back();
        answer
    }

    fn come_to_front(&self) {
        self.hide();
        #[allow(deprecated)] // its replacement needs macOS 14
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
    }

    fn tell(&self, title: &str, details: &str) {
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str(title));
        alert.setInformativeText(&NSString::from_str(details));
        self.run_alert(&alert);
    }

    pub fn ask_to_export(&self) {
        self.come_to_front();
        let panel = NSSavePanel::savePanel(self.mtm());
        panel.setNameFieldStringValue(ns_string!("Clipboard History.pastey"));
        panel.setMessage(Some(ns_string!(
            "The file is not encrypted and holds everything you copied."
        )));
        let file = if panel.runModal() == NSModalResponseOK {
            panel.URL()
        } else {
            None
        };
        self.give_focus_back();
        if let Some(path) = file.and_then(|url| url.path())
            && let Err(error) = self.export(Path::new(&path.to_string()))
        {
            self.tell("Could not export the history", &error.to_string());
        }
    }

    pub fn ask_to_import(&self) {
        self.come_to_front();
        let panel = NSOpenPanel::openPanel(self.mtm());
        panel.setMessage(Some(ns_string!("Choose a file exported by Pastey.")));
        let file = if panel.runModal() == NSModalResponseOK {
            panel.URL()
        } else {
            None
        };
        self.give_focus_back();
        let Some(path) = file.and_then(|url| url.path()) else {
            return;
        };
        match self.import(Path::new(&path.to_string())) {
            Ok(added) => self.tell(
                &format!("{added} clips added"),
                "Clips you already had, or beyond the limits in Preferences, are left out.",
            ),
            Err(error) => self.tell("Could not import the file", &error.to_string()),
        }
    }

    /// Lets the previous app become active again, unless Preferences is open.
    pub fn give_focus_back(&self) {
        if !self
            .ivars()
            .prefs
            .borrow()
            .as_ref()
            .is_some_and(|p| p.is_open())
        {
            NSApplication::sharedApplication(self.mtm()).hide(None);
        }
    }

    // MARK: preferences

    /// Applies preferences that were just written to `defaults`.
    pub fn settings_changed(&self) {
        let new = Settings::load(self.defaults());
        let old = self.ivars().settings.replace(new.clone());
        self.apply_look();
        if new.shortcut != old.shortcut
            && self
                .ivars()
                .hotkey
                .get()
                .is_some_and(|h| !h.register(new.shortcut))
        {
            self.alert_shortcut();
        }
    }

    fn apply_look(&self) {
        let settings = self.settings();
        let name = match settings.theme.as_str() {
            "light" => Some(unsafe { NSAppearanceNameAqua }),
            "dark" => Some(unsafe { NSAppearanceNameDarkAqua }),
            _ => None,
        };
        let appearance = name.and_then(NSAppearance::appearanceNamed);
        NSApplication::sharedApplication(self.mtm()).setAppearance(appearance.as_deref());
        self.ui()
            .table
            .setRowHeight(18.0 + 16.0 * f64::from(settings.preview_lines));
    }

    fn alert_shortcut(&self) {
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(ns_string!("The shortcut is not available"));
        alert.setInformativeText(ns_string!(
            "Another app may be using it. Choose a different one in Preferences, under Shortcuts."
        ));
        self.run_alert(&alert);
    }

    // MARK: delayed calls

    fn schedule(&self, action: Sel, seconds: f64) {
        self.cancel(action);
        // SAFETY: every action passed here takes no argument.
        unsafe { self.performSelector_withObject_afterDelay(action, None, seconds) };
    }

    fn cancel(&self, action: Sel) {
        // SAFETY: only removes calls made by `schedule`.
        unsafe {
            NSObject::cancelPreviousPerformRequestsWithTarget_selector_object(self, action, None);
        }
    }
}

/// The name of an installed app, or else its bundle ID.
pub fn app_name(bundle_id: &str) -> String {
    NSWorkspace::sharedWorkspace()
        .URLForApplicationWithBundleIdentifier(&NSString::from_str(bundle_id))
        .and_then(|url| url.URLByDeletingPathExtension()?.lastPathComponent())
        .map_or_else(|| bundle_id.to_owned(), |name| name.to_string())
}

fn contains(r: NSRect, x: f64, y: f64) -> bool {
    (r.origin.x..=r.max().x).contains(&x) && (r.origin.y..=r.max().y).contains(&y)
}

/// A window whose top centre is at (x, y), moved to stay inside `screen`.
fn fit(x: f64, y: f64, (width, height): (f64, f64), screen: NSRect) -> NSRect {
    const MARGIN: f64 = 8.0;
    let (min, max) = (screen.origin, screen.max());
    let left = (x - width / 2.0)
        .min(max.x - width - MARGIN)
        .max(min.x + MARGIN);
    let bottom = (y - height).min(max.y - height).max(min.y + MARGIN);
    rect(left, bottom, width, height)
}

/// Milliseconds since the Unix epoch.
fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn report<T>(result: crate::store::Result<T>) -> Option<T> {
    result.inspect_err(|e| eprintln!("pastey: {e}")).ok()
}

fn data_folder() -> Option<PathBuf> {
    let folder = if is_dev() { "Pastey Dev" } else { "Pastey" };
    Some(
        std::env::home_dir()?
            .join("Library/Application Support")
            .join(folder),
    )
}

pub fn run() {
    let mtm = MainThreadMarker::new().expect("main runs on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    let store = data_folder()
        .ok_or("no home folder".into())
        .and_then(|dir| Store::open(&dir));
    let store = match store {
        Ok(store) => store,
        Err(error) => {
            let alert = NSAlert::new(mtm);
            alert.setMessageText(ns_string!("Pastey cannot open its history"));
            alert.setInformativeText(&NSString::from_str(&error.to_string()));
            alert.runModal();
            std::process::exit(1);
        }
    };
    let delegate = App::new(
        store,
        NSPasteboard::generalPasteboard(),
        NSUserDefaults::standardUserDefaults(),
        mtm,
    );
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    app.run();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_stays_on_screen() {
        let screen = rect(0.0, 0.0, 1440.0, 875.0);
        let size = (420.0, 520.0);
        assert_eq!(
            fit(700.0, 800.0, size, screen),
            rect(490.0, 280.0, 420.0, 520.0)
        );
        assert_eq!(
            fit(1430.0, 900.0, size, screen).origin,
            NSPoint::new(1012.0, 355.0)
        );
        assert_eq!(fit(0.0, 100.0, size, screen).origin, NSPoint::new(8.0, 8.0));
    }
}
