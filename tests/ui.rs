//! Drives the real history window without showing it, on a private pasteboard, a temporary
//! database and separate preferences.
//!
//! PASTEY_SNAPSHOTS=<folder> also saves pictures of the windows there.

use std::path::Path;

use objc2::runtime::ProtocolObject;
use objc2::{AnyThread, MainThreadMarker};
use objc2_app_kit::*;
use objc2_foundation::{NSArray, NSData, NSDictionary, NSString, NSURL, NSUserDefaults};
use pastey::app::App;
use pastey::prefs::Prefs;
use pastey::settings;
use pastey::store::{Filter, Store};

fn main() {
    let mtm = MainThreadMarker::new().unwrap();
    NSApplication::sharedApplication(mtm)
        .setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    let name = format!("pastey-ui-test-{}", std::process::id());
    let dir = std::env::temp_dir().join(&name);
    let suite = NSString::from_str(&name);
    let defaults =
        NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite)).unwrap();
    let pasteboard = NSPasteboard::pasteboardWithUniqueName();
    let app = App::new(
        Store::open(&dir).unwrap(),
        pasteboard.clone(),
        defaults.clone(),
        mtm,
    );

    let copy = |text: &str| {
        pasteboard.clearContents();
        pasteboard.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString });
        app.poll();
        // Clips are ordered by millisecond.
        std::thread::sleep(std::time::Duration::from_millis(2));
    };
    let pasted = || {
        pasteboard
            .stringForType(unsafe { NSPasteboardTypeString })
            .map(|s| s.to_string())
    };
    let selected = || app.selected_clip().map(|c| c.preview);

    // An empty list must not crash on any key.
    app.search("");
    app.move_selection(1);
    app.choose(0, false);
    assert_eq!(selected(), None);

    for i in 0..450 {
        copy(&format!("clip {i}"));
    }
    app.search("");
    assert_eq!(selected().as_deref(), Some("clip 449"));
    app.move_selection(-1);
    assert_eq!(app.selected_row(), Some(0), "stops at the top");
    app.move_selection(2);
    assert_eq!(selected().as_deref(), Some("clip 447"));
    copy("newer");
    app.reload();
    assert_eq!(
        selected().as_deref(),
        Some("clip 447"),
        "a new clip does not move the selection"
    );

    app.choose(app.selected_row().unwrap(), false);
    assert_eq!(pasted().as_deref(), Some("clip 447"));
    app.poll();
    app.search("");
    assert_eq!(
        selected().as_deref(),
        Some("newer"),
        "our own copy is not saved again"
    );

    app.search("clip 1");
    app.choose(8, false);
    assert_eq!(
        pasted().as_deref(),
        Some("clip 191"),
        "quick paste follows the search"
    );
    app.search("no such clip");
    app.choose(0, false);
    assert_eq!(
        pasted().as_deref(),
        Some("clip 191"),
        "no match leaves the clipboard alone"
    );

    let html = NSString::from_str("public.html");
    pasteboard.clearContents();
    pasteboard.setString_forType(&NSString::from_str("rich"), unsafe {
        NSPasteboardTypeString
    });
    pasteboard.setString_forType(&NSString::from_str("<b>rich</b>"), &html);
    app.poll();
    app.search("rich");
    app.choose(0, false);
    assert_eq!(
        pasteboard.stringForType(&html).unwrap().to_string(),
        "<b>rich</b>"
    );
    app.choose(0, true);
    assert_eq!(pasted().as_deref(), Some("rich"));
    assert!(
        pasteboard.stringForType(&html).is_none(),
        "plain drops the formatting"
    );

    pasteboard.clearContents();
    let url = NSURL::fileURLWithPath(&NSString::from_str("/bin/ls"));
    pasteboard.writeObjects(&NSArray::from_retained_slice(&[
        ProtocolObject::from_retained(url),
    ]));
    app.poll();
    app.search("");
    app.set_filter(Filter {
        kind: Some("files"),
        ..Filter::default()
    });
    assert_eq!(selected().as_deref(), Some("ls"));
    app.choose(0, true);
    assert_eq!(pasted().as_deref(), Some("/bin/ls"));
    app.set_filter(Filter {
        kind: Some("image"),
        ..Filter::default()
    });
    assert_eq!(selected(), None);
    app.set_filter(Filter::default());

    settings::set_number(&defaults, settings::MAX_ITEMS, 10);
    app.settings_changed();
    copy("one more");
    app.search("");
    app.move_selection(100);
    assert_eq!(
        app.selected_row(),
        Some(9),
        "the limit applies without a restart"
    );

    let row = app.first_row_width();
    let window = app.window().frame().size.width;
    assert!(
        row > window - 60.0,
        "rows fill the window: {row} of {window}"
    );

    if let Some(folder) = std::env::var_os("PASTEY_SNAPSHOTS") {
        snapshots(&app, Path::new(&folder), &copy, &defaults, mtm);
    }

    app.clear(true);
    assert_eq!(selected(), None);

    defaults.removePersistentDomainForName(&suite);
    pasteboard.clearContents();
    std::fs::remove_dir_all(&dir).unwrap();
    println!("ui: ok");
}

fn snapshots(
    app: &App,
    folder: &Path,
    copy: &dyn Fn(&str),
    defaults: &NSUserDefaults,
    mtm: MainThreadMarker,
) {
    copy("#FF5500");
    copy(
        "fn main() {\n    println!(\"Hello\");\n}\n\nA longer text that does not fit on one line of the list, so it is cut off.",
    );
    copy("សួស្តី 你好 مرحبا 🎉");
    copy("rgba(0, 120, 255, 0.5)");
    copy("https://github.com/TaingJingSong/pastey");
    for theme in ["light", "dark"] {
        settings::set_string(defaults, settings::THEME, theme);
        settings::set_number(
            defaults,
            settings::PREVIEW_LINES,
            if theme == "dark" { 3 } else { 1 },
        );
        app.settings_changed();
        app.search("");
        app.move_selection(3);
        app.preview_selected();
        save(
            &app.window().contentView().unwrap(),
            &folder.join(format!("history-{theme}.png")),
        );
        save(
            &app.preview_window().contentView().unwrap(),
            &folder.join(format!("preview-{theme}.png")),
        );
    }
    settings::set_string(defaults, settings::THEME, "light");
    app.settings_changed();
    let prefs = Prefs::new(app, mtm);
    let tabs = prefs
        .window()
        .contentViewController()
        .unwrap()
        .downcast::<NSTabViewController>()
        .unwrap();
    for i in 0..tabs.tabViewItems().count() {
        tabs.setSelectedTabViewItemIndex(i as isize);
        save(
            &prefs.window().contentView().unwrap(),
            &folder.join(format!("prefs-{i}.png")),
        );
    }
}

fn save(view: &NSView, path: &Path) {
    view.layoutSubtreeIfNeeded();
    let bounds = view.bounds();
    let image = view.bitmapImageRepForCachingDisplayInRect(bounds).unwrap();
    view.cacheDisplayInRect_toBitmapImageRep(bounds, &image);
    let png: objc2::rc::Retained<NSData> = unsafe {
        image.representationUsingType_properties(NSBitmapImageFileType::PNG, &NSDictionary::new())
    }
    .unwrap();
    std::fs::write(path, png.to_vec()).unwrap();
}
