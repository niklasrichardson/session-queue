//! The registry values that Settings reads and writes, under
//! `HKEY_CURRENT_USER` only (no admin rights). Windows only, with the app;
//! the rules are in `cq_tray::settings` and `cq_tray::tray`.
//!
//! **Start at Windows logon** is the value `cq-tray` under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`: this program's
//! own path (`std::env::current_exe`), absolute and in double quotes.
//! Turning it off deletes the value; deleting it by hand does the same.
//! Only the owner's click in Settings calls `set_start_at_logon`: no test
//! calls it.
//!
//! The taskbar's light or dark look is read from `SystemUsesLightTheme`,
//! which the app never writes.

use std::io;

use cq_tray::settings;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_EXPAND_SZ, REG_SZ, RRF_NOEXPAND, RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ,
    RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};

/// The key of the Windows light or dark mode.
const PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// A Run value as a `REG_SZ` or, not expanded, a `REG_EXPAND_SZ`.
const RUN_TYPES: u32 = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;

/// The Run value as Windows has it now, `None` if there is none. A
/// `REG_EXPAND_SZ` is read as it is, not expanded.
pub fn run_value() -> io::Result<Option<settings::RunValue>> {
    let (key, name) = (wide(settings::RUN_KEY), wide(settings::RUN_VALUE));
    let mut bytes: u32 = 0;
    // SAFETY: plain Win32 call with valid, owned strings; no data buffer,
    // so it only reports the size.
    let got = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RUN_TYPES,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    if got == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if got != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(got as i32));
    }
    let mut data = vec![0u16; (bytes as usize).div_ceil(2) + 1];
    let mut bytes = (data.len() * 2) as u32;
    let mut kind: u32 = 0;
    // SAFETY: `data` holds `bytes` bytes; RegGetValueW ends the string
    // with a 0 within them.
    let got = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RUN_TYPES,
            &mut kind,
            data.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if got == ERROR_FILE_NOT_FOUND {
        return Ok(None);
    }
    if got != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(got as i32));
    }
    let end = data.iter().position(|&c| c == 0).unwrap_or(data.len());
    Ok(Some(settings::RunValue {
        text: String::from_utf16_lossy(&data[..end]),
        expand: kind == REG_EXPAND_SZ,
    }))
}

/// Turn **Start at Windows logon** on (write the Run value with this
/// program's quoted path) or off (delete it). Called only from the
/// owner's click in Settings.
pub fn set_start_at_logon(on: bool) -> Result<(), String> {
    let (key, name) = (wide(settings::RUN_KEY), wide(settings::RUN_VALUE));
    if !on {
        // SAFETY: plain Win32 call with valid, owned strings.
        let deleted = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        return match deleted {
            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND => Ok(()),
            e => Err(format!(
                "Cannot delete the Run value: {}",
                io::Error::from_raw_os_error(e as i32)
            )),
        };
    }
    let exe = std::env::current_exe().map_err(|e| format!("Cannot find this program: {e}"))?;
    let command = settings::run_command(&exe).ok_or_else(|| {
        format!(
            "Cannot start {} at logon: the path must be absolute, with no double quote.",
            exe.display()
        )
    })?;
    let value = wide(&command);
    // SAFETY: the data is `value`'s UTF-16 bytes with the closing 0, as
    // REG_SZ wants; RegSetKeyValueW makes the key if it is missing.
    let set = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            REG_SZ,
            value.as_ptr().cast(),
            (value.len() * 2) as u32,
        )
    };
    if set != ERROR_SUCCESS {
        return Err(format!(
            "Cannot write the Run value: {}",
            io::Error::from_raw_os_error(set as i32)
        ));
    }
    Ok(())
}

/// `SystemUsesLightTheme`: 0 when the taskbar is dark. `None` when it is
/// missing or cannot be read; `cq_tray::tray::taskbar_dark` decides then.
pub fn system_uses_light_theme() -> Option<u32> {
    let (key, name) = (wide(PERSONALIZE), wide("SystemUsesLightTheme"));
    let mut value: u32 = 0;
    let mut bytes = std::mem::size_of::<u32>() as u32;
    // SAFETY: `value` is a 4-byte buffer, as RRF_RT_REG_DWORD writes.
    let got = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut value as *mut u32).cast(),
            &mut bytes,
        )
    };
    (got == ERROR_SUCCESS).then_some(value)
}
