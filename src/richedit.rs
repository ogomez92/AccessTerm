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
use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;

use crate::session::{StyleRun, TermColor};
use crate::transcript::utf16_len;

const WM_SETREDRAW: u32 = 0x000B;
const WM_SETTEXT: u32 = 0x000C;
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
const EM_SETCHARFORMAT: u32 = WM_USER + 68;
const EM_SETUNDOLIMIT: u32 = WM_USER + 82;
const SCF_SELECTION: usize = 1;
const SCF_ALL: usize = 4;
const CFM_BOLD: u32 = 0x0000_0001;
const CFM_UNDERLINE: u32 = 0x0000_0004;
const CFM_BACKCOLOR: u32 = 0x0400_0000;
const CFM_COLOR: u32 = 0x4000_0000;
const CFE_BOLD: u32 = 0x0000_0001;
const CFE_UNDERLINE: u32 = 0x0000_0004;
const CFE_AUTOBACKCOLOR: u32 = CFM_BACKCOLOR;
const CFE_AUTOCOLOR: u32 = CFM_COLOR;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CharRange {
    min: i32,
    max: i32,
}

#[repr(C)]
struct CharFormat2W {
    cb_size: u32,
    mask: u32,
    effects: u32,
    height: i32,
    offset: i32,
    text_color: u32,
    char_set: u8,
    pitch_and_family: u8,
    face_name: [u16; 32],
    weight: u16,
    spacing: i16,
    back_color: u32,
    lcid: u32,
    cookie: u32,
    style: i16,
    kerning: u16,
    underline_type: u8,
    animation: u8,
    rev_author: u8,
    underline_color: u8,
}

impl CharFormat2W {
    fn new(mask: u32, effects: u32) -> CharFormat2W {
        CharFormat2W {
            cb_size: std::mem::size_of::<CharFormat2W>() as u32,
            mask,
            effects,
            height: 0,
            offset: 0,
            text_color: 0,
            char_set: 0,
            pitch_and_family: 0,
            face_name: [0; 32],
            weight: 0,
            spacing: 0,
            back_color: 0,
            lcid: 0,
            cookie: 0,
            style: 0,
            kerning: 0,
            underline_type: 0,
            animation: 0,
            rev_author: 0,
            underline_color: 0,
        }
    }

    fn plain() -> CharFormat2W {
        CharFormat2W::new(CFM_COLOR | CFM_BACKCOLOR | CFM_BOLD | CFM_UNDERLINE, CFE_AUTOCOLOR | CFE_AUTOBACKCOLOR)
    }
}

pub struct RichText {
    hwnd: *mut std::ffi::c_void,
    /// Characters in the control, as the transcript counts them (one per line break).
    length: usize,
    pub colors: bool,
    dark: bool,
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

impl RichText {
    pub fn new(hwnd: *mut std::ffi::c_void, dark: bool) -> RichText {
        unsafe {
            // An undo-free buffer as large as it needs to be: a transcript can run to
            // millions of characters, and nobody undoes output.
            SendMessageW(hwnd, EM_EXLIMITTEXT, 0, 0x7FFF_FFFE);
            SendMessageW(hwnd, EM_SETUNDOLIMIT, 0, 0);
        }
        RichText { hwnd, length: 0, colors: true, dark }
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

    fn format_selection(&self, format: &CharFormat2W) {
        self.send(EM_SETCHARFORMAT, SCF_SELECTION, format as *const _ as isize);
    }

    /// Replaces `len` characters at `start` with `text` (line breaks as `\n`), lays `runs`
    /// (offsets relative to `start`) over it, and puts the reader's selection and scroll
    /// position back.
    fn put(&mut self, start: usize, len: usize, text: &str, runs: &[(usize, &[StyleRun])], follow: bool) {
        let (sel_start, sel_end) = self.selection();
        let top = self.first_visible_line();
        self.redraw(false);

        let converted: String = text.chars().map(|c| if c == '\n' { '\r' } else { c }).collect();
        let new_len = utf16_len(&converted);
        self.select_quietly(start, start + len);
        let wide: Vec<u16> = converted.encode_utf16().chain(Some(0)).collect();
        self.send(EM_REPLACESEL, 0, wide.as_ptr() as isize);
        self.length = self.length + new_len - len;

        if new_len > 0 {
            // New text takes the formatting of what was there before; start it plain.
            self.select_quietly(start, start + new_len);
            self.format_selection(&CharFormat2W::plain());
            if self.colors {
                for (line_start, line_runs) in runs {
                    for run in line_runs.iter() {
                        let from = start + line_start + run.start;
                        let to = from + run.len;
                        if to > start + new_len {
                            continue;
                        }
                        self.select_quietly(from, to);
                        let mut format = CharFormat2W::new(0, 0);
                        if let Some(color) = run.color {
                            format.mask |= CFM_COLOR;
                            format.text_color = colorref(color, self.dark);
                        }
                        if let Some(color) = run.background {
                            format.mask |= CFM_BACKCOLOR;
                            format.back_color = colorref(color, self.dark);
                        }
                        if run.bold {
                            format.mask |= CFM_BOLD;
                            format.effects |= CFE_BOLD;
                        }
                        if run.underline {
                            format.mask |= CFM_UNDERLINE;
                            format.effects |= CFE_UNDERLINE;
                        }
                        self.format_selection(&format);
                    }
                }
            }
        }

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
    pub fn append_lines(&mut self, lines: &[String], styles: &[Vec<StyleRun>], follow: bool) {
        if lines.is_empty() {
            return;
        }
        let mut text = String::new();
        let mut runs: Vec<(usize, &[StyleRun])> = Vec::new();
        let mut offset = 0;
        for (index, line) in lines.iter().enumerate() {
            if let Some(line_runs) = styles.get(index) {
                if !line_runs.is_empty() {
                    runs.push((offset, line_runs.as_slice()));
                }
            }
            text.push_str(line);
            text.push('\n');
            offset += utf16_len(line) + 1;
        }
        let end = self.length;
        self.put(end, 0, &text, &runs, follow);
    }

    /// Rewrites `len` characters at `start`, keeping the reader's place.
    pub fn replace(&mut self, start: usize, len: usize, text: &str, styles: &[StyleRun], follow: bool) {
        if start + len > self.length {
            return;
        }
        let runs = [(0usize, styles)];
        self.put(start, len, text, if styles.is_empty() { &[] } else { &runs }, follow);
    }

    /// Replaces everything: for switching between the transcript and a full-screen
    /// program's screen, where the caret has nowhere meaningful to stay.
    pub fn set_all(&mut self, text: &str, length: usize) {
        self.redraw(false);
        let converted: String = text.chars().map(|c| if c == '\n' { '\r' } else { c }).collect();
        let wide: Vec<u16> = converted.encode_utf16().chain(Some(0)).collect();
        self.send(WM_SETTEXT, 0, wide.as_ptr() as isize);
        self.send(EM_SETCHARFORMAT, SCF_ALL, &CharFormat2W::plain() as *const _ as isize);
        self.length = length;
        self.redraw(true);
    }
}

/// Colours programs ask for, tuned to stay legible on the background: the 16 named colours
/// get hand-picked light and dark variants (the classic "yellow" is unreadable on white, and
/// "black" invisible on black); the cube and greys use the standard xterm values. The same
/// palette as the Mac version. Returned as a COLORREF (0x00BBGGRR).
fn colorref(color: TermColor, dark: bool) -> u32 {
    const NAMED: [(u32, u32); 16] = [
        (0x000000, 0x666666),
        (0xc41a16, 0xff6b60),
        (0x007400, 0x59c964),
        (0x8f6f00, 0xe5c07b),
        (0x0f4dbb, 0x6a9fff),
        (0xa90d91, 0xd980d9),
        (0x0e7c8b, 0x56c8d8),
        (0x777777, 0xeeeeee),
        (0x555555, 0x888888),
        (0xd13438, 0xff8272),
        (0x128622, 0x74d484),
        (0x9a7d00, 0xf2d178),
        (0x2a6ee6, 0x85b1ff),
        (0xb73dae, 0xe58ce5),
        (0x1290a4, 0x76d9e6),
        (0x8c8c8c, 0xffffff),
    ];
    let rgb = match color {
        TermColor::Rgb(r, g, b) => ((r as u32) << 16) | ((g as u32) << 8) | b as u32,
        TermColor::Ansi(code) if code < 16 => {
            let pair = NAMED[code as usize];
            if dark { pair.1 } else { pair.0 }
        }
        TermColor::Ansi(code) if code < 232 => {
            let index = code as u32 - 16;
            let level = |c: u32| if c == 0 { 0 } else { 55 + 40 * c };
            (level(index / 36) << 16) | (level((index / 6) % 6) << 8) | level(index % 6)
        }
        TermColor::Ansi(code) => {
            let gray = 8 + 10 * (code as u32 - 232);
            (gray << 16) | (gray << 8) | gray
        }
    };
    let (r, g, b) = ((rgb >> 16) & 0xff, (rgb >> 8) & 0xff, rgb & 0xff);
    (b << 16) | (g << 8) | r
}

#[cfg(test)]
mod tests {
    #[test]
    fn selection_shifts_with_the_text() {
        use super::shift;
        assert_eq!(shift(10, 2, 3, 5), 12);
        assert_eq!(shift(1, 2, 3, 5), 1);
        assert_eq!(shift(3, 2, 3, 0), 2);
        assert_eq!(std::mem::size_of::<super::CharFormat2W>(), 116);
    }
}
