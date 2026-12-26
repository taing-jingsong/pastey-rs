//! Clipboard permission check. The menu bar app replaces this in Phase 2.
//! Prints only the kind and size of what is on the clipboard, never the contents.

use objc2_app_kit::NSPasteboard;
use pastey::clipboard::{Clipboard, Copied, Rules};

fn main() {
    let pasteboard = NSPasteboard::generalPasteboard();
    println!(
        "access denied: {}",
        Clipboard::new(pasteboard.clone()).access_denied()
    );
    let rules = Rules {
        capture_images: true,
        max_image_bytes: 10 << 20,
        excluded_apps: vec![],
    };
    match Clipboard::from_start(pasteboard).poll(&rules, None) {
        Some(Copied::Text(text)) => println!("read text, {} bytes", text.len()),
        Some(Copied::Image { data, ext, .. }) => println!("read {ext} image, {} bytes", data.len()),
        None => println!("nothing readable (empty, private or blocked)"),
    }
}
