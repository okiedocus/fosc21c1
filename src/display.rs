//! Whether the screen is on. When it is off, Windows does not slow down the
//! drawing of a window that is not minimized, which costs a lot of processor time.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

static OFF: AtomicBool = AtomicBool::new(false);
static CONTEXT: OnceLock<egui::Context> = OnceLock::new();

pub fn is_off() -> bool {
    OFF.load(Ordering::Relaxed)
}

/// Follow the state of the screen, and redraw at once when it comes on. If
/// this fails, or on Linux, the screen counts as on.
pub fn watch(context: &egui::Context) {
    if CONTEXT.set(context.clone()).is_ok() {
        #[cfg(windows)]
        windows::register();
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn set_off(off: bool) {
    let was_off = OFF.swap(off, Ordering::Relaxed);
    if was_off && !off && let Some(context) = CONTEXT.get() {
        context.request_repaint();
    }
}

#[cfg(windows)]
mod windows {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(PartialEq)]
    struct Guid(u32, u16, u16, [u8; 8]);

    /// `GUID_CONSOLE_DISPLAY_STATE`: 0 = off, 1 = on, 2 = dimmed
    const DISPLAY_STATE: Guid =
        Guid(0x6FE6_9556, 0x704A, 0x47A0, [0x8F, 0x24, 0xC2, 0x8D, 0x93, 0x6F, 0xDA, 0x47]);
    const DEVICE_NOTIFY_CALLBACK: u32 = 2;
    const PBT_POWERSETTINGCHANGE: u32 = 0x8013;

    /// `POWERBROADCAST_SETTING`, for a setting of 4 bytes
    #[repr(C)]
    struct Setting {
        guid: Guid,
        length: u32,
        value: u32,
    }

    type Callback = unsafe extern "system" fn(*const c_void, u32, *const Setting) -> u32;

    /// `DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS`
    #[repr(C)]
    struct Subscription {
        callback: Callback,
        context: *const c_void,
    }

    #[link(name = "powrprof")]
    unsafe extern "system" {
        fn PowerSettingRegisterNotification(
            setting: *const Guid,
            flags: u32,
            recipient: *const Subscription,
            handle: *mut *mut c_void,
        ) -> u32;
    }

    /// Windows also reports the present state right away.
    pub fn register() {
        let subscription = Subscription { callback: changed, context: std::ptr::null() };
        let mut handle = std::ptr::null_mut();
        // SAFETY: Windows copies the subscription, and the callback exists as
        // long as the program: it is never unregistered.
        unsafe {
            PowerSettingRegisterNotification(&DISPLAY_STATE, DEVICE_NOTIFY_CALLBACK, &subscription, &mut handle)
        };
    }

    unsafe extern "system" fn changed(_: *const c_void, event: u32, setting: *const Setting) -> u32 {
        if event == PBT_POWERSETTINGCHANGE && !setting.is_null() {
            // SAFETY: for this event Windows passes a valid setting; the value
            // is only read if it has the expected size.
            unsafe {
                if (*setting).guid == DISPLAY_STATE && (*setting).length == 4 {
                    super::set_off((*setting).value == 0);
                }
            }
        }
        0
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_off_counts_as_off() {
            let send = |event, value| {
                let setting = Setting { guid: DISPLAY_STATE, length: 4, value };
                unsafe { changed(std::ptr::null(), event, &setting) };
                super::super::is_off()
            };
            assert!(send(PBT_POWERSETTINGCHANGE, 0));
            assert!(!send(PBT_POWERSETTINGCHANGE, 2));
            assert!(send(PBT_POWERSETTINGCHANGE, 0));
            assert!(!send(PBT_POWERSETTINGCHANGE, 1));
            assert!(!send(4, 0)); // another event: going to sleep
        }
    }
}
