//! AccessTerm: a terminal built for screen reader users, on Windows and the Mac. What each
//! system does its own way is in a module of the same name for each: in src for Windows, in
//! src/mac for the Mac.
#![windows_subsystem = "windows"]

#[cfg_attr(target_os = "macos", path = "mac/acl.rs")]
mod acl;
mod announcer;
mod app;
#[cfg_attr(target_os = "macos", path = "mac/console_mode.rs")]
mod console_mode;
mod colors;
mod drive;
mod keymap;
mod keys;
mod launch;
mod narrator;
#[cfg_attr(target_os = "macos", path = "mac/platform.rs")]
mod platform;
#[cfg_attr(target_os = "macos", path = "mac/pty.rs")]
mod pty;
mod remote;
mod replay;
mod review;
#[cfg_attr(target_os = "macos", path = "mac/richedit.rs")]
mod richedit;
mod selftest;
mod session;
mod settings;
mod settings_dialog;
#[cfg_attr(target_os = "macos", path = "mac/shell.rs")]
mod shell;
#[cfg_attr(target_os = "macos", path = "mac/single_instance.rs")]
mod single_instance;
mod sounds;
#[cfg_attr(target_os = "macos", path = "mac/speech.rs")]
mod speech;
mod tab;
mod timestamps;
mod tone;
mod transcript;
mod vi;
mod vt;

#[cfg(target_os = "macos")]
#[path = "mac/window_test.rs"]
mod window_test;

/// Whether this run is the test of a window that is not to be shown.
pub fn is_window_test() -> bool {
    cfg!(target_os = "macos") && std::env::var_os("ACCESSTERM_SELFTEST_WINDOW").is_some()
}

/// The manual, shown by Help > AccessTerm Help.
pub const HELP_TEXT: &str = include_str!("../README.md");

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(index) = args.iter().position(|a| a == "--replay") {
        if let Some(path) = args.get(index + 1) {
            platform::attach_console();
            std::process::exit(replay::run(path));
        }
    }
    if let Some(index) = args.iter().position(|a| a == "--replay-timed") {
        if let Some(path) = args.get(index + 1) {
            platform::attach_console();
            std::process::exit(replay::run_timed(path));
        }
    }
    if let Some(index) = args.iter().position(|a| a == "--drive") {
        if let Some(path) = args.get(index + 1) {
            platform::attach_console();
            std::process::exit(drive::run(path));
        }
    }
    if args.iter().any(|a| a == "--selftest") {
        platform::attach_console();
        std::process::exit(selftest::run());
    }
    if let Some(index) = args.iter().position(|a| a == "--import-keywords") {
        platform::attach_console();
        let replace = args.iter().any(|a| a == "--replace");
        std::process::exit(import_keywords(args.get(index + 1).map(String::as_str), replace));
    }
    // The web view's cache goes with the settings, so the program's folder is all of it.
    // Set before anything starts, while this is the only thread; the shells do not get it.
    shell::use_own_webview_folder(&settings::app_data_dir().join("webview"));
    platform::prepare_app();
    // Diagnostic: exercises the transcript control in a window that is never shown.
    if std::env::var_os("ACCESSTERM_SELFTEST_TRANSCRIPT").is_some() {
        let _ = wxdragon::main(|_| app::transcript_selftest());
        return;
    }
    // Diagnostic: opens File > Settings, lists its controls, and cancels it.
    #[cfg(windows)]
    if std::env::var_os("ACCESSTERM_SELFTEST_SETTINGS").is_some() {
        let _ = wxdragon::main(|_| app::settings_selftest());
        return;
    }
    #[cfg(target_os = "macos")]
    if let Some(script) = std::env::var_os("ACCESSTERM_SELFTEST_WINDOW") {
        window_test::use_private_clipboard();
        let _ = wxdragon::main(move |_| app::window_selftest(script.clone().into()));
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
    platform::heed_control_c();
    let _ = wxdragon::main(move |_| {
        app::start(launch.clone());
    });
}

/// Says something about the command line: in the console AccessTerm was started from, or, when
/// there is none (a shortcut, Explorer, the Run dialog), in a message box.
fn tell(text: &str, problem: bool) {
    if platform::attach_console() {
        if problem {
            eprintln!("{text}");
        } else {
            println!("{text}");
        }
        return;
    }
    platform::message_box(text, problem);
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
