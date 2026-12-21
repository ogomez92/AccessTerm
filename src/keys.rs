//! Keystrokes as the bytes a terminal sends for them: what replaces line-at-a-time input
//! while a full-screen program owns the screen. xterm's encoding, which is what ConPTY and
//! every program behind it understands.

use wxdragon::prelude::*;

/// The xterm modifier parameter: 1 + Shift 1 + Alt 2 + Ctrl 4, or None with no modifiers.
fn modifier(shift: bool, alt: bool, ctrl: bool) -> Option<u8> {
    let m = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;
    if m == 1 { None } else { Some(m) }
}

fn csi_letter(letter: u8, app: bool, m: Option<u8>) -> Vec<u8> {
    match m {
        Some(m) => format!("\x1b[1;{m}{}", letter as char).into_bytes(),
        None if app => vec![0x1b, b'O', letter],
        None => vec![0x1b, b'[', letter],
    }
}

fn csi_tilde(number: u8, m: Option<u8>) -> Vec<u8> {
    match m {
        Some(m) => format!("\x1b[{number};{m}~").into_bytes(),
        None => format!("\x1b[{number}~").into_bytes(),
    }
}

/// Keys that are not text: arrows, editing and function keys, and the few control chords
/// that produce no character of their own. None for everything that arrives as a character.
pub fn encode_special(code: i32, shift: bool, alt: bool, ctrl: bool, app_cursor: bool) -> Option<Vec<u8>> {
    let m = modifier(shift, alt, ctrl);
    let bytes = match code {
        WXK_UP | WXK_NUMPAD_UP => csi_letter(b'A', app_cursor, m),
        WXK_DOWN | WXK_NUMPAD_DOWN => csi_letter(b'B', app_cursor, m),
        WXK_RIGHT | WXK_NUMPAD_RIGHT => csi_letter(b'C', app_cursor, m),
        WXK_LEFT | WXK_NUMPAD_LEFT => csi_letter(b'D', app_cursor, m),
        WXK_HOME | WXK_NUMPAD_HOME => csi_letter(b'H', app_cursor, m),
        WXK_END | WXK_NUMPAD_END => csi_letter(b'F', app_cursor, m),
        WXK_INSERT | WXK_NUMPAD_INSERT => csi_tilde(2, m),
        WXK_DELETE | WXK_NUMPAD_DELETE => csi_tilde(3, m),
        WXK_PAGEUP | WXK_NUMPAD_PAGEUP => csi_tilde(5, m),
        WXK_PAGEDOWN | WXK_NUMPAD_PAGEDOWN => csi_tilde(6, m),
        WXK_F1..=WXK_F12 => {
            let n = (code - WXK_F1) as usize;
            if n < 4 {
                let letter = b"PQRS"[n];
                match m {
                    Some(m) => format!("\x1b[1;{m}{}", letter as char).into_bytes(),
                    None => vec![0x1b, b'O', letter],
                }
            } else {
                csi_tilde([15, 17, 18, 19, 20, 21, 23, 24][n - 4], m)
            }
        }
        // On the Mac it goes as Enter with Alt does, which is what programs that tell the two
        // apart (Claude Code) have terminals set up to send for "a new line, do not send".
        WXK_RETURN | WXK_NUMPAD_ENTER if cfg!(not(windows)) && (ctrl || shift) => vec![0x1b, b'\r'],
        // VT has no Enter with Ctrl or Shift, so it goes as the key event itself, down and up
        // (ConPTY's win32-input-mode: key, scan code, character, down, modifiers, count).
        WXK_RETURN | WXK_NUMPAD_ENTER if ctrl || shift => {
            let character = if ctrl && !shift { 10 } else { 13 };
            let modifiers = 0x10 * shift as u8 + 0x08 * ctrl as u8 + 0x02 * alt as u8;
            format!("\x1b[13;28;{character};1;{modifiers};1_\x1b[13;28;{character};0;{modifiers};1_").into_bytes()
        }
        WXK_RETURN | WXK_NUMPAD_ENTER => {
            if alt { vec![0x1b, b'\r'] } else { vec![b'\r'] }
        }
        WXK_BACK => {
            let base = if ctrl { 0x08 } else { 0x7f };
            if alt { vec![0x1b, base] } else { vec![base] }
        }
        WXK_TAB | WXK_NUMPAD_TAB => {
            if shift { b"\x1b[Z".to_vec() } else { vec![b'\t'] }
        }
        WXK_ESCAPE => vec![0x1b],
        _ if ctrl && !alt => match code {
            // Chords that produce no character on their own, mapped the way terminals do.
            32 | 50 | 64 => vec![0x00],      // Ctrl+Space, Ctrl+2, Ctrl+@
            54 | 94 => vec![0x1e],           // Ctrl+6, Ctrl+^
            45 | 95 | 47 => vec![0x1f],      // Ctrl+-, Ctrl+_, Ctrl+/
            63 => vec![0x7f],                // Ctrl+?
            _ => return None,
        },
        _ => return None,
    };
    Some(bytes)
}

/// The bytes for a key pressed on the command line that the edit field has no use for, so it
/// belongs to the program or shell: the function keys and the control chords. None for keys
/// that edit the line here. `has_text` and `has_selection` are about the command line: Ctrl+A
/// selects and Ctrl+Z undoes what is there, and Ctrl+C and Ctrl+X take what is selected.
/// F10 and everything with Alt stay with Windows, for the menus and Alt+F4.
///
/// On the Mac copying and undoing are Command's, so Control-C is always an interrupt; and
/// Control with some letters edits the line, as in any Mac text field, while there is one.
pub fn encode_from_command_line(code: i32, shift: bool, alt: bool, ctrl: bool, has_text: bool, has_selection: bool) -> Option<Vec<u8>> {
    if alt {
        return None;
    }
    if (WXK_F1..=WXK_F12).contains(&code) && code != WXK_F10 {
        return encode_special(code, shift, alt, ctrl, false);
    }
    if !ctrl || shift {
        return None;
    }
    let mac = cfg!(target_os = "macos");
    match u8::try_from(code).ok()? {
        b'A' | b'B' | b'D' | b'E' | b'F' | b'H' | b'K' | b'T' | b'Y' if mac && has_text => None,
        b'A' | b'Z' if !mac && has_text => None,
        b'C' | b'X' if !mac && has_selection => None,
        c @ (b'A'..=b'Z' | b'[' | b'\\' | b']') => Some(vec![c - b'@']),
        b' ' | b'2' | b'@' | b'6' | b'^' | b'-' | b'_' | b'/' => encode_special(code, shift, alt, ctrl, false),
        _ => None,
    }
}

/// A character the keyboard produced. Alt on its own is Meta (ESC, then the character):
/// nano writes its shortcuts as M-U, and this is what M- means. Ctrl and Alt together is
/// AltGr on most layouts, which is just how the character is typed.
pub fn encode_char(ch: char, alt: bool, ctrl: bool) -> Vec<u8> {
    let mut out = Vec::new();
    if alt && !ctrl {
        out.push(0x1b);
    }
    let mut buf = [0u8; 4];
    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrows_follow_cursor_key_mode_and_modifiers() {
        assert_eq!(encode_special(WXK_UP, false, false, false, false).unwrap(), b"\x1b[A");
        assert_eq!(encode_special(WXK_UP, false, false, false, true).unwrap(), b"\x1bOA");
        assert_eq!(encode_special(WXK_RIGHT, false, false, true, true).unwrap(), b"\x1b[1;5C");
        assert_eq!(encode_special(WXK_F5, false, false, false, false).unwrap(), b"\x1b[15~");
        assert_eq!(encode_special(WXK_F2, false, false, false, false).unwrap(), b"\x1bOQ");
        assert_eq!(encode_special(WXK_RETURN, false, false, false, false).unwrap(), b"\r");
        #[cfg(windows)]
        assert_eq!(encode_special(WXK_RETURN, true, false, true, false).unwrap(), b"\x1b[13;28;13;1;24;1_\x1b[13;28;13;0;24;1_");
        #[cfg(target_os = "macos")]
        assert_eq!(encode_special(WXK_RETURN, true, false, false, false).unwrap(), b"\x1b\r");
        assert_eq!(encode_special(WXK_TAB, true, false, false, false).unwrap(), b"\x1b[Z");
        assert_eq!(encode_char('u', true, false), b"\x1bu");
        assert_eq!(encode_char('@', true, true), b"@");
    }

    #[test]
    fn command_line_passes_on_what_it_has_no_use_for() {
        let ctrl = |c: char, text, selection| encode_from_command_line(c as i32, false, false, true, text, selection);
        assert_eq!(ctrl('X', true, false).unwrap(), [0x18]);
        assert_eq!(ctrl('S', false, false).unwrap(), [0x13]);
        assert_eq!(ctrl('\\', false, false).unwrap(), [0x1c]);
        assert_eq!(ctrl('A', true, false), None);
        assert_eq!(ctrl('A', false, false).unwrap(), [0x01]);
        if cfg!(target_os = "macos") {
            assert_eq!(ctrl('C', true, true).unwrap(), [0x03]);
            assert_eq!(ctrl('Z', true, false).unwrap(), [0x1a]);
            assert_eq!(ctrl('E', true, false), None);
        } else {
            assert_eq!(ctrl('X', true, true), None);
            assert_eq!(ctrl('C', true, true), None);
            assert_eq!(ctrl('Z', true, false), None);
        }
        assert_eq!(encode_from_command_line(WXK_F2, false, false, false, true, false).unwrap(), b"\x1bOQ");
        assert_eq!(encode_from_command_line(WXK_F10, false, false, false, false, false), None);
        assert_eq!(encode_from_command_line(WXK_F4, false, true, false, false, false), None);
        // Typing, AltGr and moving by word stay here.
        assert_eq!(encode_from_command_line('X' as i32, false, false, false, false, false), None);
        assert_eq!(encode_from_command_line('2' as i32, false, true, true, false, false), None);
        assert_eq!(encode_from_command_line(WXK_LEFT, false, false, true, true, false), None);
        assert_eq!(encode_from_command_line(WXK_BACK, false, false, true, true, false), None);
    }
}
