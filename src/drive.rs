//! `accessterm --drive <script>`: runs the shell through the pseudo console with no window,
//! types what a script says into it, and prints the screen, the transcript and what would
//! have been spoken at each `dump`. It is how a program that misbehaves in AccessTerm (Codex,
//! say) is watched step by step, the same way every time.
//!
//! One command per line; blank lines and lines starting with # are skipped:
//!
//! - `line <text>`: the text, then Enter, as the command line sends a line.
//! - `type <text>`: each character on its own, as keys typed one at a time.
//! - `key <name> [count]`: up, down, left, right, home, end, pgup, pgdn, enter, esc, tab,
//!   stab (Shift+Tab), bs, del, space, ctrl-c, ctrl-d.
//! - `raw <text>`: bytes as written, with \e, \r, \n, \t and \xNN escapes.
//! - `wait <ms>`: let the program run.
//! - `until <ms> <text>`: wait until the screen shows the text, or the time runs out.
//! - `dump [label]`: the screen, the transcript lines added or changed, the speech, the live text.
//! - `log <file>`: from now on, append every byte read to the file (as ACCESSTERM_LOG).

use std::collections::HashMap;
use std::io::Write;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use crate::pty::{Pty, PtyEvent};
use crate::replay::ReplaySink;
use crate::session::Session;
use crate::shell;

struct Driver {
    pty: Pty,
    rx: Receiver<PtyEvent>,
    session: Session,
    sink: ReplaySink,
    spoken_shown: usize,
    lines_shown: HashMap<usize, String>,
    log: Option<std::fs::File>,
}

impl Driver {
    fn pump(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        loop {
            while let Ok(event) = self.rx.try_recv() {
                match event {
                    PtyEvent::Data(bytes) => {
                        if let Some(log) = self.log.as_mut() {
                            let _ = log.write_all(&bytes);
                        }
                        self.session.data_received(&bytes)
                    }
                    PtyEvent::Exited(code) => {
                        println!("[shell exited: {code:?}]");
                        self.session.process_terminated();
                    }
                }
            }
            self.session.tick(Instant::now());
            let out = self.session.take_outbox();
            if !out.is_empty() {
                self.pty.write(&out);
            }
            self.sink.take(&mut self.session);
            if Instant::now() >= end {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn send(&mut self, bytes: &[u8]) {
        self.session.send(bytes);
        let out = self.session.take_outbox();
        self.pty.write(&out);
    }

    fn screen_has(&self, text: &str) -> bool {
        self.session.screen_dump().0.iter().any(|row| row.contains(text))
    }

    fn dump(&mut self, label: &str) {
        let (rows, x, y) = self.session.screen_dump();
        println!("===== {label} =====");
        println!("--- screen (cursor col {x}, row {y}){} ---", if self.session.is_alternate() { " ALTERNATE" } else { "" });
        let last = rows.iter().rposition(|r| !r.trim().is_empty()).unwrap_or(0).max(y);
        for (i, row) in rows.iter().enumerate().take(last + 1) {
            println!("{i:2}{} {row}", if i == y { ">" } else { "|" });
        }
        println!("--- transcript changes ({} lines) ---", self.session.transcript.count());
        for (i, line) in self.session.transcript.lines.iter().enumerate() {
            if self.lines_shown.get(&i) != Some(line) {
                let old = self.lines_shown.insert(i, line.clone());
                println!("{i:4}{} {line}", if old.is_some() { "~" } else { "+" });
            }
        }
        let count = self.session.transcript.count();
        let gone = self.lines_shown.keys().filter(|&&i| i >= count).count();
        if gone > 0 {
            println!("     ({gone} lines gone from the end)");
            self.lines_shown.retain(|&i, _| i < count);
        }
        println!("--- spoken ---");
        for line in &self.sink.announced[self.spoken_shown..] {
            println!("  {line}");
        }
        self.spoken_shown = self.sink.announced.len();
        println!("--- live: {:?}", self.sink.live_text);
        let _ = std::io::stdout().flush();
    }
}

/// `\e`, `\r`, `\n`, `\t`, `\\` and `\xNN` in a script line.
fn unescape(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'e' => out.push(0x1b),
                b'r' => out.push(b'\r'),
                b'n' => out.push(b'\n'),
                b't' => out.push(b'\t'),
                b'\\' => out.push(b'\\'),
                b'x' if i + 3 < bytes.len() => {
                    if let Ok(b) = u8::from_str_radix(text.get(i + 2..i + 4).unwrap_or(""), 16) {
                        out.push(b);
                        i += 4;
                        continue;
                    }
                    out.push(b'\\');
                    i += 1;
                    continue;
                }
                other => {
                    out.push(b'\\');
                    out.push(other);
                }
            }
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn key_bytes(name: &str) -> Option<&'static [u8]> {
    Some(match name {
        "up" => b"\x1b[A",
        "down" => b"\x1b[B",
        "right" => b"\x1b[C",
        "left" => b"\x1b[D",
        "home" => b"\x1b[H",
        "end" => b"\x1b[F",
        "pgup" => b"\x1b[5~",
        "pgdn" => b"\x1b[6~",
        "enter" => b"\r",
        "esc" => b"\x1b",
        "tab" => b"\t",
        "stab" => b"\x1b[Z",
        "bs" => b"\x7f",
        "del" => b"\x1b[3~",
        "space" => b" ",
        "ctrl-c" => b"\x03",
        "ctrl-d" => b"\x04",
        _ => return None,
    })
}

pub fn run(script_path: &str) -> i32 {
    let Ok(script) = std::fs::read_to_string(script_path) else {
        eprintln!("cannot read {script_path}");
        return 1;
    };
    let command = shell::shell_command();
    println!("shell: {}", command.command_line);
    let (tx, rx) = channel();
    let dir = std::env::current_dir().unwrap_or_else(|_| shell::home_dir());
    let pty = match Pty::spawn(&command.command_line, &shell::environment_for(command.kind), &dir, 160, 50, Box::new(move |e| {
        let _ = tx.send(e);
    })) {
        Ok(p) => p,
        Err(e) => {
            println!("could not start the shell: {e}");
            return 1;
        }
    };
    let mut d = Driver {
        pty,
        rx,
        session: Session::new(160, 50),
        sink: ReplaySink::default(),
        spoken_shown: 0,
        lines_shown: HashMap::new(),
        log: None,
    };
    let started = Instant::now();
    while !d.session.prompt_ready() && started.elapsed() < Duration::from_secs(20) {
        d.pump(100);
    }
    d.pump(300);

    for raw_line in script.lines() {
        let line = raw_line.trim_end();
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
        match cmd {
            "line" => {
                // As the command line sends a line: the text, then Enter after the app's delay.
                let delay = crate::tab::enter_delay(d.session.program_is_running());
                d.sink.enter_pending = true;
                d.send(arg.as_bytes());
                d.pump(delay.as_millis() as u64);
                d.send(b"\r");
                d.sink.enter_pending = false;
                d.pump(50);
            }
            "type" => {
                for ch in arg.chars() {
                    let mut buf = [0u8; 4];
                    d.send(ch.encode_utf8(&mut buf).as_bytes());
                    d.pump(40);
                }
            }
            "key" => {
                let mut parts = arg.split_whitespace();
                let name = parts.next().unwrap_or("");
                let count: usize = parts.next().and_then(|c| c.parse().ok()).unwrap_or(1);
                match key_bytes(name) {
                    Some(bytes) => {
                        for _ in 0..count {
                            d.sink.expecting_selection = matches!(name, "up" | "down");
                            d.send(bytes);
                            d.pump(60);
                        }
                    }
                    None => println!("[unknown key {name}]"),
                }
            }
            "raw" => {
                let bytes = unescape(arg);
                d.send(&bytes);
                d.pump(20);
            }
            "wait" => d.pump(arg.trim().parse().unwrap_or(500)),
            "until" => {
                let (ms, text) = arg.split_once(' ').unwrap_or((arg, ""));
                let limit = Instant::now() + Duration::from_millis(ms.parse().unwrap_or(5000));
                while Instant::now() < limit && !d.screen_has(text) {
                    d.pump(100);
                }
                if !d.screen_has(text) {
                    println!("[until: {text:?} never appeared]");
                }
            }
            "dump" => d.dump(arg),
            "log" => {
                d.log = std::fs::OpenOptions::new().create(true).append(true).open(arg.trim()).ok();
            }
            other => println!("[unknown command {other}]"),
        }
    }
    d.dump("end");
    d.pty.terminate();
    0
}
