//! Global hotkey, simulated paste and launch at login.

use std::cell::Cell;
use std::ffi::c_void;
use std::ptr;

use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventTapLocation};
use objc2_foundation::{NSDictionary, NSNumber, NSString, ns_string};
use objc2_service_management::{SMAppService, SMAppServiceStatus};

#[repr(C)]
struct EventTypeSpec {
    class: u32,
    kind: u32,
}

#[repr(C)]
struct EventHotKeyID {
    signature: u32,
    id: u32,
}

type Handler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

// Carbon is still the only public API that takes a key from other apps without a permission.
#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn GetApplicationEventTarget() -> *mut c_void;
    fn InstallEventHandler(
        target: *mut c_void,
        handler: Handler,
        count: usize,
        types: *const EventTypeSpec,
        user_data: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32;
    fn RegisterEventHotKey(
        key: u32,
        modifiers: u32,
        id: EventHotKeyID,
        target: *mut c_void,
        options: u32,
        out: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(hotkey: *mut c_void) -> i32;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXIsProcessTrustedWithOptions(options: *const NSDictionary<NSString, NSNumber>) -> bool;
}

/// The app's single global hotkey. Main thread only.
pub struct Hotkey(Cell<*mut c_void>);

impl Hotkey {
    /// `action` runs on the main thread, for the rest of the process.
    pub fn new(action: Box<dyn Fn()>) -> Self {
        extern "C" fn pressed(_: *mut c_void, _: *mut c_void, action: *mut c_void) -> i32 {
            // SAFETY: `action` is the box leaked below.
            unsafe { (*action.cast::<Box<dyn Fn()>>())() };
            0
        }
        let spec = EventTypeSpec {
            class: u32::from_be_bytes(*b"keyb"),
            kind: 5,
        };
        let action = Box::into_raw(Box::new(action)).cast();
        // SAFETY: `spec` is copied by the call, and `action` is never freed.
        let status = unsafe {
            InstallEventHandler(
                GetApplicationEventTarget(),
                pressed,
                1,
                &spec,
                action,
                ptr::null_mut(),
            )
        };
        if status != 0 {
            eprintln!("could not install the hotkey handler: {status}");
        }
        Self(Cell::new(ptr::null_mut()))
    }

    /// Replaces the current hotkey. False if macOS refused the new one.
    pub fn register(&self, (key, modifiers): (u32, u32)) -> bool {
        let old = self.0.replace(ptr::null_mut());
        let mut new = ptr::null_mut();
        let id = EventHotKeyID {
            signature: u32::from_be_bytes(*b"PSTY"),
            id: 1,
        };
        // SAFETY: `old` came from RegisterEventHotKey and is released once.
        let status = unsafe {
            if !old.is_null() {
                UnregisterEventHotKey(old);
            }
            RegisterEventHotKey(key, modifiers, id, GetApplicationEventTarget(), 0, &mut new)
        };
        self.0.set(new);
        status == 0
    }
}

/// Whether Pastey has the Accessibility permission that simulated key presses need.
pub fn can_paste() -> bool {
    unsafe { AXIsProcessTrusted() }
}

/// Shows the system prompt for that permission if it is missing.
pub fn ask_to_paste() {
    let options = NSDictionary::from_retained_objects(
        &[ns_string!("AXTrustedCheckOptionPrompt")],
        &[NSNumber::new_bool(true)],
    );
    unsafe { AXIsProcessTrustedWithOptions(&*options) };
}

/// Presses ⌘V in the active app.
pub fn press_paste() {
    // shortcut: physical V key, wrong on layouts like Dvorak; look the key up if someone needs it
    const V: u16 = 9;
    for down in [true, false] {
        let event = CGEvent::new_keyboard_event(None, V, down);
        CGEvent::set_flags(event.as_deref(), CGEventFlags::MaskCommand);
        CGEvent::post(CGEventTapLocation::HIDEventTap, event.as_deref());
    }
}

pub fn launches_at_login() -> bool {
    unsafe { SMAppService::mainAppService().status() == SMAppServiceStatus::Enabled }
}

pub fn set_launch_at_login(enabled: bool) -> Result<(), String> {
    let service = unsafe { SMAppService::mainAppService() };
    let result = unsafe {
        if enabled {
            service.registerAndReturnError()
        } else {
            service.unregisterAndReturnError()
        }
    };
    result.map_err(|e| e.localizedDescription().to_string())
}
