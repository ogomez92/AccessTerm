//! Which shell to start, how, and the integration that makes zsh report where commands start
//! and end -- without anyone editing their dotfiles. The Mac's counterpart of src/shell.rs.
//!
//! zsh is started with ZDOTDIR pointing at a folder of AccessTerm's, whose .zshenv
//! (integration.zsh) hands ZDOTDIR straight back, so the user's own files run as usual, and
//! then adds what the PowerShell integration adds on Windows: the OSC 133 markers around the
//! prompt, the command and its output, the folder, and Tab completion handed back to the
//! command line (OSC 7770).

use std::ffi::CStr;
use std::path::{Path, PathBuf};

use objc2_foundation::NSLocale;

use crate::settings;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
const INTEGRATION: &str = include_str!("integration.zsh");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShellKind {
    Zsh,
    Other,
}

impl ShellKind {
    /// Whether Tab at its prompt hands the completed line back, by the integration.
    pub fn hands_back_lines(self) -> bool {
        self == ShellKind::Zsh
    }

    /// Whether its prompt reads whole lines, and nothing says when a program is running. Shells
    /// here edit their own line, key by key.
    pub fn prompt_reads_lines(self) -> bool {
        false
    }
}

pub struct ShellCommand {
    pub command_line: String,
    pub kind: ShellKind,
    pub display_name: String,
}

/// A program by name, on PATH or where Homebrew puts them: an app started from the Finder has
/// only the system's own folders on its PATH.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .chain(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(PathBuf::from))
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// The shell the user's account has.
fn login_shell() -> PathBuf {
    let from_account = unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() || (*entry).pw_shell.is_null() {
            None
        } else {
            CStr::from_ptr((*entry).pw_shell).to_str().ok().map(PathBuf::from)
        }
    };
    from_account.filter(|p| p.is_file()).unwrap_or_else(|| PathBuf::from("/bin/zsh"))
}

fn is_named(path: &Path, name: &str) -> bool {
    path.file_name().is_some_and(|n| n == name)
}

/// The shells offered in the menu: (setting value, label), for those that are installed. The
/// account's own comes first: it is what an empty setting means.
pub fn available_shells() -> Vec<(&'static str, &'static str)> {
    let mut shells = vec![("zsh", "zsh"), ("bash", "bash")];
    if find_on_path("fish").is_some() {
        shells.push(("fish", "fish"));
    }
    let login = login_shell();
    if let Some(index) = shells.iter().position(|(name, _)| is_named(&login, name)) {
        shells[..=index].rotate_right(1);
    }
    shells
}

fn quoted(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"))
}

/// The command line to start, from the setting: "zsh", "bash", "fish", or a command line of
/// the user's own.
pub fn shell_command() -> ShellCommand {
    shell_command_named(&settings::get().shell)
}

/// The command line for a shell named as the setting names it, or for a command line; empty
/// for the account's own. The command line's --shell uses this.
pub fn shell_command_named(name: &str) -> ShellCommand {
    let login = login_shell();
    let name = name.trim();
    let program = match name {
        "" => Some(login),
        "zsh" | "bash" | "fish" => Some(if is_named(&login, name) { login } else { find_on_path(name).unwrap_or_else(|| Path::new("/bin").join(name)) }),
        other if Path::new(other).is_file() => Some(PathBuf::from(other)),
        _ => None,
    };
    let Some(program) = program else {
        return ShellCommand { command_line: name.to_string(), kind: ShellKind::Other, display_name: name.to_string() };
    };
    ShellCommand {
        // A login shell, as every terminal's is on a Mac: that is what sets up PATH.
        command_line: format!("{} -l", quoted(&program)),
        kind: if is_named(&program, "zsh") { ShellKind::Zsh } else { ShellKind::Other },
        display_name: program.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
    }
}

/// The user's language and region as a locale programs can use, in UTF-8.
fn locale() -> String {
    let name = NSLocale::currentLocale().localeIdentifier().to_string();
    let name = format!("{}.UTF-8", name.split('@').next().unwrap_or_default());
    if Path::new("/usr/share/locale").join(&name).is_dir() { name } else { "en_US.UTF-8".into() }
}

/// The environment a shell of this kind starts with: ours, plus what makes screen-reader-
/// friendly tools behave that way.
pub fn environment_for(kind: ShellKind) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .filter(|(k, _)| !matches!(k.as_str(), "LINES" | "COLUMNS" | "TERM_SESSION_ID" | "ACCESSTERM_USER_ZDOTDIR"))
        .collect();
    let mut set = |key: &str, value: &str| {
        env.retain(|(k, _)| k != key);
        env.push((key.to_string(), value.to_string()));
    };
    set("TERM", "xterm-256color");
    set("TERM_PROGRAM", "AccessTerm");
    set("TERM_PROGRAM_VERSION", VERSION);
    set("COLORTERM", "truecolor");
    // Claude Code: flat, labeled, no redraws.
    set("CLAUDE_AX_SCREEN_READER", "1");
    // GitHub CLI: numbered prompts instead of arrow menus, no spinner.
    set("GH_ACCESSIBLE_PROMPTER", "1");
    set("GH_ACCESSIBLE_COLORS", "1");
    set("GH_SPINNER_DISABLED", "1");
    // An app started from the Finder has no language set, and programs would fall back to
    // plain ASCII.
    if ["LANG", "LC_ALL", "LC_CTYPE"].iter().all(|k| std::env::var_os(k).is_none()) {
        set("LANG", &locale());
    }
    if kind == ShellKind::Zsh {
        if let Some(folder) = prepare_integration() {
            if let Ok(own) = std::env::var("ZDOTDIR") {
                set("ACCESSTERM_USER_ZDOTDIR", &own);
            }
            set("ZDOTDIR", &folder.to_string_lossy());
        }
    }
    env
}

/// The web view keeps its own folders on a Mac.
pub fn use_own_webview_folder(_: &Path) {}

/// Where a new terminal starts, by the setting: its home, the folder the terminal it was
/// opened from is in, or a folder of the user's choosing. One that is gone means home.
pub fn new_terminal_dir(current: Option<PathBuf>) -> PathBuf {
    use settings::NewTabFolder;
    let s = settings::get();
    let chosen = match s.new_tab_folder {
        NewTabFolder::Home => None,
        NewTabFolder::Current => current,
        NewTabFolder::Custom => Some(PathBuf::from(s.new_tab_custom_folder.trim())).filter(|p| !p.as_os_str().is_empty()),
    };
    chosen.filter(|p| p.is_dir()).unwrap_or_else(home_dir)
}

/// Where every terminal starts: the user's home.
pub fn home_dir() -> PathBuf {
    std::env::home_dir().filter(|p| p.is_dir()).unwrap_or_else(|| PathBuf::from("/"))
}

/// Writes the integration and returns the folder it is in, or None if it could not be written
/// -- in which case zsh starts without it and the transcript is one unstructured block.
fn prepare_integration() -> Option<PathBuf> {
    let folder = settings::app_data_dir().join("shell");
    std::fs::create_dir_all(&folder).ok()?;
    std::fs::write(folder.join(".zshenv"), INTEGRATION).ok()?;
    Some(folder)
}

/// The commands in the shell's history, oldest first, for Up and Down at the prompt.
pub fn load_history(kind: ShellKind) -> Vec<String> {
    if kind != ShellKind::Zsh {
        return Vec::new();
    }
    let folder = std::env::var_os("ZDOTDIR").map(PathBuf::from).unwrap_or_else(home_dir);
    let file = std::env::var_os("HISTFILE").map(PathBuf::from).unwrap_or_else(|| folder.join(".zsh_history"));
    let mut history = std::fs::read(file).map(|bytes| parse_history(&bytes)).unwrap_or_default();
    let keep = 5000;
    if history.len() > keep {
        history.drain(..history.len() - keep);
    }
    history
}

/// zsh's history file: a command a line, with a time in front (": 1766300000:0;ls") when
/// EXTENDED_HISTORY is on. A command of several lines has a backslash before each line break,
/// and is left out: the command line is one line. Some bytes, those of accented letters
/// among them, are written as 0x83 and the byte with a bit flipped.
fn parse_history(bytes: &[u8]) -> Vec<String> {
    let mut plain = Vec::with_capacity(bytes.len());
    let mut rest = bytes.iter();
    while let Some(&byte) = rest.next() {
        plain.push(if byte == 0x83 { rest.next().map_or(byte, |b| b ^ 0x20) } else { byte });
    }
    let text = String::from_utf8_lossy(&plain);
    let mut out: Vec<String> = Vec::new();
    let mut continuing = false;
    for line in text.lines() {
        let several = std::mem::replace(&mut continuing, line.ends_with('\\'));
        if several || continuing {
            continue;
        }
        let command = line
            .strip_prefix(": ")
            .and_then(|l| l.split_once(';'))
            .filter(|(time, _)| time.chars().all(|c| c.is_ascii_digit() || c == ':'))
            .map_or(line, |(_, command)| command)
            .trim_end();
        if !command.is_empty() && out.last().map(String::as_str) != Some(command) {
            out.push(command.to_string());
        }
    }
    out
}

/// A paste of several lines as a script for the shell: its file name, what goes in it, and
/// the command that runs it from `folder`. None for a shell AccessTerm does not know.
pub fn paste_script(kind: ShellKind, folder: &Path, sequence: usize, lines: &str) -> Option<(PathBuf, Vec<u8>, String)> {
    if kind != ShellKind::Zsh {
        return None;
    }
    let file = folder.join(format!("paste-{sequence}.zsh"));
    // Read in by this shell, not run by another, so what it sets stays set.
    let command = format!("source {}", quoted(&file));
    Some((file, lines.as_bytes().to_vec(), command))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_plain_extended_and_accented() {
        assert_eq!(parse_history(b"ls\nls\ngit status\n"), ["ls", "git status"]);
        assert_eq!(parse_history(b": 1766300000:0;ls -la\n: 1766300001:12;for i in 1 2\\\ndo echo $i\\\ndone\n: 1766300002:0;pwd\n"), ["ls -la", "pwd"]);
        // "Ã" is c3 83, and zsh writes that 83 as 83 a3.
        assert_eq!(parse_history(b"echo \xc3\x83\xa3\n"), ["echo \u{c3}"]);
        assert_eq!(parse_history(b": not a time;x\n"), [": not a time;x"]);
    }

    #[test]
    fn shells_by_name_and_by_command_line() {
        let zsh = shell_command_named("zsh");
        assert_eq!(zsh.kind, ShellKind::Zsh);
        assert!(zsh.command_line.ends_with("zsh' -l"), "{}", zsh.command_line);
        assert_eq!(shell_command_named("/bin/bash").command_line, "'/bin/bash' -l");
        let own = shell_command_named("ssh somewhere");
        assert_eq!((own.command_line.as_str(), own.kind), ("ssh somewhere", ShellKind::Other));
    }

    #[test]
    fn shells_get_a_terminal_and_a_language() {
        let env = environment_for(ShellKind::Other);
        let get = |name: &str| env.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
        assert_eq!(get("TERM"), Some("xterm-256color"));
        assert_eq!(get("TERM_PROGRAM"), Some("AccessTerm"));
        assert!(["LANG", "LC_ALL", "LC_CTYPE"].iter().any(|k| get(k).is_some()));
    }
}
