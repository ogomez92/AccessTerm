//! Whether the program in a pseudo console is reading whole lines or single keys.
//!
//! A program that wants one key at a time (a "press 1 to 5" menu, `choice`, Python's
//! `msvcrt.getch`, Claude Code) turns off the console's line input; one that reads a line
//! (`Read-Host`, Python's `input()`, `set /p`) leaves it on, and the console keeps what is typed
//! until Enter. The console's input mode is the console's, not the program's, so any process
//! attached to the same console can read it: AccessTerm attaches for a moment, reads it, and
//! lets go.
//!
//! AttachConsole is per process, so this runs on the UI thread only, and AccessTerm, a GUI
//! program, has no console of its own to lose. While attached, AccessTerm would receive the
//! console's Control-C like any other attached process; a handler that says "handled" (set up
//! once, and not inherited by the shells, as an "ignore Control-C" flag would be) keeps that
//! from closing it.

use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows_sys::Win32::System::Console::{
    AttachConsole, CTRL_BREAK_EVENT, CTRL_C_EVENT, ENABLE_LINE_INPUT, FreeConsole, GetConsoleMode, GetConsoleWindow,
    SetConsoleCtrlHandler,
};

/// How the console behind a terminal is reading input right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputMode {
    /// The program reads keys as they are pressed.
    Keys,
    /// The console collects a line and hands it over at Enter.
    Lines,
}

unsafe extern "system" fn swallow_interrupts(kind: u32) -> i32 {
    // Control-C and Control-Break are the shell's: AccessTerm only hears them while it is
    // briefly attached. Anything else (close, logoff) takes the default path.
    (kind == CTRL_C_EVENT || kind == CTRL_BREAK_EVENT) as i32
}

fn install_handler() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| unsafe {
        SetConsoleCtrlHandler(Some(swallow_interrupts), 1);
    });
}

/// The input mode of the console process `pid` is attached to, or None when it cannot be
/// told (the process is gone, or AccessTerm has a console of its own, as when it was started
/// for a diagnostic from a command prompt).
pub fn input_mode(pid: u32) -> Option<InputMode> {
    install_handler();
    unsafe {
        if !GetConsoleWindow().is_null() {
            return None;
        }
        if AttachConsole(pid) == 0 {
            return None;
        }
        let name: Vec<u16> = "CONIN$".encode_utf16().chain(Some(0)).collect();
        let handle = CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        let mut mode = 0u32;
        let read = handle != INVALID_HANDLE_VALUE && GetConsoleMode(handle, &mut mode) != 0;
        if handle != INVALID_HANDLE_VALUE {
            CloseHandle(handle);
        }
        FreeConsole();
        if !read {
            return None;
        }
        Some(if mode & ENABLE_LINE_INPUT != 0 { InputMode::Lines } else { InputMode::Keys })
    }
}
