//! Diagnostic: runs a program in a pseudo console and reports, every half second, whether its
//! console is reading lines or single keys (see console_mode.rs). Run it detached from any
//! console (Start-Process -WindowStyle Hidden, or from a GUI) or it reports nothing.
//! Usage: modeprobe <command line> <seconds> <report file>
#[cfg_attr(windows, path = "../src/pty.rs")]
#[cfg_attr(target_os = "macos", path = "../src/mac/pty.rs")]
mod pty;
#[cfg_attr(windows, path = "../src/console_mode.rs")]
#[cfg_attr(target_os = "macos", path = "../src/mac/console_mode.rs")]
mod console_mode;
use std::io::Write;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (tx, rx) = channel();
    let env: Vec<(String, String)> = std::env::vars().collect();
    let seconds: u64 = args[2].parse().unwrap_or(6);
    let mut out = std::fs::File::create(&args[3]).unwrap();
    #[cfg(windows)]
    unsafe { windows_sys::Win32::System::Console::FreeConsole() };
    let p = pty::Pty::spawn(&args[1], &env, &std::env::current_dir().unwrap(), 80, 25, Box::new(move |e| {
        let _ = tx.send(e);
    }))
    .unwrap();
    let start = Instant::now();
    let mut next = Instant::now();
    while start.elapsed() < Duration::from_secs(seconds) {
        if let Ok(pty::PtyEvent::Data(d)) = rx.recv_timeout(Duration::from_millis(50)) {
            if d.windows(4).any(|w| w == b"\x1b[6n") {
                p.write(b"\x1b[1;1R");
            }
        }
        if Instant::now() >= next {
            next += Duration::from_millis(500);
            let t = Instant::now();
            #[cfg(windows)]
            let mode = console_mode::input_mode(p.pid);
            #[cfg(target_os = "macos")]
            let mode = console_mode::input_mode(p.terminal());
            let _ = writeln!(out, "{:>5}ms {:?} ({}us)", start.elapsed().as_millis(), mode, t.elapsed().as_micros());
        }
    }
    p.terminate();
}
