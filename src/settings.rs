//! The settings remembered between launches, in settings.json beside accessterm.exe (see app_data_dir). Every
//! other setting (Speak Output, for one) is per launch, as on the Mac.

use std::cell::RefCell;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::narrator::Indentation;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Narrate full-screen programs by cursor position. Off, they are spoken as rows change.
    pub track_cursor: bool,
    /// Say every symbol by name when announcing the cursor, for programming.
    pub speak_symbols: bool,
    /// Say "Attention" for the bell in a full-screen program.
    pub speak_bell_in_full_screen: bool,
    /// What the bell sounds like: a .wav in the sounds folder, "" for the Windows beep, or
    /// "none" (see sounds.rs).
    pub bell_sound: String,
    pub indentation: Indentation,
    /// A run of this many identical symbols or more is said as a count. 0 is off.
    pub repeat_threshold: usize,
    /// vi-style modal editing on the command line.
    pub vi_command_line: bool,
    /// Name the colours in new output as it is spoken: "(red) error".
    pub announce_colors: bool,
    /// The shell to start: "pwsh", "powershell", "cmd", or a full command line.
    pub shell: String,
    /// Trim the oldest lines when the transcript grows past `auto_clear_limit` characters.
    pub auto_clear: bool,
    pub auto_clear_limit: usize,
    /// In a program that is not full screen, Up and Down through a menu say only the item
    /// that became selected, not every line the program redrew.
    pub track_selection: bool,
    /// Say the new prompt when a command finishes.
    pub speak_prompt: bool,
    /// End each spoken line that has no punctuation of its own with a period, so lines are
    /// heard as lines and not run together.
    pub add_periods: bool,
    /// Lines these match become headings in the output review.
    pub keywords: Vec<crate::review::Keyword>,
    /// Take progress bars and line drawing out of the output review.
    pub review_strip_drawing: bool,
    pub review_keep_blank_lines: bool,
    /// Take dates and times out of the output review.
    pub review_strip_timestamps: bool,
    pub review_show_line_numbers: bool,
    /// The most lines the output review keeps, the newest; 0 for all.
    pub review_max_lines: usize,
    /// The heading level commands become in the output review; 0 for none.
    pub review_command_level: u8,
    /// The heading level a turn inside a command (a Claude Code question) becomes; 0 for none.
    pub review_turn_level: u8,
    /// In the output review, each command and turn is a region that says where it ends,
    /// with a separator after it.
    pub review_mark_sections: bool,
    /// In the output review, a separator wherever the colour of the lines changes.
    pub review_separate_colors: bool,
    /// Shortcuts changed from their defaults, by command name; empty for none.
    pub key_bindings: std::collections::BTreeMap<String, String>,
    /// Where new tabs and windows start.
    pub new_tab_folder: NewTabFolder,
    /// The folder for NewTabFolder::Custom.
    pub new_tab_custom_folder: String,
    /// A digit typed on an empty command line goes straight to a program that reads single
    /// keys (a "press 1 to 5" menu), instead of waiting for Enter.
    pub direct_number_keys: bool,
    /// Remote access: the terminals, from a browser on another computer or a phone.
    pub remote: RemoteSettings,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub struct RemoteSettings {
    pub enabled: bool,
    pub username: String,
    /// The password as a PBKDF2 hash (PHC string), never the password itself.
    pub password_hash: String,
    pub port: u16,
    /// The network adapters, by name, it listens on. Nothing else can reach it.
    pub interfaces: Vec<String>,
    /// A certificate and key of your own (PEM), such as `tailscale cert` makes; empty for
    /// the one AccessTerm makes for itself.
    pub cert_file: String,
    pub key_file: String,
}

impl Default for RemoteSettings {
    fn default() -> Self {
        RemoteSettings {
            enabled: false,
            username: String::new(),
            password_hash: String::new(),
            port: 7443,
            interfaces: Vec::new(),
            cert_file: String::new(),
            key_file: String::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NewTabFolder {
    /// The user's home folder.
    Home,
    /// The folder the terminal it was opened from is in.
    Current,
    /// new_tab_custom_folder.
    Custom,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            track_cursor: true,
            speak_symbols: true,
            speak_bell_in_full_screen: false,
            bell_sound: String::new(),
            indentation: Indentation::Spoken,
            repeat_threshold: 4,
            vi_command_line: false,
            announce_colors: false,
            shell: String::new(),
            auto_clear: true,
            auto_clear_limit: 100_000,
            track_selection: true,
            speak_prompt: true,
            add_periods: true,
            keywords: Vec::new(),
            review_strip_drawing: true,
            review_keep_blank_lines: true,
            review_strip_timestamps: true,
            review_show_line_numbers: false,
            review_max_lines: 0,
            review_command_level: 1,
            review_turn_level: 1,
            review_mark_sections: true,
            review_separate_colors: false,
            key_bindings: std::collections::BTreeMap::new(),
            new_tab_folder: NewTabFolder::Current,
            new_tab_custom_folder: String::new(),
            direct_number_keys: true,
            remote: RemoteSettings::default(),
        }
    }
}

/// Where AccessTerm keeps what it writes: beside accessterm.exe, so the folder is the whole
/// program and its settings, and can be copied or carried anywhere (portable). Where that
/// folder cannot be written to (under Program Files, say), %APPDATA%\AccessTerm instead.
pub fn app_data_dir() -> PathBuf {
    static DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        if cfg!(target_os = "macos") {
            return mac_data_dir();
        }
        let roaming = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("AccessTerm");
        let Some(beside) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(PathBuf::from)) else { return roaming };
        if !writable(&beside) {
            return roaming;
        }
        // Settings saved before AccessTerm was portable come along the first time.
        let (old, new) = (roaming.join("settings.json"), beside.join("settings.json"));
        if !new.exists() && old.exists() {
            let _ = std::fs::copy(&old, &new);
        }
        beside
    })
    .clone()
}

/// On the Mac an app does not write in its own folder: ~/Library/Application Support has one for
/// it. Not "AccessTerm", which is the folder of the Mac app of that name.
/// ACCESSTERM_DATA_DIR puts it elsewhere, for trying things without touching the real one.
fn mac_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("ACCESSTERM_DATA_DIR") {
        return PathBuf::from(dir);
    }
    std::env::home_dir().unwrap_or_else(std::env::temp_dir).join("Library/Application Support/AccessTerm Rust")
}

fn writable(dir: &std::path::Path) -> bool {
    let probe = dir.join(format!(".accessterm-write-test-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

fn path() -> PathBuf {
    app_data_dir().join("settings.json")
}

thread_local! {
    static SETTINGS: RefCell<Settings> = RefCell::new(load());
}

fn load() -> Settings {
    std::fs::read_to_string(path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

/// The current settings.
pub fn get() -> Settings {
    SETTINGS.with(|s| s.borrow().clone())
}

/// Changes the settings and saves them.
pub fn update(change: impl FnOnce(&mut Settings)) {
    SETTINGS.with(|s| {
        let mut s = s.borrow_mut();
        change(&mut s);
        let _ = std::fs::create_dir_all(app_data_dir());
        if let Ok(json) = serde_json::to_string_pretty(&*s) {
            // With remote access set up, the file holds the password's hash: only this user
            // may read it, or change it to let someone else in.
            if !s.remote.password_hash.is_empty() {
                if !path().exists() {
                    let _ = std::fs::write(path(), b"");
                }
                crate::acl::restrict_to_owner(&path());
            }
            let _ = std::fs::write(path(), json);
        }
    });
}
