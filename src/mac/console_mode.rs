//! Whether the program on a terminal is reading whole lines or single keys: the Mac's
//! counterpart of src/console_mode.rs. A program that wants one key at a time (a "press 1 to
//! 5" menu, Claude Code) turns off the terminal's canonical mode; one that reads a line leaves
//! it on. The setting is the terminal's, so our end of it can be asked at any time.

use std::os::fd::RawFd;

/// How the terminal is being read right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputMode {
    /// The program reads keys as they are pressed.
    Keys,
    /// The terminal collects a line and hands it over at Return.
    Lines,
}

/// The input mode of a terminal, or None when it cannot be told.
pub fn input_mode(terminal: RawFd) -> Option<InputMode> {
    unsafe {
        let mut mode: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(terminal, &mut mode) != 0 {
            return None;
        }
        Some(if mode.c_lflag & libc::ICANON != 0 { InputMode::Lines } else { InputMode::Keys })
    }
}
