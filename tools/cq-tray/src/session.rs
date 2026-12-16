//! The end of the Windows session: a hidden window on its own thread that
//! hears `WM_ENDSESSION`, so the app stops restarting its watchers at
//! sign-out or shutdown (owner decision Q7 (a)). Windows sends the message
//! to top-level windows only, so this is a hidden top-level window, not a
//! message-only one. Windows only, with the app.

use std::io;
use std::sync::OnceLock;
use std::sync::mpsc;
use std::thread;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, RegisterClassW,
    TranslateMessage, WM_ENDSESSION, WM_QUERYENDSESSION, WNDCLASSW, WS_OVERLAPPED,
};

/// Called on the window's thread with true when the session ends, and
/// with false when a shutdown is cancelled.
type OnEnd = Box<dyn Fn(bool) + Send + Sync>;

static ON_END: OnceLock<OnEnd> = OnceLock::new();

/// Start the window. `on_end` runs on its thread, inside the message:
/// Windows may end the app soon after it returns.
pub fn watch(on_end: impl Fn(bool) + Send + Sync + 'static) -> io::Result<()> {
    if ON_END.set(Box::new(on_end)).is_err() {
        return Err(io::Error::other("the session window runs already"));
    }
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("cq-tray-session".to_owned())
        .spawn(move || {
            // SAFETY: plain Win32 calls with valid, owned arguments.
            let made = unsafe { make_window() };
            let ok = made.is_ok();
            let _ = tx.send(made);
            if ok {
                // SAFETY: as above; the loop ends with the process.
                unsafe { message_loop() };
            }
        })?;
    rx.recv()
        .map_err(|_| io::Error::other("the session window's thread ended"))?
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

unsafe fn make_window() -> io::Result<()> {
    let class = wide("cq-tray-session");
    let title = wide("cq-tray session");
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(window_proc);
        wc.hInstance = instance;
        wc.lpszClassName = class.as_ptr();
        if RegisterClassW(&wc) == 0 {
            return Err(io::Error::last_os_error());
        }
        // Never shown: no WS_VISIBLE.
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

unsafe fn message_loop() {
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // The app never holds up a sign-out.
        WM_QUERYENDSESSION => 1,
        WM_ENDSESSION => {
            if let Some(on_end) = ON_END.get() {
                on_end(wparam != 0);
            }
            0
        }
        // SAFETY: the arguments come from Windows unchanged.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
