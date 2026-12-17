//! AccessTerm for Windows: a terminal built for screen reader users.
#![windows_subsystem = "windows"]

mod acl;
mod announcer;
mod app;
mod console_mode;
mod colors;
mod drive;
mod keymap;
mod keys;
mod launch;
mod narrator;
mod pty;
mod remote;
mod replay;
mod review;
mod richedit;
mod selftest;
mod session;
mod settings;
mod settings_dialog;
mod shell;
mod single_instance;
mod sounds;
mod speech;
mod tab;
mod timestamps;
mod tone;
mod transcript;
mod vi;
mod vt;

/// The manual, shown by Help > AccessTerm Help.
pub const HELP_TEXT: &str = include_str!("../README.md");

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(index) = args.iter().position(|a| a == "--replay") {
        if let Some(path) = args.get(index + 1) {
            attach_console();
            std::process::exit(replay::run(path));
        }
    }
    if let Some(index) = args.iter().position(|a| a == "--replay-timed") {
        if let Some(path) = args.get(index + 1) {
            attach_console();
            std::process::exit(replay::run_timed(path));
        }
    }
    if let Some(index) = args.iter().position(|a| a == "--drive") {
        if let Some(path) = args.get(index + 1) {
            attach_console();
            std::process::exit(drive::run(path));
        }
    }
    if args.iter().any(|a| a == "--selftest") {
        attach_console();
        std::process::exit(selftest::run());
    }
    if let Some(index) = args.iter().position(|a| a == "--import-keywords") {
        attach_console();
        let replace = args.iter().any(|a| a == "--replace");
        std::process::exit(import_keywords(args.get(index + 1).map(String::as_str), replace));
    }
    // The web view's cache goes with the settings, so the program's folder is all of it.
    // Set before anything starts, while this is the only thread; the shells do not get it.
    shell::use_own_webview_folder(&settings::app_data_dir().join("webview"));
    // Diagnostic: exercises the transcript control in a window that is never shown.
    if std::env::var_os("ACCESSTERM_SELFTEST_TRANSCRIPT").is_some() {
        let _ = wxdragon::main(|_| app::transcript_selftest());
        return;
    }
    // Diagnostic: opens File > Settings, lists its controls, and cancels it.
    if std::env::var_os("ACCESSTERM_SELFTEST_SETTINGS").is_some() {
        let _ = wxdragon::main(|_| app::settings_selftest());
        return;
    }
    // Diagnostic: opens the output review on sample output and records what it holds.
    if std::env::var_os("ACCESSTERM_SELFTEST_REVIEW").is_some() {
        let _ = wxdragon::main(|_| app::review_selftest());
        return;
    }
    // Anything else on the command line is for this launch: a folder, a command, a shell.
    let cwd = std::env::current_dir().unwrap_or_else(|_| shell::home_dir());
    let launch = match launch::parse(&args[1..], &cwd) {
        Ok(launch::Parsed::Run(launch)) => launch,
        Ok(launch::Parsed::Help) => {
            tell(launch::USAGE, false);
            return;
        }
        Ok(launch::Parsed::Version) => {
            tell(&format!("AccessTerm {}", shell::VERSION), false);
            return;
        }
        Err(problem) => {
            tell(&format!("{problem}\n\n{}", launch::USAGE), true);
            std::process::exit(2);
        }
    };
    // A copy already running takes this launch as a new tab: one AccessTerm, one remote
    // access server.
    if std::env::var_os("ACCESSTERM_NEW_INSTANCE").is_none() {
        if let single_instance::Role::Forwarded = single_instance::claim(&launch) {
            return;
        }
    }
    // Control-C must reach the shells. A program started by one that ignores it (Git Bash
    // does, and some launchers) inherits "ignore Control-C", and so would every shell started
    // from here: clear it before any is.
    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 0);
    }
    let _ = wxdragon::main(move |_| {
        app::start(launch.clone());
    });
}

/// Says something about the command line: in the console AccessTerm was started from, or, when
/// there is none (a shortcut, Explorer, the Run dialog), in a message box.
fn tell(text: &str, problem: bool) {
    if attach_console() {
        if problem {
            eprintln!("{text}");
        } else {
            println!("{text}");
        }
        return;
    }
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_ICONWARNING, MB_OK, MessageBoxW};
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (body, title) = (wide(text), wide("AccessTerm"));
    let icon = if problem { MB_ICONWARNING } else { MB_ICONINFORMATION };
    unsafe {
        MessageBoxW(std::ptr::null_mut(), body.as_ptr(), title.as_ptr(), MB_OK | icon);
    }
}

/// `accessterm --import-keywords <file> [--replace]`: adds the output review keywords in a
/// Termview (or AccessTerm) keyword file to this copy's settings, or replaces them with it.
/// What File > Settings > Review Keywords > Import does, for a script or a first setup.
fn import_keywords(path: Option<&str>, replace: bool) -> i32 {
    let Some(path) = path else {
        eprintln!("usage: accessterm --import-keywords <file> [--replace]");
        return 2;
    };
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) => {
            eprintln!("cannot read {path}: {e}");
            return 1;
        }
    };
    let imported = match review::parse_keywords(&text) {
        Ok(imported) => imported,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    for skipped in &imported.skipped {
        println!("skipped {skipped}");
    }
    let mut summary = String::new();
    settings::update(|s| {
        if replace {
            s.keywords = imported.keywords.clone();
            summary = format!("replaced the keywords with {}", imported.keywords.len());
        } else {
            let (added, changed) = review::merge_keywords(&mut s.keywords, &imported.keywords);
            summary = format!("added {added}, changed {changed}");
        }
    });
    println!("{summary}; settings in {}", settings::app_data_dir().join("settings.json").display());
    for keyword in settings::get().keywords {
        println!("  {}", keyword.describe());
    }
    0
}

/// A GUI program has no console of its own; for the diagnostic modes, print to the console
/// it was started from.
fn attach_console() -> bool {
    use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) != 0 }
}
