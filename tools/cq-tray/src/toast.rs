//! Toasts with cq-tray's own AppUserModelID (`cq_tray::notify` holds the
//! rules). Windows only, with the app.
//!
//! An unpackaged app gets its own sender name from a registry key,
//! `HKCU\Software\Classes\AppUserModelId\cq.Tray` with `DisplayName` "cq",
//! the route Microsoft documents for unpackaged apps; no Start menu
//! shortcut is needed. Windows drops a toast whose ID is not registered.
//! The app writes the key at each start, and only then: no test calls
//! `register`. Deleting the key undoes it.
//!
//! A click on a toast reaches the app through the toast's `Activated`
//! event, while the app runs. No COM activator is registered, so a click
//! on a toast after the app has ended starts nothing.

use std::io;

use cq_tray::notify;
use tauri_winrt_notification::Toast;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegSetValueExW,
};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Write the app's AppUserModelID key under `HKEY_CURRENT_USER`, so its
/// toasts show "cq" as the sender. Needs no admin rights.
pub fn register() -> io::Result<()> {
    let path = wide(&notify::registry_key());
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: plain Win32 calls with valid, owned arguments; the key is
    // closed below.
    let made = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        )
    };
    if made != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(made as i32));
    }
    let mut result = Ok(());
    for (name, value) in notify::registry_values() {
        let name = wide(name);
        let value = wide(value);
        // SAFETY: `key` is open; the data is `value`'s UTF-16 bytes with
        // the closing 0, as REG_SZ wants.
        let set = unsafe {
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                value.as_ptr().cast(),
                (value.len() * 2) as u32,
            )
        };
        if set != ERROR_SUCCESS {
            result = Err(io::Error::from_raw_os_error(set as i32));
            break;
        }
    }
    // SAFETY: `key` was opened above and is closed once.
    unsafe { RegCloseKey(key) };
    result
}

/// Show `toast`. `on_click` runs on a Windows thread when the owner clicks
/// it while the app runs.
pub fn show(toast: &notify::Toast, on_click: impl Fn() + Send + 'static) -> Result<(), String> {
    Toast::new(notify::APP_ID)
        .title(&toast.title())
        .text1(&toast.text())
        .on_activated(move |_| {
            on_click();
            Ok(())
        })
        .show()
        .map_err(|e| e.to_string())
}
