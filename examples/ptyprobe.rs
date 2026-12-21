//! Diagnostic: runs a shell through the pseudo console and prints exactly what comes back,
//! escapes made visible. Usage: ptyprobe [command line] [text to type, \r for Return]
#[cfg_attr(windows, path = "../src/pty.rs")]
#[cfg_attr(target_os = "macos", path = "../src/mac/pty.rs")]
mod pty;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

fn main() {
    let (tx, rx) = channel();
    let env: Vec<(String, String)> = std::env::vars().collect();
    let shell = std::env::args().nth(1).unwrap_or("pwsh.exe -NoLogo -NoProfile".into());
    let p = pty::Pty::spawn(&shell, &env, &std::env::current_dir().unwrap(), 80, 25,
        Box::new(move |e| { let _ = tx.send(e); })).unwrap();
    let script = std::env::args().nth(2).unwrap_or(
        "[Console]::Write(\"`e]133;A`a\"); [Console]::Write(\"`e]7770;3;aGVsbG8=`a\"); 'done'\\r".into());
    let wait: u64 = std::env::args().nth(3).and_then(|s| s.parse().ok()).unwrap_or(8);
    let start = Instant::now();
    let mut sent = false;
    let mut all = Vec::new();
    while start.elapsed() < Duration::from_secs(wait) {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(pty::PtyEvent::Data(d)) => {
                if d.windows(4).any(|w| w == b"\x1b[6n") { p.write(b"\x1b[1;1R"); }
                all.extend(d);
            }
            Ok(pty::PtyEvent::Exited(c)) => { println!("EXIT {c:?}"); break; }
            Err(_) => {}
        }
        if !sent && script != "NONE" && start.elapsed() > Duration::from_secs(3) {
            for (i, chunk) in script.split("\\r").enumerate() {
                if i > 0 { std::thread::sleep(Duration::from_millis(30)); p.write(b"\r"); std::thread::sleep(Duration::from_millis(300)); }
                p.write(chunk.as_bytes());
            }
            sent = true;
        }
    }
    let mut s = String::new();
    for c in String::from_utf8_lossy(&all).chars() {
        match c {
            '\x1b' => s.push_str("<ESC>"),
            '\x07' => s.push_str("<BEL>"),
            '\r' => s.push_str("<CR>"),
            '\n' => s.push_str("<LF>\n"),
            c => s.push(c),
        }
    }
    println!("{s}");
    p.terminate();
}
