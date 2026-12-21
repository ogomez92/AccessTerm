//! Which shell to start, how, and the integration that makes it report where commands start
//! and end -- without anyone editing their profile.
//!
//! On the Mac, zsh was pointed at a ZDOTDIR of the app's own that sourced the user's dotfiles
//! and then added hooks. PowerShell's equivalent: start it with -NoExit -Command, which runs
//! the user's profile as usual and then the integration script, and leaves the shell
//! interactive. The script wraps the prompt function (whatever the profile made it) and
//! PSReadLine's line reader, and adds:
//!
//! - OSC 133 markers: A before the prompt, B where the command is typed, C when it starts
//!   running, and D with its exit code when it finishes.
//! - Tab completion reported back as OSC 7770 (the cursor, the completed line, and the
//!   candidates, base64 encoded), with PSReadLine's own buffer then emptied, so the line comes
//!   home to the app's command line instead of stranding in a buffer no screen reader reviews.
//!
//! The script is loaded with Invoke-Expression rather than as a .ps1 file, so it runs under
//! any execution policy without changing it.

use std::path::{Path, PathBuf};

use crate::settings;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShellKind {
    PowerShell,
    Cmd,
    Other,
}

impl ShellKind {
    /// Whether Tab at its prompt hands the completed line back, by the integration.
    pub fn hands_back_lines(self) -> bool {
        self == ShellKind::PowerShell
    }

    /// Whether its prompt reads whole lines, and nothing says when a program is running: the
    /// Command Prompt.
    pub fn prompt_reads_lines(self) -> bool {
        self == ShellKind::Cmd
    }
}

pub struct ShellCommand {
    pub command_line: String,
    pub kind: ShellKind,
    pub display_name: String,
}

/// A program on PATH, by file name: the PATH a new shell gets, so something installed since
/// AccessTerm started is found. App execution aliases (how the Store installs pwsh) are
/// reparse points that `exists` does not see, so the link itself is looked for.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = registry_environment()
        .into_iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .map(|(_, v)| std::ffi::OsString::from(v))
        .or_else(|| std::env::var_os("PATH"))?;
    for dir in std::env::split_paths(&path) {
        let candidate = dir.join(name);
        if std::fs::symlink_metadata(&candidate).is_ok() {
            return Some(candidate);
        }
    }
    None
}

fn system32(name: &str) -> PathBuf {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join(name)
}

fn powershell_5() -> PathBuf {
    let path = system32(r"WindowsPowerShell\v1.0\powershell.exe");
    if path.exists() { path } else { PathBuf::from("powershell.exe") }
}

/// The shells offered in the menu: (setting value, label), for those that are installed.
pub fn available_shells() -> Vec<(&'static str, &'static str)> {
    let mut shells = Vec::new();
    if find_on_path("pwsh.exe").is_some() {
        shells.push(("pwsh", "PowerShell 7 (pwsh)"));
    }
    shells.push(("powershell", "Windows PowerShell"));
    shells.push(("cmd", "Command Prompt"));
    if system32("wsl.exe").exists() {
        shells.push(("wsl", "WSL (Linux)"));
    }
    shells
}

fn quote_if_needed(path: &Path) -> String {
    let s = path.to_string_lossy();
    if s.contains(' ') { format!("\"{s}\"") } else { s.into_owned() }
}

/// The command line to start, from the setting: "pwsh", "powershell", "cmd", "wsl", or a
/// command line of the user's own.
pub fn shell_command() -> ShellCommand {
    shell_command_named(&settings::get().shell)
}

/// The command line for a shell named as the setting names it, or for a command line; empty
/// for the default. The command line's --shell uses this.
pub fn shell_command_named(name: &str) -> ShellCommand {
    let mut setting = name.trim().to_string();
    if setting.eq_ignore_ascii_case("powershell7") || setting.eq_ignore_ascii_case("pwsh.exe") {
        setting = "pwsh".into();
    }
    if setting.is_empty() {
        setting = if find_on_path("pwsh.exe").is_some() { "pwsh".into() } else { "powershell".into() };
    }
    let setting = match setting.to_ascii_lowercase().as_str() {
        "pwsh" | "powershell" | "cmd" | "wsl" => setting.to_ascii_lowercase(),
        "powershell.exe" => "powershell".into(),
        "cmd.exe" => "cmd".into(),
        "wsl.exe" => "wsl".into(),
        _ => setting,
    };
    let script = prepare_integration();
    let load = |exe: PathBuf, name: &str| -> ShellCommand {
        let command_line = match &script {
            Some(script) => {
                let quoted = script.to_string_lossy().replace('\'', "''");
                format!(
                    "{} -NoLogo -NoExit -Command \"Invoke-Expression ([System.IO.File]::ReadAllText('{quoted}'))\"",
                    quote_if_needed(&exe)
                )
            }
            None => format!("{} -NoLogo", quote_if_needed(&exe)),
        };
        ShellCommand { command_line, kind: ShellKind::PowerShell, display_name: name.into() }
    };
    match setting.as_str() {
        "pwsh" => match find_on_path("pwsh.exe") {
            Some(exe) => load(exe, "PowerShell 7"),
            None => load(powershell_5(), "Windows PowerShell"),
        },
        "powershell" => load(powershell_5(), "Windows PowerShell"),
        "cmd" => ShellCommand {
            command_line: quote_if_needed(&system32("cmd.exe")),
            kind: ShellKind::Cmd,
            display_name: "Command Prompt".into(),
        },
        "wsl" => ShellCommand {
            command_line: quote_if_needed(&system32("wsl.exe")),
            kind: ShellKind::Other,
            display_name: "WSL".into(),
        },
        other => ShellCommand { command_line: other.to_string(), kind: ShellKind::Other, display_name: other.to_string() },
    }
}

/// The environment the shell starts with: the system's and the user's variables as they are
/// now, over ours, plus what makes screen-reader-friendly tools behave that way.
pub fn environment() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| {
            let k = k.to_uppercase();
            k != "LINES" && k != "COLUMNS"
        })
        .collect();
    // AccessTerm's own web view folder is not the shell's: a program started from it that
    // uses WebView2 too would otherwise share it. The shell gets what was there before.
    env.retain(|(k, _)| !k.eq_ignore_ascii_case(WEBVIEW2_FOLDER));
    if let Some(Some(original)) = INHERITED_WEBVIEW2_FOLDER.get() {
        env.push((WEBVIEW2_FOLDER.to_string(), original.clone()));
    }
    let mut set = |key: &str, value: &str| {
        env.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
        env.push((key.to_string(), value.to_string()));
    };
    for (key, value) in registry_environment() {
        set(&key, &value);
    }
    set("TERM_PROGRAM", "AccessTerm");
    set("TERM_PROGRAM_VERSION", VERSION);
    set("COLORTERM", "truecolor");
    // Claude Code: flat, labeled, no redraws.
    set("CLAUDE_AX_SCREEN_READER", "1");
    // GitHub CLI: numbered prompts instead of arrow menus, no spinner.
    set("GH_ACCESSIBLE_PROMPTER", "1");
    set("GH_ACCESSIBLE_COLORS", "1");
    set("GH_SPINNER_DISABLED", "1");
    env
}

/// The environment a fresh sign-in would get, read from the registry now: the system's
/// variables and the user's, PATH being the system's followed by the user's, %VARS% expanded.
/// The environment AccessTerm inherited is a copy taken when it (or whatever started it)
/// started, so a program installed since, which put itself on the user's PATH, is missing
/// from it. Windows Terminal reads this afresh for each new tab too. Empty if it can't be had.
fn registry_environment() -> Vec<(String, String)> {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{TOKEN_DUPLICATE, TOKEN_QUERY};
    use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let mut vars = Vec::new();
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY | TOKEN_DUPLICATE, &mut token) == 0 {
            return vars;
        }
        let mut block: *mut std::ffi::c_void = std::ptr::null_mut();
        let ok = CreateEnvironmentBlock(&mut block, token, 0);
        CloseHandle(token);
        if ok == 0 || block.is_null() {
            return vars;
        }
        // NAME=value strings, each ending in a NUL, the last followed by another.
        let mut entry = block as *const u16;
        loop {
            let mut len = 0;
            while *entry.add(len) != 0 {
                len += 1;
            }
            if len == 0 {
                break;
            }
            let text = String::from_utf16_lossy(std::slice::from_raw_parts(entry, len));
            // A name can start with '=' (the per-drive folders), so the split is after it.
            if let Some(eq) = text.char_indices().skip(1).find(|&(_, c)| c == '=').map(|(i, _)| i) {
                vars.push((text[..eq].to_string(), text[eq + 1..].to_string()));
            }
            entry = entry.add(len + 1);
        }
        DestroyEnvironmentBlock(block);
    }
    vars
}

/// The environment a shell of this kind starts with.
pub fn environment_for(kind: ShellKind) -> Vec<(String, String)> {
    if kind == ShellKind::Cmd { with_cmd_prompt(environment()) } else { environment() }
}

const WEBVIEW2_FOLDER: &str = "WEBVIEW2_USER_DATA_FOLDER";
static INHERITED_WEBVIEW2_FOLDER: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// Points AccessTerm's own web view (the output review) at its folder, so its cache stays
/// with the program, and remembers what the variable was, for the shells it starts. A folder
/// the user chose is kept. Call once, at start, while this is the only thread.
pub fn use_own_webview_folder(folder: &std::path::Path) {
    let original = std::env::var(WEBVIEW2_FOLDER).ok();
    let _ = INHERITED_WEBVIEW2_FOLDER.set(original.clone());
    if original.is_none() {
        unsafe { std::env::set_var(WEBVIEW2_FOLDER, folder) };
    }
}

/// The Command Prompt's environment: its PROMPT (the user's, or cmd's own $P$G) with the folder
/// reported in front of it, unseen, so a new tab can start where this one is.
pub fn with_cmd_prompt(mut env: Vec<(String, String)>) -> Vec<(String, String)> {
    let current = env.iter().find(|(k, _)| k.eq_ignore_ascii_case("PROMPT")).map(|(_, v)| v.clone());
    let prompt = current.filter(|p| !p.is_empty()).unwrap_or_else(|| "$P$G".into());
    env.retain(|(k, _)| !k.eq_ignore_ascii_case("PROMPT"));
    env.push(("PROMPT".into(), format!("$E]9;9;$P$E\\{prompt}")));
    env
}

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

/// Where every terminal starts: the user's home, as Windows Terminal's do.
pub fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\"))
}

/// Writes the integration script and returns its path, or None if it could not be written --
/// in which case the shell starts without it and the transcript is one unstructured block.
fn prepare_integration() -> Option<PathBuf> {
    let dir = settings::app_data_dir().join("shell");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join("integration.ps1");
    std::fs::write(&path, INTEGRATION).ok()?;
    Some(path)
}

/// PSReadLine's history file, which Up and Down at the prompt read from.
pub fn history_file() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(appdata).join(r"Microsoft\Windows\PowerShell\PSReadLine\ConsoleHost_history.txt"))
}

/// A paste of several lines as a script for the shell: its file, what goes in it, and the
/// command that runs it. None for a shell AccessTerm does not know.
pub fn paste_script(kind: ShellKind, folder: &Path, sequence: usize, lines: &str) -> Option<(PathBuf, Vec<u8>, String)> {
    match kind {
        ShellKind::PowerShell => {
            let file = folder.join(format!("paste-{sequence}.ps1"));
            let quoted = file.to_string_lossy().replace('\'', "''");
            let command = format!("Invoke-Expression (Get-Content -Raw -LiteralPath '{quoted}')");
            Some((file, format!("\u{FEFF}{lines}").into_bytes(), command))
        }
        ShellKind::Cmd => {
            let file = folder.join(format!("paste-{sequence}.cmd"));
            let command = format!("call \"{}\"", file.to_string_lossy());
            Some((file, lines.replace('\n', "\r\n").into_bytes(), command))
        }
        ShellKind::Other => None,
    }
}

/// The commands in PSReadLine's history, oldest first, with commands that span several lines
/// (saved with a backtick at the end of each line but the last) left out: the command line is
/// one line.
pub fn load_history(kind: ShellKind) -> Vec<String> {
    if kind != ShellKind::PowerShell {
        return vec![];
    }
    let Some(path) = history_file() else { return vec![] };
    let Ok(bytes) = std::fs::read(&path) else { return vec![] };
    let text = String::from_utf8_lossy(&bytes);
    let mut out: Vec<String> = Vec::new();
    let mut continuing = false;
    for line in text.lines() {
        let multi = line.ends_with('`');
        if continuing || multi {
            continuing = multi;
            continue;
        }
        let line = line.trim_end();
        if line.is_empty() {
            continue;
        }
        if out.last().map(String::as_str) != Some(line) {
            out.push(line.to_string());
        }
    }
    let keep = 5000;
    if out.len() > keep {
        out.drain(..out.len() - keep);
    }
    out
}

/// Rewritten on every launch, so a change here reaches an existing install. Written for
/// Windows PowerShell 5.1 as well as PowerShell 7: no `e escapes, no ternaries.
pub const INTEGRATION: &str = r#"# Written by AccessTerm on every launch. Edits here are overwritten -- edit your own
# profile instead, which has already run by the time this does.

if (-not $global:__AccessTermLoaded) {
    $global:__AccessTermLoaded = $true
    $global:__AccessTermEsc = [char]27
    $global:__AccessTermBel = [char]7
    $global:__AccessTermRunning = $false

    function global:__AccessTermOsc([string]$body) {
        [Console]::Write($global:__AccessTermEsc + ']' + $body + $global:__AccessTermBel)
    }

    try { Import-Module PSReadLine -ErrorAction Stop } catch {}

    # The prompt, whatever the profile made it, between the A and B markers, with D for the
    # command that just finished in front. D only follows a command that ran: the first
    # prompt of the session, or Enter on an empty line, has nothing to report.
    $global:__AccessTermPrompt = $function:prompt
    function global:prompt {
        $ok = $?
        $code = 0
        if (-not $ok) {
            if (($global:LASTEXITCODE -is [int]) -and ($global:LASTEXITCODE -ne 0)) { $code = $global:LASTEXITCODE } else { $code = 1 }
        }
        $out = ''
        if ($global:__AccessTermRunning) {
            $out += $global:__AccessTermEsc + ']133;D;' + $code + $global:__AccessTermBel
            $global:__AccessTermRunning = $false
        }
        # The folder, for a new tab that starts where this one is. The file system's, even
        # when the location is the registry or another drive provider.
        try {
            $folder = $executionContext.SessionState.Path.CurrentFileSystemLocation.ProviderPath
            if ($folder) { $out += $global:__AccessTermEsc + ']9;9;' + $folder + $global:__AccessTermBel }
        } catch {}
        $out += $global:__AccessTermEsc + ']133;A' + $global:__AccessTermBel
        $text = $null
        if ($global:__AccessTermPrompt) { $text = & $global:__AccessTermPrompt }
        if ($null -eq $text) { $text = 'PS ' + $executionContext.SessionState.Path.CurrentLocation + '> ' }
        $out += (@($text) -join '')
        $out += $global:__AccessTermEsc + ']133;B' + $global:__AccessTermBel
        $out
    }

    # C, when a command starts running: after the line has been read, with the cursor on
    # the row below the one it was typed on.
    if (Get-Command PSConsoleHostReadLine -ErrorAction SilentlyContinue) {
        $global:__AccessTermReadLine = $function:PSConsoleHostReadLine
        function global:PSConsoleHostReadLine {
            $line = & $global:__AccessTermReadLine
            if (-not [string]::IsNullOrWhiteSpace($line)) {
                $global:__AccessTermRunning = $true
                __AccessTermOsc '133;C'
            }
            $line
        }
    } else {
        function global:PSConsoleHostReadLine {
            $line = [Console]::ReadLine()
            if (-not [string]::IsNullOrWhiteSpace($line)) {
                $global:__AccessTermRunning = $true
                __AccessTermOsc '133;C'
            }
            $line
        }
    }

    if (Get-Module PSReadLine) {
        # Screen reader mode draws the line plainly, and inline predictions would draw text
        # after the cursor that nobody typed. Both only for terminals AccessTerm runs.
        try { Set-PSReadLineOption -EnableScreenReaderMode:$true -ErrorAction Stop } catch {}
        try { Set-PSReadLineOption -PredictionSource None -ErrorAction Stop } catch {}

        Set-PSReadLineKeyHandler -Chord Tab -BriefDescription 'AccessTermComplete' -ScriptBlock {
            $line = $null
            $cursor = $null
            [Microsoft.PowerShell.PSConsoleReadLine]::GetBufferState([ref]$line, [ref]$cursor)
            $newLine = $line
            $newCursor = $cursor
            $candidates = @()
            try {
                $result = TabExpansion2 -inputScript $line -cursorColumn $cursor
                $found = @($result.CompletionMatches)
                if ($found.Count -gt 0) {
                    $texts = @($found | ForEach-Object { $_.CompletionText })
                    $replacement = $texts[0]
                    if ($texts.Count -gt 1) {
                        foreach ($t in $texts) {
                            $n = 0
                            $limit = [Math]::Min($replacement.Length, $t.Length)
                            while (($n -lt $limit) -and ([char]::ToLowerInvariant($replacement[$n]) -eq [char]::ToLowerInvariant($t[$n]))) { $n++ }
                            $replacement = $replacement.Substring(0, $n)
                        }
                        $candidates = @($found | Select-Object -First 200 | ForEach-Object { $_.ListItemText })
                    }
                    if (($texts.Count -eq 1) -or ($replacement.Length -gt $result.ReplacementLength)) {
                        $newLine = $line.Substring(0, $result.ReplacementIndex) + $replacement + $line.Substring($result.ReplacementIndex + $result.ReplacementLength)
                        $newCursor = $result.ReplacementIndex + $replacement.Length
                    }
                }
            } catch {}
            $encode = { param($s) [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes([string]$s)) }
            $report = '7770;' + $newCursor + ';' + (& $encode $newLine) + ';' + (& $encode ($candidates -join "`n"))
            __AccessTermOsc $report
            [Microsoft.PowerShell.PSConsoleReadLine]::RevertLine()
        }
    }
}
"#;

#[cfg(test)]
mod environment_tests {
    fn get<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
        env.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    #[test]
    fn shells_get_the_path_as_it_is_now() {
        let fresh = super::registry_environment();
        let path = get(&fresh, "PATH").expect("the registry has a PATH");
        assert!(!path.contains('%'), "expanded: {path}");
        assert!(get(&fresh, "SystemRoot").is_some());
        let env = super::environment();
        assert_eq!(get(&env, "PATH"), Some(path));
        assert_eq!(env.iter().filter(|(k, _)| k.eq_ignore_ascii_case("PATH")).count(), 1);
    }

    #[test]
    fn what_only_accessterm_was_given_is_passed_on() {
        unsafe { std::env::set_var("ACCESSTERM_TEST_INHERITED_ONLY", "kept") };
        assert_eq!(get(&super::environment(), "ACCESSTERM_TEST_INHERITED_ONLY"), Some("kept"));
    }
}

#[cfg(test)]
mod webview_folder_tests {
    #[test]
    fn shells_do_not_get_accessterms_webview_folder() {
        super::use_own_webview_folder(std::path::Path::new(r"C:\portable\webview"));
        let env = super::environment();
        let original = std::env::var("WEBVIEW2_USER_DATA_FOLDER").ok();
        let passed = env.iter().find(|(k, _)| k.eq_ignore_ascii_case("WEBVIEW2_USER_DATA_FOLDER")).map(|(_, v)| v.clone());
        if original.as_deref() == Some(r"C:\portable\webview") {
            // It was not set before: AccessTerm set it, and the shell gets nothing.
            assert_eq!(passed, None);
        } else {
            // The user had set it: theirs is passed on.
            assert_eq!(passed, original);
        }
    }
}
