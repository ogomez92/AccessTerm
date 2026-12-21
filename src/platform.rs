//! What the windows ask of Windows itself, in one place: src/mac/platform.rs has the same
//! functions for the Mac.

use wxdragon::event::event_data::KeyEventData;
use windows_sys::Win32::Foundation::HWND;

/// The line break text on the clipboard has.
pub const LINE_BREAK: &str = "\r\n";
/// A fixed-width font every copy of Windows has.
pub const FONT: &str = "Consolas";
pub const SYSTEM_NAME: &str = "Windows";

/// The modifier keys held during a key press.
#[derive(Clone, Copy, Debug, Default)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    /// The Mac's Command key: such a key press is the system's or a menu's, never a program's.
    pub command: bool,
}

pub fn modifiers(key: &KeyEventData) -> Modifiers {
    Modifiers { shift: key.shift_down(), alt: key.alt_down(), ctrl: key.control_down(), command: false }
}

/// Whether the window with this handle is the one in front.
pub fn is_foreground(hwnd: isize) -> bool {
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize == hwnd }
}

pub fn bring_to_front(hwnd: isize) {
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd as _);
    }
}

fn focused_hwnd() -> HWND {
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() }
}

/// Runs `f`, then puts focus back where it was.
pub fn keeping_focus(f: impl FnOnce()) {
    let focused = focused_hwnd();
    f();
    if !focused.is_null() {
        unsafe {
            windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(focused);
        }
    }
}

/// Edit > Copy and Select All act on whichever text control has focus.
pub fn copy_focused() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_COPY};
    unsafe {
        SendMessageW(focused_hwnd(), WM_COPY, 0, 0);
    }
}

pub fn select_all_focused() {
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;
    const EM_SETSEL: u32 = 0x00B1;
    unsafe {
        SendMessageW(focused_hwnd(), EM_SETSEL, 0, -1);
    }
}

/// Names a control for the screen reader. On Windows the label before it already does.
pub fn name_control(_handle: *mut std::ffi::c_void, _name: &str, _is_input_area: bool) {}

/// Leaves what is typed in a field as it was typed. Windows does.
pub fn type_literally(_handle: *mut std::ffi::c_void) {}

pub fn open_external(url: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (verb, target) = (wide("open"), wide(url));
    unsafe {
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), target.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
    }
}

/// The date and time here: 2026-12-21 09:30:00.
pub fn local_time() -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut t = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

/// Plays a .wav file, without waiting for it to end.
pub fn play_file(path: &std::path::Path) {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_FILENAME, SND_NODEFAULT};
    let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        PlaySoundW(wide.as_ptr(), std::ptr::null_mut(), SND_FILENAME | SND_ASYNC | SND_NODEFAULT);
    }
}

/// Plays a .wav held in memory, which PlaySound reads while it plays.
pub fn play_wav(data: &'static [u8]) {
    use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_MEMORY, SND_NODEFAULT};
    unsafe {
        PlaySoundW(data.as_ptr() as *const u16, std::ptr::null_mut(), SND_MEMORY | SND_ASYNC | SND_NODEFAULT);
    }
}

pub fn message_box(text: &str, problem: bool) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MessageBoxW};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (body, title) = (wide(text), wide("AccessTerm"));
    let icon = if problem { MB_ICONWARNING } else { MB_ICONINFORMATION };
    unsafe {
        MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), MB_OK | icon);
    }
}

/// A GUI program has no console of its own; for the diagnostic modes, print to the console
/// it was started from. False when there is none.
pub fn attach_console() -> bool {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) != 0 }
}

/// Screen readers name a control by the label before it: nothing to do, on Windows.
pub fn name_controls(_: *mut std::ffi::c_void) {}

/// What has to be settled before there are windows: nothing, on Windows.
pub fn prepare_app() {}

/// Control-C must reach the shells. A program started by one that ignores it (Git Bash
/// does, and some launchers) inherits "ignore Control-C", and so would every shell started
/// from here: clear it before any is.
pub fn heed_control_c() {
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 0);
    }
}
