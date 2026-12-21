//! The app's own keys: which command each shortcut runs, the defaults, and the ones changed in
//! File > Settings > Key Bindings. A shortcut is written the way menus show it ("Ctrl+Shift+V"),
//! which is also what the menu bar's accelerators are built from; an empty one means none.
//!
//! On the Mac, wxWidgets' "Ctrl" is the Command key and "Alt" is Option, so the same shortcuts
//! come out as a Mac's; the Control key is "RawCtrl". Commands have a default of their own there
//! where Command leaves a plainer key free, or where Option types a character.

use crate::settings;

pub struct Command {
    /// Stable name, stored in settings.json.
    pub name: &'static str,
    /// What it is called in the Key Bindings list.
    pub label: &'static str,
    pub default: &'static str,
}

const fn command(name: &'static str, label: &'static str, default: &'static str) -> Command {
    Command { name, label, default }
}

/// A command whose default is another key on the Mac.
const fn differs(name: &'static str, label: &'static str, windows: &'static str, mac: &'static str) -> Command {
    command(name, label, if cfg!(target_os = "macos") { mac } else { windows })
}

pub const COMMANDS: &[Command] = &[
    differs("new_window", "New window", "Ctrl+Shift+N", "Ctrl+N"),
    differs("new_tab", "New tab", "Ctrl+Shift+T", "Ctrl+T"),
    differs("close_tab", "Close tab", "Ctrl+Shift+W", "Ctrl+W"),
    differs("close_window", "Close window", "", "Ctrl+Shift+W"),
    differs("next_tab", "Next tab", "Ctrl+Tab", "RawCtrl+Tab"),
    differs("previous_tab", "Previous tab", "Ctrl+Shift+Tab", "RawCtrl+Shift+Tab"),
    command("settings", "Settings", "Ctrl+,"),
    command("review_output", "Review output", "Ctrl+Shift+V"),
    command("paste", "Paste", "Ctrl+V"),
    command("copy_all", "Copy entire transcript", "Ctrl+Shift+C"),
    command("copy_output", "Copy output of this command", "Ctrl+Shift+O"),
    differs("find", "Find", "Ctrl+Shift+F", "Ctrl+F"),
    differs("clear_transcript", "Clear transcript", "", "Ctrl+K"),
    command("focus_transcript", "Focus transcript", "Ctrl+1"),
    command("focus_command", "Focus command line", "Ctrl+2"),
    command("go_to_end", "Go to end of transcript", "Ctrl+Shift+E"),
    command("previous_command", "Previous command", "Alt+Up"),
    command("next_command", "Next command", "Alt+Down"),
    command("previous_message", "Previous message (Claude Code)", "Alt+Shift+Up"),
    command("next_message", "Next message (Claude Code)", "Alt+Shift+Down"),
    command("read_cursor_line", "Read cursor line", "Ctrl+Shift+J"),
    command("read_word", "Read cursor word", "Ctrl+Shift+K"),
    command("read_character", "Read cursor character", "Ctrl+Shift+H"),
    command("repeat_last", "Repeat last announcement", "Ctrl+Shift+R"),
    differs("recent_1", "Read last line", "Alt+1", "RawCtrl+1"),
    differs("recent_2", "Read line 2 from the end", "Alt+2", "RawCtrl+2"),
    differs("recent_3", "Read line 3 from the end", "Alt+3", "RawCtrl+3"),
    differs("recent_4", "Read line 4 from the end", "Alt+4", "RawCtrl+4"),
    differs("recent_5", "Read line 5 from the end", "Alt+5", "RawCtrl+5"),
    differs("recent_6", "Read line 6 from the end", "Alt+6", "RawCtrl+6"),
    differs("recent_7", "Read line 7 from the end", "Alt+7", "RawCtrl+7"),
    differs("recent_8", "Read line 8 from the end", "Alt+8", "RawCtrl+8"),
    differs("recent_9", "Read line 9 from the end", "Alt+9", "RawCtrl+9"),
    differs("recent_10", "Read line 10 from the end", "Alt+0", "RawCtrl+0"),
    command("speak_output", "Speak output on or off", "Ctrl+Shift+S"),
    differs("interrupt", "Interrupt (send Control-C)", "Ctrl+Shift+X", "Ctrl+."),
    command("send_escape", "Send Escape", ""),
    command("send_shift_tab", "Send Shift+Tab", ""),
    command("remote_access", "Remote access on or off", ""),
    command("vi_mode", "Vi-style command line editing on or off", ""),
    command("announce_colors", "Announce colors on or off", ""),
    command("track_cursor", "Track the cursor on or off", ""),
    command("speak_symbols", "Process symbols inside AccessTerm on or off", ""),
    command("speak_bell", "Speak the bell on or off", ""),
    command("help", "Help", ""),
];

pub fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.name == name)
}

/// The shortcut a command has now: the one set in Settings, or its default.
pub fn current(name: &str) -> String {
    let Some(command) = find(name) else { return String::new() };
    settings::get().key_bindings.get(name).cloned().unwrap_or_else(|| command.default.to_string())
}

/// A menu item's text with its shortcut, which is what makes the shortcut work.
pub fn menu_label(name: &str, text: &str) -> String {
    let shortcut = current(name);
    if shortcut.is_empty() { text.to_string() } else { format!("{text}\t{shortcut}") }
}

/// A command's shortcut as it is said in a hint, its default if it has none now.
pub fn hint(name: &str) -> String {
    let shortcut = Some(current(name)).filter(|s| !s.is_empty()).or_else(|| find(name).map(|c| c.default.to_string()));
    Parts::parse(&shortcut.unwrap_or_default()).describe()
}

/// Whether a key pressed in the program input is one of the app's shortcuts, which the
/// program must not be sent.
pub fn is_bound(code: i32, ctrl: bool, alt: bool, shift: bool) -> bool {
    let Some(key) = token_for_code(code) else { return false };
    // The Control key itself: on the Mac, one with Command never gets as far as a program.
    let mac = cfg!(target_os = "macos");
    let pressed = Parts { ctrl: ctrl && !mac, control: ctrl && mac, alt, shift, key }.format();
    let bindings = settings::get().key_bindings;
    COMMANDS.iter().any(|c| {
        let shortcut = bindings.get(c.name).map(String::as_str).unwrap_or(c.default);
        !shortcut.is_empty() && Parts::parse(shortcut).format().eq_ignore_ascii_case(&pressed)
    })
}

// -- Shortcuts --------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parts {
    /// Ctrl, or Command on the Mac.
    pub ctrl: bool,
    /// The Mac's Control key; never set on Windows.
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    /// One of the tokens in `keys()`, or empty.
    pub key: String,
}

impl Parts {
    pub fn parse(shortcut: &str) -> Parts {
        let mut parts = Parts::default();
        let mut rest = shortcut.trim();
        loop {
            let lower = rest.to_ascii_lowercase();
            if let Some(stripped) = ["ctrl+", "control+"].iter().find_map(|p| lower.strip_prefix(p).map(|s| rest.len() - s.len())) {
                parts.ctrl = true;
                rest = &rest[stripped..];
            } else if lower.starts_with("rawctrl+") {
                parts.control = true;
                rest = &rest[8..];
            } else if lower.starts_with("alt+") {
                parts.alt = true;
                rest = &rest[4..];
            } else if lower.starts_with("shift+") {
                parts.shift = true;
                rest = &rest[6..];
            } else {
                break;
            }
        }
        parts.key = keys().into_iter().find(|(token, _)| token.eq_ignore_ascii_case(rest)).map(|(t, _)| t).unwrap_or_else(|| rest.to_string());
        parts
    }

    /// The shortcut as a menu writes it, modifiers in a fixed order.
    pub fn format(&self) -> String {
        if self.key.is_empty() {
            return String::new();
        }
        self.with_names(["Ctrl+", "RawCtrl+", "Alt+", "Shift+"], &self.key)
    }

    /// The shortcut as it is read out: "Ctrl+Shift+Page Up".
    pub fn describe(&self) -> String {
        if self.key.is_empty() {
            return "none".to_string();
        }
        let name = keys().into_iter().find(|(token, _)| *token == self.key).map(|(_, name)| name).unwrap_or_else(|| self.key.clone());
        let names = if cfg!(target_os = "macos") { ["Command+", "Control+", "Option+", "Shift+"] } else { ["Ctrl+", "RawCtrl+", "Alt+", "Shift+"] };
        self.with_names(names, &name)
    }

    fn with_names(&self, names: [&str; 4], key: &str) -> String {
        let held = [self.ctrl, self.control, self.alt, self.shift];
        let mut out: String = names.iter().zip(held).filter(|(_, held)| *held).map(|(name, _)| *name).collect();
        out.push_str(key);
        out
    }

    /// Why this cannot be a shortcut, if it cannot: a key that types needs Ctrl or Alt, and
    /// one that moves or edits needs a modifier, or it would stop doing that everywhere.
    /// Function keys may stand alone.
    pub fn problem(&self) -> Option<&'static str> {
        if self.key.is_empty() {
            return None;
        }
        let function_key = self.key.len() >= 2 && self.key.starts_with('F') && self.key[1..].chars().all(|c| c.is_ascii_digit());
        let types = self.key == "Space" || self.key.chars().count() == 1;
        let mac = cfg!(target_os = "macos");
        // Option types too, on the Mac: @ and # on some keyboards.
        if types && !self.ctrl && !self.control && (mac || !self.alt) {
            return Some(if mac {
                "Add Command or Control: on its own, or with Option or Shift only, this key types, and would stop typing."
            } else {
                "Add Ctrl or Alt: on its own, or with Shift only, this key types, and would stop typing."
            });
        }
        if !function_key && !self.ctrl && !self.control && !self.alt && !self.shift {
            return Some(if mac {
                "Add Command, Control, Option or Shift: on its own this key moves or edits, and would stop doing that."
            } else {
                "Add Ctrl, Alt or Shift: on its own this key moves or edits, and would stop doing that."
            });
        }
        None
    }
}

/// Every key a shortcut can use: the token menus understand, and its name.
pub fn keys() -> Vec<(String, String)> {
    let mut keys: Vec<(String, String)> = Vec::new();
    for c in 'A'..='Z' {
        keys.push((c.to_string(), c.to_string()));
    }
    for c in '0'..='9' {
        keys.push((c.to_string(), c.to_string()));
    }
    for n in 1..=12 {
        keys.push((format!("F{n}"), format!("F{n}")));
    }
    for (token, name) in [
        ("Up", "Up Arrow"),
        ("Down", "Down Arrow"),
        ("Left", "Left Arrow"),
        ("Right", "Right Arrow"),
        ("Home", "Home"),
        ("End", "End"),
        ("PgUp", "Page Up"),
        ("PgDn", "Page Down"),
        ("Ins", "Insert"),
        ("Del", "Delete"),
        ("Back", "Backspace"),
        ("Tab", "Tab"),
        ("Space", "Space"),
        (",", "Comma"),
        (".", "Period"),
        ("/", "Slash"),
        (";", "Semicolon"),
        ("'", "Apostrophe"),
        ("[", "Left Bracket"),
        ("]", "Right Bracket"),
        ("-", "Minus"),
        ("=", "Equals"),
        ("`", "Grave Accent"),
        ("\\", "Backslash"),
    ] {
        keys.push((token.to_string(), name.to_string()));
    }
    keys
}

/// The token for a key code from a key event.
fn token_for_code(code: i32) -> Option<String> {
    use wxdragon::prelude::*;
    let token = match code {
        c if (b'A' as i32..=b'Z' as i32).contains(&c) || (b'0' as i32..=b'9' as i32).contains(&c) => (c as u8 as char).to_string(),
        c if (b'a' as i32..=b'z' as i32).contains(&c) => (c as u8 as char).to_ascii_uppercase().to_string(),
        c if (WXK_F1..=WXK_F12).contains(&c) => format!("F{}", c - WXK_F1 + 1),
        WXK_UP | WXK_NUMPAD_UP => "Up".into(),
        WXK_DOWN | WXK_NUMPAD_DOWN => "Down".into(),
        WXK_LEFT | WXK_NUMPAD_LEFT => "Left".into(),
        WXK_RIGHT | WXK_NUMPAD_RIGHT => "Right".into(),
        WXK_HOME | WXK_NUMPAD_HOME => "Home".into(),
        WXK_END | WXK_NUMPAD_END => "End".into(),
        WXK_PAGEUP | WXK_NUMPAD_PAGEUP => "PgUp".into(),
        WXK_PAGEDOWN | WXK_NUMPAD_PAGEDOWN => "PgDn".into(),
        WXK_INSERT | WXK_NUMPAD_INSERT => "Ins".into(),
        WXK_DELETE | WXK_NUMPAD_DELETE => "Del".into(),
        WXK_BACK => "Back".into(),
        WXK_TAB | WXK_NUMPAD_TAB => "Tab".into(),
        WXK_SPACE => "Space".into(),
        c if (0x21..0x7f).contains(&c) => (c as u8 as char).to_string(),
        _ => return None,
    };
    Some(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_round_trip() {
        let p = Parts::parse("ctrl+shift+v");
        assert_eq!(p, Parts { ctrl: true, shift: true, key: "V".into(), ..Parts::default() });
        assert_eq!(p.format(), "Ctrl+Shift+V");
        assert_eq!(Parts::parse("Shift+Ins").describe(), "Shift+Insert");
        assert!(Parts::parse("Shift+Ins").problem().is_none());
        assert_eq!(Parts::parse("Alt+0").format(), "Alt+0");
        assert_eq!(Parts::parse("Ctrl+,").format(), "Ctrl+,");
        assert_eq!(Parts::parse("").format(), "");
        assert!(Parts::parse("Shift+V").problem().is_some());
        assert!(Parts::parse("F5").problem().is_none());
        assert!(Parts::parse("Ctrl+V").problem().is_none());
        assert_eq!(Parts::parse("rawctrl+shift+tab").format(), "RawCtrl+Shift+Tab");
        assert!(Parts::parse("RawCtrl+1").problem().is_none());
    }

    /// A menu item whose name is not here would quietly have no key.
    #[test]
    fn every_menu_shortcut_name_is_a_command() {
        let source = include_str!("app.rs");
        let names = regex::Regex::new(r#"k\("([a-z_]+)""#).unwrap();
        let mut count = 0;
        for caps in names.captures_iter(source) {
            assert!(find(&caps[1]).is_some(), "menu uses unknown command {}", &caps[1]);
            count += 1;
        }
        assert!(count > 30, "only {count} menu items found");
        for n in 1..=10 {
            assert!(find(&format!("recent_{n}")).is_some());
        }
    }

    #[test]
    fn defaults_are_unique_and_valid() {
        let mut seen = std::collections::HashSet::new();
        for c in COMMANDS {
            let p = Parts::parse(c.default);
            assert_eq!(p.format(), c.default, "{} default is not in canonical form", c.name);
            if !c.default.is_empty() {
                assert!(seen.insert(c.default), "{} shares {}", c.name, c.default);
                assert!(keys().iter().any(|(t, _)| *t == p.key), "{}: unknown key {}", c.name, p.key);
            }
        }
    }
}
