//! The transcript's text control: a read-only rich edit control that text is added to and
//! rewritten in, anywhere, without the reader losing their place.
//!
//! A read-only rich edit is what screen readers on Windows know best: NVDA, JAWS and Narrator
//! all read it by line, word and character as the caret moves, with no interaction mode to
//! enter. A read-only control refuses edits through its object model, so changes are made the
//! way the control's own edit messages make them: the range to change is selected and
//! replaced, and then the reader's selection and scroll position are put back exactly where
//! they were (shifted along with the text they are on), all with redrawing switched off, so
//! nothing is seen or heard of the round trip.

use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

use crate::transcript::utf16_len;

const WM_SETREDRAW: u32 = 0x000B;
const WM_SETTEXT: u32 = 0x000C;
const WM_GETOBJECT: u32 = 0x003D;
/// What WM_GETOBJECT asks for when UI Automation wants the control's own provider.
const UIA_ROOT_OBJECT_ID: i32 = -25;
const WM_VSCROLL: u32 = 0x0115;
const SB_BOTTOM: usize = 7;
const EM_SCROLLCARET: u32 = 0x00B7;
const EM_GETFIRSTVISIBLELINE: u32 = 0x00CE;
const EM_LINESCROLL: u32 = 0x00B6;
const EM_REPLACESEL: u32 = 0x00C2;
const WM_USER: u32 = 0x0400;
const EM_EXGETSEL: u32 = WM_USER + 52;
const EM_EXLIMITTEXT: u32 = WM_USER + 53;
const EM_EXSETSEL: u32 = WM_USER + 55;
const EM_SETUNDOLIMIT: u32 = WM_USER + 82;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CharRange {
    min: i32,
    max: i32,
}

pub struct RichText {
    hwnd: *mut std::ffi::c_void,
    /// Characters in the control, as the transcript counts them (one per line break).
    length: usize,
}

/// Where a selection point ends up when `len` characters at `start` become `new_len`: after
/// the change it moves with the text; inside it, it stays within what replaced it.
fn shift(point: usize, start: usize, len: usize, new_len: usize) -> usize {
    if point >= start + len {
        point + new_len - len
    } else if point > start {
        start + new_len.min(point - start)
    } else {
        point
    }
}

/// Keeps the rich edit control's own UI Automation provider from ever starting. Once it has,
/// the control gets slower with every selection and format change, for as long as it lives
/// and whether or not its text is cleared, and destroying it (closing the tab) can take
/// minutes on the UI thread. UI Automation falls back to its generic support for the control;
/// MSAA, the edit messages and the text object model work as before.
unsafe extern "system" fn without_uia(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM, _: usize, _: usize) -> LRESULT {
    // Only the low 32 bits hold the object id.
    if message == WM_GETOBJECT && lparam as i32 == UIA_ROOT_OBJECT_ID {
        return 0;
    }
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

impl RichText {
    pub fn new(hwnd: *mut std::ffi::c_void) -> RichText {
        unsafe {
            SetWindowSubclass(hwnd, Some(without_uia), 1, 0);
            // An undo-free buffer as large as it needs to be: a transcript can run to
            // millions of characters, and nobody undoes output.
            SendMessageW(hwnd, EM_EXLIMITTEXT, 0, 0x7FFF_FFFE);
            SendMessageW(hwnd, EM_SETUNDOLIMIT, 0, 0);
        }
        RichText { hwnd, length: 0 }
    }

    fn send(&self, message: u32, wparam: usize, lparam: isize) -> isize {
        unsafe { SendMessageW(self.hwnd, message, wparam, lparam) }
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn selection(&self) -> (usize, usize) {
        let mut range = CharRange::default();
        self.send(EM_EXGETSEL, 0, &mut range as *mut _ as isize);
        (range.min.max(0) as usize, range.max.max(0) as usize)
    }

    fn select_quietly(&self, start: usize, end: usize) {
        let range = CharRange { min: start as i32, max: end as i32 };
        self.send(EM_EXSETSEL, 0, &range as *const _ as isize);
    }

    /// Puts the caret (or a selection) somewhere and scrolls it into view.
    pub fn set_selection(&self, start: usize, end: usize) {
        self.select_quietly(start.min(self.length), end.min(self.length));
        self.send(EM_SCROLLCARET, 0, 0);
    }

    /// Scrolls to the last line without moving the caret.
    pub fn scroll_to_end(&self) {
        self.send(WM_VSCROLL, SB_BOTTOM, 0);
    }

    fn first_visible_line(&self) -> isize {
        self.send(EM_GETFIRSTVISIBLELINE, 0, 0)
    }

    fn redraw(&self, on: bool) {
        self.send(WM_SETREDRAW, on as usize, 0);
        if on {
            unsafe {
                InvalidateRect(self.hwnd, std::ptr::null(), 1);
            }
        }
    }

    /// Replaces `len` characters at `start` with `text` (line breaks as `\n`), and puts
    /// the reader's selection and scroll position back.
    fn put(&mut self, start: usize, len: usize, text: &str, follow: bool) {
        let (sel_start, sel_end) = self.selection();
        let top = self.first_visible_line();
        self.redraw(false);

        let converted: String = text.chars().map(|c| if c == '\n' { '\r' } else { c }).collect();
        let new_len = utf16_len(&converted);
        self.select_quietly(start, start + len);
        let wide: Vec<u16> = converted.encode_utf16().chain(Some(0)).collect();
        self.send(EM_REPLACESEL, 0, wide.as_ptr() as isize);
        self.length = self.length + new_len - len;

        let a = shift(sel_start, start, len, new_len);
        let b = shift(sel_end, start, len, new_len);
        self.select_quietly(a, b);
        if follow {
            self.scroll_to_end();
        } else {
            let now = self.first_visible_line();
            if now != top {
                self.send(EM_LINESCROLL, 0, top - now);
            }
        }
        self.redraw(true);
    }

    /// Adds lines at the end, each followed by a line break.
    pub fn append_lines(&mut self, lines: &[String], follow: bool) {
        if lines.is_empty() {
            return;
        }
        let mut text = String::new();
        for line in lines {
            text.push_str(line);
            text.push('\n');
        }
        let end = self.length;
        self.put(end, 0, &text, follow);
    }

    /// Rewrites `len` characters at `start`, keeping the reader's place.
    pub fn replace(&mut self, start: usize, len: usize, text: &str, follow: bool) {
        if start + len > self.length {
            return;
        }
        self.put(start, len, text, follow);
    }

    /// Replaces everything: for switching between the transcript and a full-screen
    /// program's screen, where the caret has nowhere meaningful to stay.
    pub fn set_all(&mut self, text: &str, length: usize) {
        self.redraw(false);
        let converted: String = text.chars().map(|c| if c == '\n' { '\r' } else { c }).collect();
        let wide: Vec<u16> = converted.encode_utf16().chain(Some(0)).collect();
        self.send(WM_SETTEXT, 0, wide.as_ptr() as isize);
        self.length = length;
        self.redraw(true);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn selection_shifts_with_the_text() {
        use super::shift;
        assert_eq!(shift(10, 2, 3, 5), 12);
        assert_eq!(shift(1, 2, 3, 5), 1);
        assert_eq!(shift(3, 2, 3, 0), 2);
    }
}
