//! The Mac's pseudo terminal: the shell runs on its far side, as the leader of a session of its
//! own, and what it prints comes back here. The counterpart of ConPTY in src/pty.rs, with the
//! same shape:
//! - a reader thread, handing what arrives to the sink;
//! - a writer thread, so a program that is slow to read never freezes the window;
//! - a watcher thread, waiting for the shell to exit. Something the shell left running can keep
//!   the terminal open after it, so the exit is reported once what the shell printed has been
//!   delivered, not when the terminal closes.

use std::ffi::OsString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the terminal says, delivered on the reader thread.
pub enum PtyEvent {
    Data(Vec<u8>),
    /// The shell has exited and everything it printed has been delivered.
    Exited(Option<u32>),
}

pub struct Pty {
    master: Arc<OwnedFd>,
    input: Sender<Vec<u8>>,
    exited: Arc<AtomicBool>,
    #[allow(dead_code)]
    pub pid: u32,
}

/// Splits a command line into words the way a shell would, as far as quotes and backslashes
/// go; nothing in it is expanded.
fn words(command_line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    let mut chars = command_line.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == '\\' => match chars.next() {
                Some(next @ ('"' | '\\' | '$' | '`')) => word.get_or_insert_default().push(next),
                Some(next) => word.get_or_insert_default().extend(['\\', next]),
                None => word.get_or_insert_default().push('\\'),
            },
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c == '\\' => {
                if let Some(next) = chars.next() {
                    word.get_or_insert_default().push(next);
                }
            }
            None if c.is_whitespace() => out.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    out
}

fn close_on_exec(fd: RawFd) {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
    }
}

/// Both ends of a new terminal: ours, and the shell's.
fn open(cols: i16, rows: i16) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut size = libc::winsize { ws_row: rows as u16, ws_col: cols as u16, ws_xpixel: 0, ws_ypixel: 0 };
    let (mut master, mut slave) = (-1, -1);
    unsafe {
        if libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &mut size) != 0 {
            return Err(io::Error::last_os_error());
        }
        close_on_exec(master);
        close_on_exec(slave);
        // Backspace takes back a whole character, not one byte of an accented one.
        let mut mode: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(slave, &mut mode) == 0 {
            mode.c_iflag |= libc::IUTF8;
            libc::tcsetattr(slave, libc::TCSANOW, &mode);
        }
        Ok((OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)))
    }
}

impl Pty {
    /// Starts `command_line` on a new terminal of `cols` by `rows`.
    pub fn spawn(
        command_line: &str,
        env: &[(String, String)],
        cwd: &Path,
        cols: i16,
        rows: i16,
        sink: Box<dyn Fn(PtyEvent) + Send + 'static>,
    ) -> io::Result<Pty> {
        let mut words = words(command_line).into_iter().map(OsString::from);
        let Some(program) = words.next() else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "no shell to start"));
        };
        let (master, slave) = open(cols, rows)?;
        let mut command = Command::new(program);
        command
            .args(words)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k, v)))
            .current_dir(cwd)
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave));
        unsafe {
            // Between fork and exec: only calls that are safe there.
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as libc::c_ulong, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                // Control-C must reach the shell even if AccessTerm was started ignoring it.
                for signal in [libc::SIGINT, libc::SIGQUIT, libc::SIGHUP, libc::SIGTERM, libc::SIGTSTP, libc::SIGCHLD] {
                    libc::signal(signal, libc::SIG_DFL);
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        // Holds our copies of the shell's end; with them gone, the terminal closes when the
        // last program on it does.
        drop(command);
        let pid = child.id();
        let master = Arc::new(master);
        let exited = Arc::new(AtomicBool::new(false));
        let exit_code: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));

        let (input, queue) = channel::<Vec<u8>>();
        let writer = master.clone();
        std::thread::Builder::new().name("pty-writer".into()).spawn(move || {
            for bytes in queue {
                let mut rest = bytes.as_slice();
                while !rest.is_empty() {
                    let written = unsafe { libc::write(writer.as_raw_fd(), rest.as_ptr().cast(), rest.len()) };
                    if written > 0 {
                        rest = &rest[written as usize..];
                    } else if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                        break;
                    }
                }
            }
        })?;

        let watcher_exited = exited.clone();
        let watcher_code = exit_code.clone();
        std::thread::Builder::new().name("pty-watcher".into()).spawn(move || {
            if let Ok(status) = child.wait() {
                // A shell ended by a signal reports it as shells do: 128 and the signal.
                let code = status.code().or(status.signal().map(|s| 128 + s));
                if let Ok(mut slot) = watcher_code.lock() {
                    *slot = code.map(|c| c as u32);
                }
            }
            watcher_exited.store(true, Ordering::SeqCst);
        })?;

        let reader = master.clone();
        let reader_exited = exited.clone();
        std::thread::Builder::new().name("pty-reader".into()).spawn(move || {
            let mut buffer = vec![0u8; 65536];
            loop {
                // Looked at before the wait: if the shell was gone by then and nothing more
                // came, everything it printed has been read.
                let gone = reader_exited.load(Ordering::SeqCst);
                let mut poll = libc::pollfd { fd: reader.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                let ready = unsafe { libc::poll(&mut poll, 1, 100) };
                if ready == 0 {
                    if gone {
                        break;
                    }
                    continue;
                }
                let read = unsafe { libc::read(reader.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
                if read > 0 {
                    sink(PtyEvent::Data(buffer[..read as usize].to_vec()));
                } else if read == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    break;
                }
            }
            // The terminal can close a moment before the shell has been waited for.
            for _ in 0..100 {
                if reader_exited.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            let code = exit_code.lock().ok().and_then(|c| *c);
            sink(PtyEvent::Exited(code));
        })?;

        Ok(Pty { master, input, exited, pid })
    }

    /// Queues bytes for the shell. Never blocks.
    pub fn write(&self, bytes: &[u8]) {
        if !bytes.is_empty() {
            let _ = self.input.send(bytes.to_vec());
        }
    }

    /// Our end of the terminal, for asking how it is set (see console_mode.rs).
    #[allow(dead_code)]
    pub fn terminal(&self) -> RawFd {
        self.master.as_raw_fd()
    }

    /// Ends the terminal: a hangup for the program in front and for the shell, as when any
    /// terminal closes, and the shell killed if it is still there a few seconds later.
    pub fn terminate(&self) {
        let (exited, master, pid) = (self.exited.clone(), self.master.clone(), self.pid as libc::pid_t);
        let _ = std::thread::Builder::new().name("pty-close".into()).spawn(move || {
            if exited.load(Ordering::SeqCst) {
                return;
            }
            unsafe {
                let front = libc::tcgetpgrp(master.as_raw_fd());
                if front > 0 && front != pid {
                    libc::killpg(front, libc::SIGHUP);
                }
                libc::killpg(pid, libc::SIGHUP);
            }
            drop(master);
            for _ in 0..30 {
                std::thread::sleep(Duration::from_millis(100));
                if exited.load(Ordering::SeqCst) {
                    return;
                }
            }
            unsafe { libc::killpg(pid, libc::SIGKILL) };
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn run(command: &str, input: &[u8]) -> (String, Option<u32>) {
        let (tx, rx) = channel();
        let env: Vec<(String, String)> = std::env::vars().collect();
        let pty = Pty::spawn(command, &env, Path::new("/"), 80, 25, Box::new(move |e| drop(tx.send(e)))).unwrap();
        pty.write(input);
        let (mut out, started) = (Vec::new(), Instant::now());
        while started.elapsed() < Duration::from_secs(10) {
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(PtyEvent::Data(bytes)) => out.extend(bytes),
                Ok(PtyEvent::Exited(code)) => return (String::from_utf8_lossy(&out).into_owned(), code),
                Err(_) => {}
            }
        }
        panic!("never exited: {}", String::from_utf8_lossy(&out));
    }

    #[test]
    fn splits_command_lines() {
        assert_eq!(words("/bin/zsh -l"), ["/bin/zsh", "-l"]);
        assert_eq!(words(r#"'/a b/sh' -c "echo \"hi\" there" x\ y"#), ["/a b/sh", "-c", "echo \"hi\" there", "x y"]);
        assert_eq!(words("  "), Vec::<String>::new());
    }

    #[test]
    fn runs_a_program_on_a_terminal_of_its_own() {
        let (out, code) = run("/bin/sh -c 'tty; stty size; pwd; exit 7'", b"");
        assert!(out.contains("/dev/tty"), "{out}");
        assert!(out.contains("25 80"), "{out}");
        assert_eq!(code, Some(7));
    }

    #[test]
    fn control_c_interrupts_and_what_is_left_running_does_not_hold_the_exit() {
        let (_, code) = run("/bin/sh -c 'sleep 30'", b"\x03");
        assert_eq!(code, Some(128 + libc::SIGINT as u32));
        let started = Instant::now();
        let (out, code) = run("/bin/sh -c 'trap \"\" HUP; sleep 4 & echo done'", b"");
        assert!(out.contains("done") && code == Some(0), "{out} {code:?}");
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn terminate_hangs_up() {
        let (tx, rx) = channel();
        let env: Vec<(String, String)> = std::env::vars().collect();
        let pty = Pty::spawn("/bin/sh -c 'sleep 30'", &env, Path::new("/"), 80, 25, Box::new(move |e| drop(tx.send(e)))).unwrap();
        pty.terminate();
        let ended = std::iter::from_fn(|| rx.recv_timeout(Duration::from_secs(5)).ok()).any(|e| matches!(e, PtyEvent::Exited(_)));
        assert!(ended);
    }
}
