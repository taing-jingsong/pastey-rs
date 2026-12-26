//! Preferences in `NSUserDefaults`, under the same keys as Pastey 1.x.

use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSBundle, NSNumber, NSString, NSUserDefaults};

pub const MAX_ITEMS: &str = "maxItems";
pub const MAX_AGE_DAYS: &str = "maxAgeDays";
pub const PREVIEW_LINES: &str = "previewLines";
pub const THEME: &str = "theme";
pub const HISTORY_POSITION: &str = "historyPosition";
pub const SHORTCUT_KEY: &str = "shortcutKey";
pub const SHORTCUT_MODIFIERS: &str = "shortcutModifiers";
pub const CAPTURE_IMAGES: &str = "captureImages";
pub const MAX_IMAGE_MB: &str = "maxImageMb";
pub const EXCLUDED_APPS: &str = "excludedApps";
pub const AUTO_PASTE: &str = "autoPaste";
pub const AUTO_PASTE_DELAY: &str = "autoPasteDelayMs";
pub const WIDTH: &str = "historyWidth";
pub const HEIGHT: &str = "historyHeight";

const ALL: [&str; 14] = [
    MAX_ITEMS,
    MAX_AGE_DAYS,
    PREVIEW_LINES,
    THEME,
    HISTORY_POSITION,
    SHORTCUT_KEY,
    SHORTCUT_MODIFIERS,
    CAPTURE_IMAGES,
    MAX_IMAGE_MB,
    EXCLUDED_APPS,
    AUTO_PASTE,
    AUTO_PASTE_DELAY,
    WIDTH,
    HEIGHT,
];

const DEFAULT_EXCLUDED: [&str; 5] = [
    "com.1password.1password",
    "com.agilebits.onepassword",
    "com.bitwarden.desktop",
    "org.keepassxc.keepassxc",
    "com.apple.keychainaccess",
];

const CMD: u32 = 0x0100;
const SHIFT: u32 = 0x0200;
const OPTION: u32 = 0x0800;
const CONTROL: u32 = 0x1000;

/// Label, virtual key code, Carbon modifiers.
pub const SHORTCUTS: [(&str, u32, u32); 4] = [
    ("⌘⇧V", 9, CMD | SHIFT),
    ("⌘⌥V", 9, CMD | OPTION),
    ("⌃⌥V", 9, CONTROL | OPTION),
    ("⌥Space", 49, OPTION),
];

/// Development builds keep their data, preferences and shortcut apart from the installed app.
pub fn is_dev() -> bool {
    NSBundle::mainBundle()
        .bundleIdentifier()
        .is_none_or(|id| id.to_string() != "com.pastey.app")
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub max_items: u32,
    pub max_age_days: u32,
    pub preview_lines: u32,
    /// "system", "light" or "dark".
    pub theme: String,
    pub at_mouse: bool,
    pub shortcut: (u32, u32),
    pub capture_images: bool,
    pub max_image_mb: u32,
    pub excluded_apps: Vec<String>,
    pub auto_paste: bool,
    pub auto_paste_delay_ms: u32,
    pub size: (f64, f64),
}

impl Settings {
    pub fn load(defaults: &NSUserDefaults) -> Self {
        let object = |key: &str| defaults.objectForKey(&NSString::from_str(key));
        let number = |key: &str, default: u32, min: u32, max: u32| {
            object(key)
                .and_then(|o| o.downcast::<NSNumber>().ok())
                .map(|n| n.as_f64())
                .filter(|n| *n > 0.0)
                .map_or(default, |n| (n as u32).clamp(min, max))
        };
        let flag = |key: &str, default: bool| {
            object(key)
                .and_then(|o| o.downcast::<NSNumber>().ok())
                .map_or(default, |n| n.as_bool())
        };
        let string = |key: &str| {
            defaults
                .stringForKey(&NSString::from_str(key))
                .map(|s| s.to_string())
        };
        let shortcut = SHORTCUTS[if is_dev() { 2 } else { 0 }];

        Self {
            max_items: number(MAX_ITEMS, 500, 1, 100_000),
            max_age_days: number(MAX_AGE_DAYS, 30, 1, 365),
            preview_lines: number(PREVIEW_LINES, 1, 1, 3),
            theme: string(THEME).unwrap_or_else(|| "system".into()),
            at_mouse: string(HISTORY_POSITION).as_deref() == Some("mouse"),
            shortcut: (
                number(SHORTCUT_KEY, shortcut.1, 1, 127),
                number(SHORTCUT_MODIFIERS, shortcut.2, 1, u32::MAX),
            ),
            capture_images: flag(CAPTURE_IMAGES, true),
            max_image_mb: number(MAX_IMAGE_MB, 10, 1, 100),
            excluded_apps: defaults
                .stringArrayForKey(&NSString::from_str(EXCLUDED_APPS))
                .map_or_else(
                    || DEFAULT_EXCLUDED.map(String::from).to_vec(),
                    |apps| apps.iter().map(|a| a.to_string()).collect(),
                ),
            auto_paste: flag(AUTO_PASTE, false),
            auto_paste_delay_ms: number(AUTO_PASTE_DELAY, 120, 1, 1000),
            size: (
                f64::from(number(WIDTH, 420, 320, 900)),
                f64::from(number(HEIGHT, 520, 360, 1200)),
            ),
        }
    }
}

fn set(defaults: &NSUserDefaults, key: &str, value: &AnyObject) {
    // SAFETY: every caller below passes a property list type.
    unsafe { defaults.setObject_forKey(Some(value), &NSString::from_str(key)) };
}

pub fn set_bool(defaults: &NSUserDefaults, key: &str, value: bool) {
    set(defaults, key, &NSNumber::new_bool(value));
}

pub fn set_number(defaults: &NSUserDefaults, key: &str, value: u32) {
    set(defaults, key, &NSNumber::new_u32(value));
}

pub fn set_string(defaults: &NSUserDefaults, key: &str, value: &str) {
    set(defaults, key, &NSString::from_str(value));
}

pub fn set_strings(defaults: &NSUserDefaults, key: &str, values: &[String]) {
    let values: Vec<_> = values.iter().map(|v| NSString::from_str(v)).collect();
    set(defaults, key, &NSArray::from_retained_slice(&values));
}

pub fn reset(defaults: &NSUserDefaults) {
    for key in ALL {
        defaults.removeObjectForKey(&NSString::from_str(key));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2::AnyThread;

    #[test]
    fn round_trips_and_repairs_bad_values() {
        let suite = NSString::from_str(&format!("pastey-test-{}", std::process::id()));
        let d = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite)).unwrap();
        let fresh = Settings::load(&d);
        assert_eq!((fresh.max_items, fresh.excluded_apps.len()), (500, 5));

        set_number(&d, MAX_ITEMS, 5_000_000);
        set_number(&d, MAX_AGE_DAYS, 0);
        set_string(&d, PREVIEW_LINES, "junk");
        set_string(&d, HISTORY_POSITION, "mouse");
        set_bool(&d, AUTO_PASTE, true);
        set_strings(&d, EXCLUDED_APPS, &[]);
        let s = Settings::load(&d);
        assert_eq!(
            (s.max_items, s.max_age_days, s.preview_lines),
            (100_000, 30, 1)
        );
        assert!(s.at_mouse && s.auto_paste && s.excluded_apps.is_empty());

        reset(&d);
        assert_eq!(Settings::load(&d), fresh);
        d.removePersistentDomainForName(&suite);
    }
}
