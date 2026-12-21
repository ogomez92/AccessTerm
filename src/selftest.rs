//! `accessterm --selftest`: runs the configured shell through the pseudo console and the
//! transcript machinery with no window, types a few commands into it (through the pseudo
//! console, not the keyboard), and prints the transcript, the command blocks and what would
//! have been spoken. It checks the whole pipeline -- the pseudo console, the shell integration,
//! the terminal emulator and the transcript -- on the machine it runs on.

use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use crate::pty::{Pty, PtyEvent};
use crate::replay::ReplaySink;
use crate::session::Session;
use crate::shell;

struct Harness {
    pty: Pty,
    rx: Receiver<PtyEvent>,
    session: Session,
    sink: ReplaySink,
}

impl Harness {
    fn pump(&mut self, ms: u64) {
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            while let Ok(event) = self.rx.try_recv() {
                match event {
                    PtyEvent::Data(bytes) => self.session.data_received(&bytes),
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
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Types a line the way the command line sends it: the text, then Enter on its own.
    fn line(&mut self, text: &str, wait: u64) {
        self.session.send(text.as_bytes());
        let out = self.session.take_outbox();
        self.pty.write(&out);
        self.pump(20);
        self.session.send(b"\r");
        let out = self.session.take_outbox();
        self.pty.write(&out);
        self.pump(wait);
    }

    fn raw(&mut self, bytes: &[u8], wait: u64) {
        self.pty.write(bytes);
        self.pump(wait);
    }
}

pub fn run() -> i32 {
    let command = shell::shell_command();
    println!("shell: {}", command.command_line);
    let (tx, rx) = channel();
    let pty = match Pty::spawn(
        &command.command_line,
        &shell::environment_for(command.kind),
        &shell::home_dir(),
        160,
        50,
        Box::new(move |e| {
            let _ = tx.send(e);
        }),
    ) {
        Ok(p) => p,
        Err(e) => {
            println!("could not start the shell: {e}");
            return 1;
        }
    };
    let mut h = Harness { pty, rx, session: Session::new(160, 50), sink: ReplaySink::default() };

    let started = Instant::now();
    while !h.session.has_command_markers() && started.elapsed() < Duration::from_secs(20) {
        h.pump(100);
    }
    println!("prompt after {} ms, markers: {}", started.elapsed().as_millis(), h.session.has_command_markers());
    h.pump(500);

    #[cfg(target_os = "macos")]
    mac_commands(&mut h);
    #[cfg(windows)]
    windows_commands(&mut h);
    // A full-screen program, if vim is installed: cursor moves, insert mode, quitting.
    if shell::find_on_path(if cfg!(windows) { "vim.exe" } else { "vim" }).is_some() {
        let file = std::env::temp_dir().join("accessterm-selftest.txt");
        let _ = std::fs::write(&file, "first line here\n    second indented\nthird: done\n");
        h.line(&format!("vim -u NONE -N '{}'", file.display()), 3000);
        h.raw(b"j", 600);
        h.raw(b"j", 600);
        h.raw(b"w", 600);
        h.raw(b"l", 600);
        h.raw(b"i", 600);
        h.raw(b"XY", 600);
        h.raw(b"\x1b", 1200);
        h.raw(b":q!", 600);
        h.raw(b"\r", 2500);
        h.line("echo back", 1500);
    }
    h.line("exit", 2000);

    println!("--- transcript ---");
    for (i, line) in h.session.transcript.lines.iter().enumerate() {
        println!("{i:3}: {line}");
    }
    println!("--- announced ---");
    for line in &h.sink.announced {
        println!("{line}");
    }
    println!("--- blocks ---");
    for block in h.session.command_blocks().iter().filter(|b| !b.command.is_empty()) {
        println!(
            "line {}: {:?} output {}..{}{}{}",
            block.command_line(),
            block.command,
            block.output_lines.start,
            block.output_lines.end,
            if block.is_finished { " finished" } else { " running" },
            block.exit_code.map(|c| format!(" exit {c}")).unwrap_or_default()
        );
    }
    println!("--- live: {:?}", h.sink.live_text);
    0
}

#[cfg(windows)]
fn windows_commands(h: &mut Harness) {
    h.line("echo hello", 1500);
    h.line(r"dir C:\Windows\System32\drivers\etc", 2000);
    h.line("cmd /c exit 3", 2000);
    // Tab completion: the text, then Tab, as the command line sends it.
    h.raw(b"Get-ChildI\t", 2500);
    h.raw(b"Get-Ser\t", 2500);
    h.line("$n = Read-Host 'Your name'", 1500);
    h.line("Bob", 1500);
    h.line("\"Hi $n\"", 1500);
    h.line("1..120", 2500);
    h.line("'ab' * 100", 1500);
    h.line("echo 'España ñandú 😀 ok'", 1500);
    h.line("cls", 1500);
    h.line("echo after clearing", 1500);
}

#[cfg(target_os = "macos")]
fn mac_commands(h: &mut Harness) {
    h.line("echo hello", 500);
    h.line("ls -l /etc/hosts", 500);
    h.line("(exit 3)", 500);
    // Tab completion: the text, then Tab, as the command line sends it.
    h.raw(b"ls /usr/sha\t", 2000);
    h.raw(b"ls /usr/l\t", 2000);
    h.line("read 'n?Your name: '", 500);
    h.line("Bob", 500);
    h.line("echo \"Hi $n\"", 500);
    h.line("seq 120", 800);
    h.line("printf 'ab%.0s' {1..100}", 500);
    h.line("echo 'España ñandú 😀 ok'", 500);
    h.line("clear", 500);
    h.line("echo after clearing", 500);
}
