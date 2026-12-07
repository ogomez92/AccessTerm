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
        assert_eq!(encode_special(WXK_TAB, true, false, false, false).unwrap(), b"\x1b[Z");
        assert_eq!(encode_char('u', true, false), b"\x1bu");
        assert_eq!(encode_char('@', true, true), b"@");
    }
}
