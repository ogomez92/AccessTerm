//! One terminal: a tab with its own shell, transcript and command blocks. The port of the
//! Mac's MainViewController, on Windows controls.
//!
//! Two parts, top to bottom:
//!  1. Transcript: a read-only rich edit control. Screen readers drive it with the caret --
//!     up and down by line, Ctrl+arrows by word, arrows by character, Shift extends the
//!     selection, Ctrl+A and Ctrl+C work -- with nothing to "interact with" first. The session
//!     builds the lines; this mirrors them, adding new ones at the end and rewriting in place
//!     the ones a program redrew, without moving the caret off the text it was on. Its last
//!     line is the one the cursor is on: the prompt, or a program's question.
//!  2. Command line: a real edit field. Typing, the caret, selection, word movement, undo and
//!     input methods are all the system's own, read by the screen reader as in any field.
//!     Enter sends the line. While a full-screen program has the screen it is swapped for a
//!     "Program input" pane that sends every key straight to the program.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wxdragon::prelude::*;

use crate::announcer::{Announcer, LineNews, Priority, prepare_speech};
use crate::keymap;
use crate::keys;
use crate::narrator::{Indentation, ScreenFrame, ScreenNarrator, screen_cursor, symbols_spoken_all, trim_ws};
use crate::platform;
use crate::pty::{Pty, PtyEvent};
use crate::richedit::RichText;
use crate::session::{CommandBlock, Session, SessionEvent, TerminalUpdate};
use crate::settings;
use crate::shell::{self, ShellKind};
use crate::tone;
use crate::transcript::utf16_len;
use crate::vi::{Effect, ViLineEditor, ViMode};

pub const COLS: usize = 160;
pub const ROWS: usize = 50;

static PASTE_SEQUENCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static NEXT_TAB_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Pasted text with every escape character taken out, so nothing in it can end a bracketed
/// paste early and have the rest taken as typed keys (a "pastejacking" clipboard), or be read
/// as a key of its own. ESC and its one-byte form, CSI.
fn defang_paste(text: &str) -> String {
    text.chars().filter(|&c| c != '\x1b' && c != '\u{9b}').collect()
}

/// The folder scripts made from pastes go in: a new one for each run of AccessTerm, with a
/// name no one can guess beforehand, that only this user can open. None if it cannot be made.
fn paste_folder() -> Option<&'static std::path::Path> {
    static FOLDER: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    FOLDER
        .get_or_init(|| {
            for _ in 0..5 {
                let dir = std::env::temp_dir().join(format!("AccessTerm-{}", &crate::remote::auth::random_token()[..16]));
                // create_dir, not create_dir_all: a folder someone else made first is not used.
                if std::fs::create_dir(&dir).is_ok() {
                    crate::acl::restrict_to_owner(&dir);
                    return Some(dir);
                }
            }
            None
        })
        .as_deref()
}

/// Deletes the scripts made from pastes, when AccessTerm closes.
pub fn remove_paste_scripts() {
    if let Some(dir) = paste_folder() {
        let _ = std::fs::remove_dir_all(dir);
    }
}

enum Scheduled {
    Send(Vec<u8>),
    Announce { generation: u64, text: String },
}

#[derive(Clone, Copy)]
pub enum CursorUnit {
    Line,
    Word,
    Character,
}

pub struct Tab {
    pub panel: Panel,
    transcript_ctrl: TextCtrl,
    input: TextCtrl,
    pane: Panel,
    input_label: StaticText,
    rich: RichText,
    pub session: Session,
    pty: Option<Pty>,
    pty_events: Arc<Mutex<VecDeque<PtyEvent>>>,
    pub announcer: Announcer,
    news: LineNews,
    narrator: ScreenNarrator,
    screen_lines: Option<Vec<String>>,
    last_frame: Option<ScreenFrame>,
    last_command_offset: Option<usize>,
    pending_echo: Option<String>,
    completion_in_flight: Option<String>,
    completion_deadline: Option<Instant>,
    /// The completion in flight was asked for by a browser: its answer goes there.
    completion_remote: bool,
    live_text: String,
    announced_live_text: String,
    live_news: crate::announcer::LiveNews,
    /// The title the program set, or the shell's name.
    pub title: String,
    pub title_changed: bool,
    shell_kind: ShellKind,
    history: Vec<String>,
    history_index: Option<usize>,
    history_draft: String,
    vi: ViLineEditor,
    input_shadow: (String, usize),
    scheduled: Vec<(Instant, Scheduled)>,
    quiet_generation: u64,
    pub exited: bool,
    pub find_text: String,
    /// The top-level window, for telling whether this terminal is the one being listened to.
    frame_hwnd: isize,
    /// Whether this is the selected tab of its window. Set by the window.
    pub selected: bool,
    /// The program's question the user last answered, and the answer, while it may still
    /// be the last thing on the screen.
    answered: Option<(String, String)>,
    /// A line was finished since that answer, so the same question again is asked again.
    reask_armed: bool,
    /// Up or Down went to a program: until then, the next redraw is read as a selection.
    selection_due: Option<Instant>,
    /// A command from the command line, run once the shell is ready, and when it was asked.
    pending_command: Option<(String, Instant)>,
    /// The folder the shell was started in.
    start_dir: std::path::PathBuf,
    /// Digits sent straight to a program that reads single keys, since the command line was
    /// last empty: Backspace on the empty command line takes them back.
    sent_ahead: String,
    /// Never reused, for remote access to tell terminals apart.
    pub id: u64,
    /// A browser is watching this terminal: what would be spoken is kept for it, in
    /// `remote_speech`, whether or not this is the terminal in front.
    pub remote_watched: bool,
    pub remote_speech: Vec<String>,
    /// The answer to a browser's completion, to send it (see remote::sync).
    pub remote_completed: Option<serde_json::Value>,
    /// Goes up whenever the transcript or screen changes, so remote access looks only then.
    pub remote_generation: u64,
    /// How many lines have been trimmed off the front, ever: line numbers sent to a browser
    /// count from the first line there ever was.
    pub lines_trimmed: u64,
    /// Goes up when the transcript is cleared: a browser starts over.
    pub transcript_epoch: u64,
}

fn is_blank(s: &str) -> bool {
    trim_ws(s).is_empty()
}

fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = false;
    for c in s.chars() {
        if c == ' ' {
            if !last_space {
                out.push(c);
            }
            last_space = true;
        } else {
            out.push(c);
            last_space = false;
        }
    }
    out
}

/// UTF-16 offset to character index, for a single-line field's caret.
fn char_index(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (index, c) in text.chars().enumerate() {
        if units >= utf16 {
            return index;
        }
        units += c.len_utf16();
    }
    text.chars().count()
}

fn utf16_index(text: &str, chars: usize) -> usize {
    text.chars().take(chars).map(char::len_utf16).sum()
}

/// How a stretch of the command line is said: whitespace is named, a long stretch counted.
fn describing(crossed: &str) -> String {
    let count = crossed.chars().count();
    if count == 0 {
        return String::new();
    }
    if count > 60 {
        return format!("{count} characters");
    }
    if !is_blank(crossed) {
        return if settings::get().speak_symbols { symbols_spoken_all(crossed) } else { crossed.to_string() };
    }
    if count == 1 { "space".into() } else { format!("{count} spaces") }
}

/// Binds a handler that reaches the tab, skipping the event when the tab is already busy (an
/// event raised synchronously by something the tab itself is doing).
fn with_tab<R>(weak: &Weak<RefCell<Tab>>, f: impl FnOnce(&mut Tab) -> R) -> Option<R> {
    let tab = weak.upgrade()?;
    let mut tab = tab.try_borrow_mut().ok()?;
    Some(f(&mut tab))
}

impl Tab {
    pub fn new(parent: &Notebook, frame_hwnd: isize, launch: crate::launch::Launch) -> Rc<RefCell<Tab>> {
        let panel = Panel::builder(parent).build();
        let sizer = BoxSizer::builder(Orientation::Vertical).build();

        let transcript_label = StaticText::builder(&panel).with_label("&Transcript").build();
        let transcript_ctrl = TextCtrl::builder(&panel)
            .with_style(TextCtrlStyle::MultiLine | TextCtrlStyle::ReadOnly | TextCtrlStyle::Rich2 | TextCtrlStyle::DontWrap | TextCtrlStyle::NoHideSel)
            .build();
        let input_label = StaticText::builder(&panel).with_label("Co&mmand line").build();
        let input = TextCtrl::builder(&panel)
            .with_style(TextCtrlStyle::ProcessEnter | TextCtrlStyle::ProcessTab)
            .build();
        let pane = Panel::builder(&panel).with_size(Size::new(-1, 28)).build();
        pane.set_label("Program input");
        pane.set_can_focus(true);
        // Every key is the program's, Tab and Enter included: no dialog navigation here.
        const WANTS_CHARS: i64 = 0x0004_0000;
        const TAB_TRAVERSAL: i64 = 0x0008_0000;
        pane.set_style_raw((pane.get_style_raw() | WANTS_CHARS) & !TAB_TRAVERSAL);
        pane.hide();

        let font = Font::builder()
            .with_family(FontFamily::Modern)
            .with_point_size(11)
            .with_face_name(platform::FONT)
            .build();
        if let Some(font) = font {
            transcript_ctrl.set_font(&font);
            input.set_font(&font);
        }

        sizer.add(&transcript_label, 0, SizerFlag::Left | SizerFlag::Right | SizerFlag::Top, 6);
        sizer.add(&transcript_ctrl, 1, SizerFlag::Expand | SizerFlag::All, 6);
        sizer.add(&input_label, 0, SizerFlag::Left | SizerFlag::Right, 6);
        sizer.add(&input, 0, SizerFlag::Expand | SizerFlag::All, 6);
        sizer.add(&pane, 0, SizerFlag::Expand | SizerFlag::All, 6);
        panel.set_sizer(sizer, true);

        platform::name_control(transcript_ctrl.get_handle(), "Transcript", false);
        platform::name_control(input.get_handle(), "Command line", false);
        platform::name_control(pane.get_handle(), "Program input", true);
        let rich = RichText::new(transcript_ctrl.get_handle());

        let command = match &launch.shell {
            Some(name) => shell::shell_command_named(name),
            None => shell::shell_command(),
        };
        let start_dir = launch.dir.clone().unwrap_or_else(shell::home_dir);
        let history = shell::load_history(command.kind);
        let pty_events = Arc::new(Mutex::new(VecDeque::new()));

        let tab = Rc::new(RefCell::new(Tab {
            panel,
            transcript_ctrl,
            input,
            pane,
            input_label,
            rich,
            session: Session::new(COLS, ROWS),
            pty: None,
            pty_events: pty_events.clone(),
            announcer: Announcer::default(),
            news: LineNews::default(),
            narrator: ScreenNarrator::default(),
            screen_lines: None,
            last_frame: None,
            last_command_offset: None,
            pending_echo: None,
            completion_in_flight: None,
            completion_deadline: None,
            completion_remote: false,
            live_text: String::new(),
            announced_live_text: String::new(),
            live_news: crate::announcer::LiveNews::default(),
            title: command.display_name.clone(),
            title_changed: true,
            shell_kind: command.kind,
            history,
            history_index: None,
            history_draft: String::new(),
            vi: ViLineEditor::default(),
            input_shadow: (String::new(), 0),
            scheduled: Vec::new(),
            quiet_generation: 0,
            exited: false,
            find_text: String::new(),
            frame_hwnd,
            selected: true,
            answered: None,
            reask_armed: false,
            selection_due: None,
            pending_command: launch.command.clone().filter(|c| !c.trim().is_empty()).map(|c| (c, Instant::now())),
            start_dir: start_dir.clone(),
            sent_ahead: String::new(),
            id: NEXT_TAB_ID.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
            remote_watched: false,
            remote_speech: Vec::new(),
            remote_completed: None,
            remote_generation: 0,
            lines_trimmed: 0,
            transcript_epoch: 0,
        }));

        Self::bind_events(&tab);

        {
            let mut t = tab.borrow_mut();
            let folder = launch.dir.as_ref().map(|d| format!(" Folder: {}.", d.display())).unwrap_or_default();
            t.append_external(&[format!(
                "AccessTerm ready. Shell: {}.{folder} {} transcript, {} command line.",
                command.display_name,
                keymap::hint("focus_transcript"),
                keymap::hint("focus_command")
            )]);
            let sink_events = pty_events.clone();
            let environment = shell::environment_for(command.kind);
            let spawned = Pty::spawn(
                &command.command_line,
                &environment,
                &start_dir,
                COLS as i16,
                ROWS as i16,
                Box::new(move |event| {
                    // Polled by the window's timer: nothing here may touch the GUI.
                    if let Ok(mut queue) = sink_events.lock() {
                        queue.push_back(event);
                    }
                }),
            );
            match spawned {
                Ok(pty) => t.pty = Some(pty),
                Err(error) => {
                    let message = format!("[Could not start {}: {error}]", command.command_line);
                    t.append_external(&[message.clone()]);
                    t.session.is_running = false;
                    t.exited = true;
                    t.input.enable(false);
                }
            }
        }
        tab
    }

    /// The folder the shell is in: the one it last reported, or the one it started in when it
    /// reports none (WSL, or a shell of the user's own).
    pub fn current_dir(&self) -> std::path::PathBuf {
        self.session
            .directory
            .as_ref()
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_dir())
            .unwrap_or_else(|| self.start_dir.clone())
    }

    /// Each key handler says whether it acted on the key. wxDragon counts a key as consumed
    /// only when the handler calls skip(false): left alone, the control's own default runs
    /// too, and a single-line edit field answers the Enter it never needed with the system
    /// beep -- and a key handled on key down would still be typed as a character.
    fn bind_events(tab: &Rc<RefCell<Tab>>) {
        let t = tab.borrow();
        let weak = Rc::downgrade(tab);

        let w = weak.clone();
        t.input.on_key_down(move |event| {
            let handled = match &event {
                WindowEventData::Keyboard(k) => {
                    let m = platform::modifiers(&k.event);
                    !m.command
                        && with_tab(&w, |tab| {
                            tab.input_key_down(k.get_key_code().unwrap_or(0), m.shift, m.alt, m.ctrl)
                        })
                        .unwrap_or(false)
                }
                _ => false,
            };
            event.skip(!handled);
        });
        let w = weak.clone();
        t.input.on_char(move |event| {
            let handled = match &event {
                WindowEventData::Keyboard(k) => {
                    let m = platform::modifiers(&k.event);
                    !m.command
                        && with_tab(&w, |tab| {
                            let code = k.get_unicode_key().filter(|&c| c > 0).or(k.get_key_code()).unwrap_or(0);
                            tab.input_char(code, m.alt, m.ctrl)
                        })
                        .unwrap_or(false)
                }
                _ => false,
            };
            event.skip(!handled);
        });
        let w = weak.clone();
        t.input.on_set_focus(move |event| {
            if let Some(tab) = w.upgrade() {
                if let Ok(tab) = tab.try_borrow() {
                    platform::type_literally(tab.input.get_handle());
                }
            }
            event.skip(true);
        });
        let w = weak.clone();
        t.input.on_text_updated(move |_| {
            with_tab(&w, |tab| tab.input_changed());
        });

        let w = weak.clone();
        t.pane.on_key_down(move |event| {
            let handled = match &event {
                WindowEventData::Keyboard(k) => {
                    let m = platform::modifiers(&k.event);
                    !m.command
                        && with_tab(&w, |tab| {
                            tab.pane_key_down(k.get_key_code().unwrap_or(0), m.shift, m.alt, m.ctrl)
                        })
                        .unwrap_or(false)
                }
                _ => false,
            };
            event.skip(!handled);
        });
        let w = weak.clone();
        t.pane.on_char(move |event| {
            let handled = match &event {
                WindowEventData::Keyboard(k) => {
                    let m = platform::modifiers(&k.event);
                    !m.command
                        && with_tab(&w, |tab| {
                            let code = k.get_unicode_key().filter(|&c| c > 0).or(k.get_key_code()).unwrap_or(0);
                            tab.pane_char(code, m.alt, m.ctrl)
                        })
                        .unwrap_or(false)
                }
                _ => false,
            };
            event.skip(!handled);
        });

        let w = weak.clone();
        t.transcript_ctrl.on_key_down(move |event| {
            let handled = match &event {
                WindowEventData::Keyboard(k) => {
                    let m = platform::modifiers(&k.event);
                    !m.command
                        && with_tab(&w, |tab| {
                            tab.transcript_key_down(k.get_key_code().unwrap_or(0), m.shift, m.alt, m.ctrl)
                        })
                        .unwrap_or(false)
                }
                _ => false,
            };
            event.skip(!handled);
        });
        let w = weak.clone();
        t.transcript_ctrl.on_char(move |event| {
            let handled = match &event {
                WindowEventData::Keyboard(k) => {
                    let m = platform::modifiers(&k.event);
                    !m.command
                        && with_tab(&w, |tab| {
                            let code = k.get_unicode_key().filter(|&c| c > 0).unwrap_or(0);
                            tab.transcript_char(code, m.alt, m.ctrl)
                        })
                        .unwrap_or(false)
                }
                _ => false,
            };
            event.skip(!handled);
        });
    }

    // -- Lifetime -------------------------------------------------------------------------

    pub fn terminate(&mut self) {
        if let Some(pty) = &self.pty {
            pty.terminate();
        }
    }

    /// Whether a program (not just the shell at its prompt) is running: closing would kill it.
    pub fn is_busy(&self) -> bool {
        !self.exited && self.session.is_running && self.session.program_is_running()
    }

    /// Whether this terminal's output should be spoken: it is the selected tab of the window
    /// in front. Only one terminal is listened to at a time; a background one records in
    /// silence, and its bell is the one voice it keeps.
    pub fn is_key_window(&self) -> bool {
        self.selected && platform::is_foreground(self.frame_hwnd)
    }

    pub fn focus_default(&self) {
        if self.screen_lines.is_some() {
            self.pane.set_focus();
        } else {
            self.input.set_focus();
        }
    }

    /// What the terminal holds, for the test of the window.
    #[cfg(target_os = "macos")]
    pub fn describe(&self) -> String {
        let (start, end) = self.rich.selection();
        let shown = self.transcript_ctrl.get_value();
        let units: Vec<u16> = shown.encode_utf16().collect();
        let line = units[..start.min(units.len())].iter().filter(|&&u| u == 10).count();
        let tail: Vec<&str> = shown.lines().collect();
        format!(
            "command line: {:?} at {}{}\ncaret: line {line} of {}, {start}..{end}: {:?}\nin step: {}\nend of what is shown:\n  | {}",
            self.input.get_value(),
            self.input.get_insertion_point(),
            if self.screen_lines.is_some() { ", in a full-screen program" } else { "" },
            tail.len(),
            tail.get(line).unwrap_or(&""),
            units.len() == self.rich.len(),
            tail[tail.len().saturating_sub(6)..].join("\n  | ")
        )
    }

    // -- The heartbeat --------------------------------------------------------------------

    pub fn tick(&mut self, now: Instant) {
        let events: Vec<PtyEvent> = match self.pty_events.lock() {
            Ok(mut queue) => queue.drain(..).collect(),
            Err(_) => Vec::new(),
        };
        let mut exit: Option<Option<u32>> = None;
        for event in events {
            match event {
                PtyEvent::Data(bytes) => self.session.data_received(&bytes),
                PtyEvent::Exited(code) => exit = Some(code),
            }
        }
        if exit.is_some() {
            self.session.update_due = None;
            self.session.process_terminated();
        } else {
            self.session.tick(now);
        }
        for event in std::mem::take(&mut self.session.events) {
            match event {
                SessionEvent::Update(update) => self.did_update(update),
                SessionEvent::CompleteLine { buffer, cursor, candidates } => self.did_complete_line(&buffer, cursor, &candidates),
                SessionEvent::Bell => self.did_ring_bell(),
                SessionEvent::Title(title) => {
                    self.title = short_title(&title);
                    self.title_changed = true;
                }
            }
        }
        if let Some(code) = exit {
            self.did_terminate(code);
        }

        let due: Vec<Scheduled> = {
            let mut due = Vec::new();
            let mut index = 0;
            while index < self.scheduled.len() {
                if self.scheduled[index].0 <= now {
                    due.push(self.scheduled.remove(index).1);
                } else {
                    index += 1;
                }
            }
            due
        };
        for action in due {
            match action {
                Scheduled::Send(bytes) => self.session.send(&bytes),
                Scheduled::Announce { generation, text } => {
                    if generation == self.quiet_generation && self.is_key_window() {
                        self.announcer.announce_now(&text, Priority::High);
                    }
                }
            }
        }
        if self.completion_deadline.is_some_and(|d| d <= now) {
            self.completion_deadline = None;
            self.completion_in_flight = None;
            if std::mem::take(&mut self.completion_remote) {
                self.remote_completed = Some(serde_json::json!({ "kind": "timeout" }));
            }
        }
        self.run_pending_command(now);
        self.flush_outbox();
        if self.selected && self.is_key_window() {
            self.announcer.tick(now);
        } else {
            self.announcer.discard_pending();
        }
    }

    /// The command the command line gave, as if typed and sent, once the shell is at its
    /// first prompt: PowerShell says when; other shells get a moment to start. It is not kept
    /// waiting forever if the shell never says.
    fn run_pending_command(&mut self, now: Instant) {
        let Some((_, asked)) = &self.pending_command else { return };
        if self.exited {
            self.pending_command = None;
            return;
        }
        let waited = now.duration_since(*asked);
        let ready = self.session.prompt_ready()
            || (!self.session.has_command_markers() && waited > Duration::from_millis(1500))
            || waited > Duration::from_secs(15);
        if !ready {
            return;
        }
        let (text, _) = self.pending_command.take().unwrap();
        let chars = text.chars().count();
        self.set_input(&text, chars);
        self.submit();
    }

    fn flush_outbox(&mut self) {
        let bytes = self.session.take_outbox();
        if !bytes.is_empty() {
            if let Some(pty) = &self.pty {
                pty.write(&bytes);
            }
        }
    }

    fn after(&mut self, delay: Duration, action: Scheduled) {
        self.scheduled.push((Instant::now() + delay, action));
    }

    // -- Sending --------------------------------------------------------------------------

    /// How long the Enter after a line waits behind its text (see `enter_delay`).
    fn enter_delay(&self) -> Duration {
        enter_delay(self.program_has_input() || self.screen_lines.is_some())
    }

    /// Sends a line the user typed. The Enter goes as a write of its own, a moment after the
    /// text: programs tell typing from pasting by how much arrives at once, and Claude Code
    /// treats anything over about sixty bytes as a paste -- so an Enter in the same write is
    /// pasted text, not "send this". Only text spanning several lines is wrapped in paste
    /// markers when the program asked for them: a program waiting on one keystroke reads a
    /// bracketed "y" as pasted text and discards it.
    fn send_text(&mut self, body: &str) {
        if !body.is_empty() {
            let multi = body.contains('\n') || body.contains('\r');
            if self.session.bracketed_paste_mode() && multi {
                self.session.send(format!("\x1b[200~{}\x1b[201~", defang_paste(body)).as_bytes());
            } else {
                self.session.send(body.as_bytes());
            }
        }
        self.flush_outbox();
        let delay = self.enter_delay();
        self.after(delay, Scheduled::Send(b"\r".to_vec()));
    }

    fn send_bytes(&mut self, bytes: &[u8]) {
        self.session.send(bytes);
        self.flush_outbox();
    }

    /// Hands the shell a key it answers for itself, along with anything typed here that it
    /// has not seen: completion and history work on the line the shell holds.
    fn send_to_shell(&mut self, bytes: &[u8]) {
        let pending = self.input.get_value();
        if !pending.is_empty() {
            self.set_input("", 0);
            self.last_command_offset = Some(self.session.transcript.length);
            self.session.send(pending.as_bytes());
        }
        if self.screen_lines.is_some() {
            self.narrator.word_motion = bytes.len() == 1 && b"wbeWBE".contains(&bytes[0]);
        }
        self.send_bytes(bytes);
    }

    fn submit(&mut self) {
        let text = self.input.get_value();
        self.vi.reset();
        self.set_input("", 0);
        self.submit_text(&text);
    }

    /// Sends a line as the command line's Enter does: from the command line, or from a
    /// browser (remote access).
    fn submit_text(&mut self, text: &str) {
        self.sent_ahead.clear();
        let typed = trim_ws(text).to_string();
        if !typed.is_empty() && !self.session.program_is_running() && self.history.last() != Some(&typed) {
            self.history.push(typed.clone());
        }
        self.history_index = None;
        self.last_command_offset = Some(self.session.transcript.length);
        let question = trim_ws(&self.live_text).to_string();
        if self.session.program_is_running() && self.screen_lines.is_none() && looks_like_question(&question) {
            self.answered = Some((question, typed.clone()));
            self.reask_armed = false;
        }
        self.pending_echo = if typed.is_empty() { None } else { Some(typed) };
        self.send_text(text);
    }

    /// Whether a program is running: at PowerShell, one the markers say is running; at the
    /// Command Prompt, which has no markers, whatever is reading keys (the prompt itself
    /// reads lines).
    pub fn program_running(&self) -> bool {
        if self.session.has_command_markers() { self.session.program_is_running() } else { self.shell_kind.prompt_reads_lines() }
    }

    /// Whether a program, not the shell's prompt, is reading what is typed now. At PowerShell
    /// the markers say; at the Command Prompt, which has none, a program reading single keys
    /// (Claude Code) does, while the prompt itself reads lines.
    pub fn program_has_input(&self) -> bool {
        if self.session.has_command_markers() { self.session.program_is_running() } else { self.wants_keys() }
    }

    /// Whether the program running reads single keys rather than lines -- a "press 1 to 5"
    /// menu, `choice`, Claude Code -- so a key it is waiting for should not wait for Enter.
    /// Not while a full-screen program has the screen: every key goes to it already.
    pub fn wants_keys(&self) -> bool {
        if self.exited || self.screen_lines.is_some() || !self.program_running() {
            return false;
        }
        let Some(pty) = &self.pty else { return false };
        #[cfg(windows)]
        let console = pty.pid;
        #[cfg(target_os = "macos")]
        let console = pty.terminal();
        crate::console_mode::input_mode(console) == Some(crate::console_mode::InputMode::Keys)
    }

    /// A digit typed on an empty command line goes straight to a program reading single keys,
    /// which would otherwise wait for an Enter it never asked for.
    fn send_ahead(&mut self, ch: char) -> bool {
        if !ch.is_ascii_digit() || !self.input.get_value().is_empty() || !settings::get().direct_number_keys || !self.wants_keys() {
            return false;
        }
        self.sent_ahead.push(ch);
        self.send_bytes(&[ch as u8]);
        true
    }

    /// Sets the command line's text and caret without raising a change event of our own.
    fn set_input(&mut self, text: &str, caret_chars: usize) {
        // Only a real change replaces the text: replacing it with itself is still a change to
        // the field, and a moving caret should be the only thing that happened.
        if self.input.get_value() != text {
            self.input.change_value(text);
        }
        let caret = utf16_index(text, caret_chars) as i64;
        self.input.set_insertion_point(caret);
        self.input_shadow = (text.to_string(), caret_chars);
    }

    fn input_caret(&self) -> usize {
        let text = self.input.get_value();
        char_index(&text, self.input.get_insertion_point().max(0) as usize)
    }

    /// The user typed into the command line: in vi insert mode, the change is one undo step
    /// with whatever else is typed before Escape.
    fn input_changed(&mut self) {
        let text = self.input.get_value();
        let caret = self.input_caret();
        if self.vi_active() && self.vi.mode == ViMode::Insert {
            let (old, old_caret) = self.input_shadow.clone();
            self.vi.note_insert_edit(&old.chars().collect::<Vec<_>>(), old_caret);
        }
        self.input_shadow = (text, caret);
    }

    // -- The command line's keys ----------------------------------------------------------

    fn vi_active(&self) -> bool {
        settings::get().vi_command_line && !self.session.program_is_running()
    }

    /// Whether Up and Down at the prompt recall history here, in the command line, rather
    /// than going to the shell: whenever the shell reports its prompt and nothing else is
    /// running. A recalled command is then on the line to hear, edit and send.
    fn local_history(&self) -> bool {
        self.session.has_command_markers() && !self.session.program_is_running()
    }

    fn input_key_down(&mut self, code: i32, shift: bool, alt: bool, ctrl: bool) -> bool {
        if self.exited {
            return true;
        }
        // On the Mac pasting is Command-V, the menu's, and Control-V is the program's.
        let paste_chord = ctrl && !alt && !shift && code == 'V' as i32 && cfg!(windows);
        if paste_chord || (shift && !ctrl && code == WXK_INSERT) {
            self.paste();
            return true;
        }
        // Ctrl+R in vi's normal mode is redo.
        let vi_redo = ctrl && code == 'R' as i32 && self.vi_active() && self.vi.mode == ViMode::Normal;
        if !vi_redo {
            let (from, to) = self.input.get_selection();
            let has_text = !self.input.get_value().is_empty();
            if let Some(bytes) = keys::encode_from_command_line(code, shift, alt, ctrl, has_text, from != to) {
                self.sent_ahead.clear();
                self.send_to_shell(&bytes);
                return true;
            }
        }

        if self.vi_active() {
            if let Some(handled) = self.vi_key_down(code, ctrl) {
                return handled;
            }
        } else if self.vi.mode == ViMode::Normal {
            self.vi.reset();
        }

        if self.keys_to_program(code, alt, ctrl) {
            if let Some(bytes) = keys::encode_special(code, shift, alt, ctrl, self.session.application_cursor_keys()) {
                self.sent_ahead.clear();
                self.send_bytes(&bytes);
            }
            return true;
        }

        match code {
            // Not "send the line": the program may give these a meaning of their own.
            WXK_RETURN | WXK_NUMPAD_ENTER if ctrl || shift => {
                if let Some(bytes) = keys::encode_special(code, shift, alt, ctrl, false) {
                    self.sent_ahead.clear();
                    self.send_to_shell(&bytes);
                }
                true
            }
            WXK_RETURN | WXK_NUMPAD_ENTER => {
                self.submit();
                true
            }
            WXK_BACK if !ctrl && !alt && !self.sent_ahead.is_empty() && self.input.get_value().is_empty() && self.wants_keys() => {
                // Takes back a digit that went straight to the program, and says so: the empty
                // command line has nothing of its own to say.
                if let Some(digit) = self.sent_ahead.pop() {
                    self.send_bytes(&[0x7f]);
                    self.announcer.announce_now(&format!("{digit} taken back"), Priority::High);
                }
                true
            }
            WXK_ESCAPE => {
                self.sent_ahead.clear();
                self.send_to_shell(&[0x1b]);
                true
            }
            WXK_TAB | WXK_NUMPAD_TAB if !ctrl => {
                if shift {
                    self.send_to_shell(b"\x1b[Z");
                } else {
                    self.complete();
                }
                true
            }
            WXK_UP | WXK_NUMPAD_UP if !alt && !ctrl => {
                if self.local_history() {
                    self.recall_history(true);
                } else {
                    self.expect_selection();
                    self.send_to_shell(b"\x1b[A");
                }
                true
            }
            WXK_DOWN | WXK_NUMPAD_DOWN if !alt && !ctrl => {
                if self.local_history() {
                    self.recall_history(false);
                } else {
                    self.expect_selection();
                    self.send_to_shell(b"\x1b[B");
                }
                true
            }
            _ => false,
        }
    }

    /// Whether an editing key on the command line belongs to the program instead. With text
    /// on the line, Left, Right and the rest move through it, to review it. With the line
    /// empty there is nothing here to move through, so when the program running reads single
    /// keys -- a slider or menu that Left and Right change, a remote shell holding the line
    /// that Tab completed -- they go to it, as in any other terminal. Backspace stays here
    /// while there are digits sent ahead to take back.
    fn keys_to_program(&self, code: i32, alt: bool, ctrl: bool) -> bool {
        let editing = matches!(
            code,
            WXK_LEFT | WXK_RIGHT | WXK_HOME | WXK_END | WXK_DELETE | WXK_NUMPAD_LEFT | WXK_NUMPAD_RIGHT | WXK_NUMPAD_HOME | WXK_NUMPAD_END | WXK_NUMPAD_DELETE
        ) || (code == WXK_BACK && self.sent_ahead.is_empty());
        editing && !alt && !(ctrl && code == WXK_BACK) && self.input.get_value().is_empty() && self.wants_keys()
    }

    fn input_char(&mut self, code: i32, alt: bool, ctrl: bool) -> bool {
        if self.exited {
            return true;
        }
        // Enter, Escape and Tab are acted on as keys. Should their characters arrive anyway,
        // a single-line edit field answers each with the system beep: they stop here.
        if matches!(code, 0x0d | 0x0a | 0x1b | 0x09) {
            return true;
        }
        if !ctrl && !alt && char::from_u32(code as u32).is_some_and(|ch| self.send_ahead(ch)) {
            return true;
        }
        if !(self.vi_active() && self.vi.mode == ViMode::Normal) {
            return false;
        }
        let Some(key) = char::from_u32(code as u32) else { return true };
        // Ctrl with Alt is AltGr, which is how ~ [ { and friends are typed on many layouts.
        if ctrl && !alt && key != '\u{12}' {
            return true;
        }
        if key.is_control() && key != '\u{12}' {
            return true;
        }
        self.vi_normal_key(key);
        true
    }

    /// vi-style keys that arrive as key codes: Escape, Backspace, Delete, Control-R. Returns
    /// None for keys that keep their usual jobs (Enter, arrows, Tab).
    fn vi_key_down(&mut self, code: i32, ctrl: bool) -> Option<bool> {
        let text: Vec<char> = self.input.get_value().chars().collect();
        let mut caret = self.input_caret();
        if self.vi.mode == ViMode::Insert {
            if code != WXK_ESCAPE {
                return None;
            }
            let effects = self.vi.escape(&text, &mut caret);
            let line: String = text.iter().collect();
            self.set_input(&line, caret);
            self.report(effects);
            return Some(true);
        }
        match code {
            WXK_RETURN | WXK_NUMPAD_ENTER | WXK_LEFT | WXK_RIGHT | WXK_HOME | WXK_END | WXK_UP | WXK_DOWN | WXK_TAB => None,
            WXK_ESCAPE => {
                let effects = self.vi.escape(&text, &mut caret);
                self.report(effects);
                Some(true)
            }
            WXK_BACK => {
                self.vi_normal_key('h');
                Some(true)
            }
            WXK_DELETE => {
                self.vi_normal_key('x');
                Some(true)
            }
            c if ctrl && c == 'R' as i32 => {
                self.vi_normal_key('\u{12}');
                Some(true)
            }
            // Characters arrive as char events.
            _ => Some(false),
        }
    }

    fn vi_normal_key(&mut self, key: char) {
        let mut text: Vec<char> = self.input.get_value().chars().collect();
        let mut caret = self.input_caret();
        let effects = self.vi.normal(key, &mut text, &mut caret);
        let line: String = text.iter().collect();
        self.set_input(&line, caret);
        self.report(effects);
    }

    /// Says what a vi command did, as one announcement: a second would cut the first off.
    fn report(&mut self, effects: Vec<Effect>) {
        let mut phrases = Vec::new();
        for effect in effects {
            match effect {
                Effect::Say(s) => phrases.push(describing(&s)),
                Effect::Message(m) => phrases.push(m),
                Effect::Deleted(s) => phrases.push(format!("{} deleted", describing(&s))),
                Effect::Yanked(s) => phrases.push(format!("yanked {}", describing(&s))),
                Effect::Pasted(s) => phrases.push(format!("pasted {}", describing(&s))),
                Effect::History { older } => {
                    if self.local_history() {
                        self.recall_history(older);
                    } else {
                        self.send_to_shell(if older { b"\x1b[A" } else { b"\x1b[B" });
                    }
                }
                Effect::Invalid => wxdragon::bell(),
            }
        }
        let said = phrases.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(", ");
        if !said.is_empty() {
            self.announcer.announce_now(&said, Priority::High);
        }
    }

    /// Up and Down: the commands run before, newest first, on the command line to hear, edit
    /// and send. What was being typed is kept and comes back past the newest.
    fn recall_history(&mut self, older: bool) {
        if self.history.is_empty() {
            self.announcer.announce_now("No history", Priority::High);
            return;
        }
        let next = match (self.history_index, older) {
            (None, true) => {
                self.history_draft = self.input.get_value();
                Some(self.history.len() - 1)
            }
            (None, false) => {
                self.announcer.announce_now("End of history", Priority::High);
                return;
            }
            (Some(0), true) => {
                self.announcer.announce_now("Start of history", Priority::High);
                return;
            }
            (Some(i), true) => Some(i - 1),
            (Some(i), false) if i + 1 < self.history.len() => Some(i + 1),
            (Some(_), false) => None,
        };
        self.history_index = next;
        let text = match next {
            Some(i) => self.history[i].clone(),
            None => self.history_draft.clone(),
        };
        let length = text.chars().count();
        self.set_input(&text, length);
        self.vi.reset();
        let spoken = if text.is_empty() { "blank".to_string() } else { text };
        self.announcer.announce_now(&spoken, Priority::High);
    }

    /// Tab. At the shell's prompt the shell completes the line and hands it back (see the
    /// integration); the caret goes to the shell too, so completion happens where it is.
    fn complete(&mut self) {
        if !self.local_history() || !self.shell_kind.hands_back_lines() {
            // Anything else -- a program, a remote shell -- gets the Tab itself, after what is
            // typed here.
            self.send_to_shell(&[0x09]);
            return;
        }
        let text = self.input.get_value();
        let caret = self.input_caret();
        let after = text.chars().count().saturating_sub(caret);
        self.set_input("", 0);
        let mut bytes = text.as_bytes().to_vec();
        for _ in 0..after {
            bytes.extend_from_slice(b"\x1b[D");
        }
        bytes.push(0x09);
        self.send_bytes(&bytes);
        self.completion_in_flight = Some(text);
        self.completion_deadline = Some(Instant::now() + Duration::from_secs(2));
        self.completion_remote = false;
    }

    /// Tab from a browser's command line. At PowerShell's prompt the shell completes the
    /// browser's line and it goes back there, as `complete` does for the command line here.
    /// Anywhere else the line and a Tab go to the shell, which completes it on its own line,
    /// and the browser is told its line is there now.
    /// `cursor` counts UTF-16 units, as the browser's does.
    fn remote_complete(&mut self, text: &str, cursor: usize) {
        let length = text.chars().count();
        let after = length - char_index(text, cursor);
        let mut bytes = text.replace("\r\n", " ").replace(['\r', '\n'], " ").into_bytes();
        for _ in 0..after {
            bytes.extend_from_slice(b"\x1b[D");
        }
        bytes.push(0x09);
        if self.local_history() && self.shell_kind.hands_back_lines() {
            self.send_bytes(&bytes);
            self.completion_in_flight = Some(text.to_string());
            self.completion_deadline = Some(Instant::now() + Duration::from_secs(2));
            self.completion_remote = true;
        } else {
            if !text.is_empty() {
                self.last_command_offset = Some(self.session.transcript.length);
            }
            self.send_bytes(&bytes);
            self.remote_completed = Some(serde_json::json!({ "kind": "shell" }));
        }
    }

    fn did_complete_line(&mut self, buffer: &str, cursor: usize, candidates: &[String]) {
        let sent = self.completion_in_flight.take();
        self.completion_deadline = None;
        let remote = std::mem::take(&mut self.completion_remote);
        let caret = char_index(buffer, cursor);
        if !remote {
            self.set_input(buffer, caret);
            self.input.set_focus();
        }
        let mut said = if sent.as_deref() == Some(buffer) {
            "No unique completion.".to_string()
        } else {
            completed_word(buffer, caret)
        };
        if !candidates.is_empty() {
            let shown: Vec<&str> = candidates.iter().take(20).map(String::as_str).collect();
            said.push_str(&format!(" {} possibilities: {}", candidates.len(), shown.join(", ")));
            if candidates.len() > shown.len() {
                said.push_str(", and more");
            }
        }
        let said = trim_ws(&said).to_string();
        if remote {
            self.remote_completed = Some(serde_json::json!({ "kind": "line", "buffer": buffer, "cursor": cursor, "said": said }));
        } else if !said.is_empty() {
            self.announcer.announce_now(&said, Priority::High);
        }
    }

    /// Ctrl+V. A single line is inserted for review, exactly as if typed. A paste with line
    /// breaks in it is not flattened -- they carry meaning, like a here-string's end or the
    /// body of a loop -- so it is saved as a script, and the command that runs it is put on
    /// the line: still a command to look at before it runs, and the transcript records
    /// exactly what ran. While a program is running, the lines go to it as a paste.
    pub fn paste(&mut self) {
        if self.exited {
            return;
        }
        let Some(pasted) = Clipboard::get().get_text() else { return };
        let normalized = pasted.replace("\r\n", "\n").replace('\r', "\n");
        if self.screen_lines.is_some() {
            self.paste_to_program(&normalized);
            return;
        }
        let line = normalized.strip_suffix('\n').unwrap_or(&normalized).to_string();
        if !line.contains('\n') {
            self.input.write_text(&line);
            return;
        }
        if self.program_has_input() {
            // A running program (Claude Code, a REPL) gets the lines as a paste, as it would in
            // any terminal: a script is only for the shell's own prompt.
            self.send_to_shell(&[]);
            self.paste_to_program(&normalized);
            let count = line.matches('\n').count() + 1;
            self.announcer.announce_now(&format!("Pasted {count} lines to the program"), Priority::High);
            return;
        }
        let ended = if normalized.ends_with('\n') { normalized.clone() } else { format!("{normalized}\n") };
        let count = ended.matches('\n').count();
        if self.shell_kind == ShellKind::Other {
            // A shell AccessTerm knows nothing about gets the paste as a paste.
            self.send_to_shell(&[]);
            let body = if self.session.bracketed_paste_mode() { format!("\x1b[200~{}\x1b[201~", defang_paste(&ended)) } else { ended.clone() };
            self.send_bytes(body.as_bytes());
            self.announcer.announce_now(&format!("Pasted {count} lines to the shell"), Priority::High);
            return;
        }
        let Some(command) = self.save_as_script(&ended) else {
            self.announcer.announce_now("Paste failed: could not save it as a script", Priority::High);
            return;
        };
        let length = command.chars().count();
        self.set_input(&command, length);
        self.announcer
            .announce_now(&format!("Pasted {count} lines as a script; Enter runs it"), Priority::High);
    }

    /// Saves lines (ending in a line break) as a script for the shell, and gives the command
    /// that runs it. None for a shell AccessTerm does not know, or when it cannot be saved.
    fn save_as_script(&self, ended: &str) -> Option<String> {
        let sequence = PASTE_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
        let dir = paste_folder()?;
        let (file, bytes, command) = shell::paste_script(self.shell_kind, dir, sequence, ended)?;
        // A new file only: never one already there.
        let written = std::fs::OpenOptions::new().write(true).create_new(true).open(&file).and_then(|mut f| {
            use std::io::Write;
            f.write_all(&bytes)
        });
        written.ok().map(|_| command)
    }

    /// A paste while a program owns the screen goes straight to it, line breaks as carriage
    /// returns, marked as a paste when the program asked (vim does, so autoindent stays off).
    fn paste_to_program(&mut self, normalized: &str) {
        let inner = defang_paste(normalized).replace('\n', "\r");
        let body = if self.session.bracketed_paste_mode() { format!("\x1b[200~{inner}\x1b[201~") } else { inner };
        self.send_bytes(body.as_bytes());
    }

    // -- Program input pane (full-screen programs) ----------------------------------------

    fn pane_key_down(&mut self, code: i32, shift: bool, alt: bool, ctrl: bool) -> bool {
        if self.exited {
            return true;
        }
        // The app's own shortcuts are not the program's.
        if crate::keymap::is_bound(code, ctrl, alt, shift) {
            return false;
        }
        let app = self.session.application_cursor_keys();
        if let Some(bytes) = keys::encode_special(code, shift, alt, ctrl, app) {
            self.send_to_shell(&bytes);
            return true;
        }
        false
    }

    fn pane_char(&mut self, code: i32, alt: bool, ctrl: bool) -> bool {
        if self.exited || code <= 0 {
            return true;
        }
        let Some(ch) = char::from_u32(code as u32) else { return true };
        if (ch as u32) < 0x20 || ch as u32 == 0x7f {
            // A control character the keyboard produced (Ctrl+letter and friends).
            let mut bytes = Vec::new();
            if alt && !ctrl {
                bytes.push(0x1b);
            }
            bytes.push(ch as u8);
            self.send_to_shell(&bytes);
            return true;
        }
        // Option is how @ and # are typed on some Mac keyboards: the character is what was meant.
        let bytes = keys::encode_char(ch, alt && cfg!(windows), ctrl);
        self.send_to_shell(&bytes);
        true
    }

    // -- Transcript keys ------------------------------------------------------------------

    fn transcript_key_down(&mut self, code: i32, shift: bool, alt: bool, ctrl: bool) -> bool {
        if code == WXK_F3 && !ctrl && !alt {
            let text = self.find_text.clone();
            if text.is_empty() {
                self.announcer.announce_now(&format!("Nothing to find yet. {} to find.", keymap::hint("find")), Priority::High);
            } else {
                self.find(&text, !shift);
            }
            return true;
        }
        // The rich edit acts on these at key down, and being read-only it beeps: they edit
        // nothing here, so they stop here.
        if !alt && matches!(code, WXK_RETURN | WXK_NUMPAD_ENTER | WXK_BACK | WXK_DELETE | WXK_NUMPAD_DELETE) {
            return true;
        }
        false
    }

    /// Typing in the transcript is typing a command: the key goes to the command line (or
    /// the program), and focus with it.
    fn transcript_char(&mut self, code: i32, alt: bool, ctrl: bool) -> bool {
        // Option types characters on a Mac: @ and # on some keyboards.
        let alt = alt && cfg!(windows);
        // Enter, Ctrl+Enter, Backspace and Escape edit nothing here, and a read-only rich edit
        // answers each with the system beep: they stop here. Tab is left for moving focus.
        if matches!(code, 0x0d | 0x0a | 0x08 | 0x1b) && !alt {
            return true;
        }
        if self.exited || code < 0x20 || ctrl || alt {
            return false;
        }
        let Some(ch) = char::from_u32(code as u32) else { return false };
        if self.screen_lines.is_some() {
            self.pane.set_focus();
            self.send_to_shell(&keys::encode_char(ch, false, false));
        } else {
            self.input.set_focus();
            if !self.send_ahead(ch) {
                self.input.set_insertion_point_end();
                self.input.write_text(&ch.to_string());
            }
        }
        true
    }

    // -- Transcript text ------------------------------------------------------------------

    /// Offset of the start of the last line that has any content.
    fn last_line_start(&self) -> usize {
        if let Some(screen) = &self.screen_lines {
            let mut offset = 0;
            let mut last = 0;
            for row in screen {
                if !is_blank(row) {
                    last = offset;
                }
                offset += utf16_len(row) + 1;
            }
            return last;
        }
        let transcript = &self.session.transcript;
        for (index, line) in transcript.lines.iter().enumerate().rev() {
            if !is_blank(line) {
                return transcript.offsets[index];
            }
        }
        0
    }

    fn is_caret_at_end(&self) -> bool {
        let (_, end) = self.rich.selection();
        end >= self.last_line_start()
    }

    /// Whether new output should scroll the view: the caret only means "where I am reading"
    /// while the transcript has focus.
    fn should_follow_output(&self) -> bool {
        !self.transcript_ctrl.has_focus() || self.is_caret_at_end()
    }

    fn move_caret(&self, offset: usize) {
        let offset = offset.min(self.rich.len());
        self.rich.set_selection(offset, offset);
    }

    /// The line the caret is on, spaces collapsed: column padding is dead air when spoken.
    fn caret_line_text(&self) -> String {
        let (start, _) = self.rich.selection();
        if let Some(screen) = &self.screen_lines {
            let mut offset = 0;
            for row in screen {
                let end = offset + utf16_len(row);
                if start <= end {
                    return collapse_spaces(row);
                }
                offset = end + 1;
            }
            return String::new();
        }
        let transcript = &self.session.transcript;
        if transcript.lines.is_empty() {
            return String::new();
        }
        let line = transcript.line_at(start);
        collapse_spaces(&transcript.lines[line])
    }

    /// Moves the caret, takes focus, and says what was landed on -- once. The caret moves
    /// before focus arrives, so the screen reader's own focus announcement reads the right
    /// line; the announcement a moment later says the thing asked for in the app's words.
    fn land_caret(&mut self, offset: usize, announcing: Option<String>) {
        self.move_caret(offset);
        self.transcript_ctrl.set_focus();
        let spoken = announcing.unwrap_or_else(|| self.caret_line_text());
        if is_blank(&spoken) {
            return;
        }
        self.quiet_generation += 1;
        let generation = self.quiet_generation;
        self.after(Duration::from_millis(100), Scheduled::Announce { generation, text: spoken });
    }

    // -- Command blocks -------------------------------------------------------------------

    fn caret_line(&self) -> usize {
        let (start, _) = self.rich.selection();
        self.session.transcript.line_at(start)
    }

    fn navigable_blocks(&self) -> Vec<CommandBlock> {
        self.session.command_blocks().into_iter().filter(|b| !b.command.is_empty()).collect()
    }

    fn block_index(line: usize, blocks: &[CommandBlock]) -> Option<usize> {
        blocks.iter().rposition(|b| b.all_lines().start <= line)
    }

    fn announcement(block: &CommandBlock) -> String {
        if block.failed() {
            format!("{}, exit code {}", block.command, block.exit_code.unwrap_or(0))
        } else {
            block.command.clone()
        }
    }

    fn land_on(&mut self, block: &CommandBlock) {
        let offset = self.session.transcript.offset_of_line(block.command_line());
        self.land_caret(offset, Some(Self::announcement(block)));
    }

    pub fn step_command(&mut self, delta: i32) {
        if self.screen_lines.is_some() {
            self.announcer.announce_now("Not available while a full-screen program is running", Priority::High);
            return;
        }
        let blocks = self.navigable_blocks();
        if blocks.is_empty() {
            self.announcer.announce_now("No commands to move between", Priority::High);
            return;
        }
        let line = self.caret_line();

        if let Some(here) = Self::block_index(line, &blocks) {
            let turns = &blocks[here].turns;
            if !turns.is_empty() {
                let turn = turns.iter().rposition(|t| t.all_lines().start <= line);
                if delta > 0 {
                    let next = turn.map_or(0, |t| t + 1);
                    if next < turns.len() {
                        let target = turns[next].clone();
                        self.land_on(&target);
                        return;
                    }
                } else if let Some(turn) = turn {
                    let target = if line > turns[turn].command_line() {
                        turns[turn].clone()
                    } else if turn > 0 {
                        turns[turn - 1].clone()
                    } else {
                        blocks[here].clone()
                    };
                    self.land_on(&target);
                    return;
                }
            }
        }

        let current = Self::block_index(line, &blocks);
        let mut target = current.map_or(if delta < 0 { blocks.len() as i64 } else { -1 }, |c| c as i64) + delta as i64;
        if delta < 0 {
            if let Some(current) = current {
                if line > blocks[current].command_line() {
                    target = current as i64;
                }
            }
        }
        if target < 0 || target as usize >= blocks.len() {
            let message = if delta < 0 { "No previous command" } else { "No next command" };
            self.announcer.announce_now(message, Priority::High);
            return;
        }
        let block = blocks[target as usize].clone();
        self.land_on(&block);
    }

    /// Alt+Shift+Up and Down: inside a Claude Code session, the line before or after the
    /// caret that starts a message (a question, a reply, a tool, ...), spoken by itself. From
    /// the middle of a message, back goes to its start first.
    pub fn step_message(&mut self, delta: i32) {
        if self.screen_lines.is_some() {
            self.announcer.announce_now("Not available while a full-screen program is running", Priority::High);
            return;
        }
        let blocks = self.navigable_blocks();
        let line = self.caret_line();
        let Some(block) = Self::block_index(line, &blocks).map(|i| &blocks[i]).filter(|b| !b.turns.is_empty()) else {
            self.announcer.announce_now("Not in a Claude Code session", Priority::High);
            return;
        };
        let lines = &self.session.transcript.lines;
        let range = block.all_lines();
        let end = range.end.min(lines.len());
        let target = if delta > 0 {
            (line + 1..end).find(|&l| starts_message(&lines[l]))
        } else {
            (range.start..line.min(end)).rev().find(|&l| starts_message(&lines[l]))
        };
        match target {
            Some(target) => {
                let offset = self.session.transcript.offset_of_line(target);
                self.land_caret(offset, None);
            }
            None => {
                let message = if delta < 0 { "No previous message" } else { "No next message" };
                self.announcer.announce_now(message, Priority::High);
            }
        }
    }

    pub fn copy_block_output(&mut self) {
        if self.screen_lines.is_some() {
            self.announcer.announce_now("Not available while a full-screen program is running", Priority::High);
            return;
        }
        let blocks = self.session.command_blocks();
        let line = self.caret_line();
        let Some(index) = Self::block_index(line, &blocks).or(blocks.len().checked_sub(1)) else {
            self.announcer.announce_now("No output to copy", Priority::High);
            return;
        };
        let block = &blocks[index];
        let source = block.turns.iter().rev().find(|t| t.all_lines().start <= line).unwrap_or(block);
        let lines = &self.session.transcript.lines;
        let start = source.output_lines.start.min(lines.len());
        let end = source.output_lines.end.min(lines.len());
        if start >= end {
            self.announcer.announce_now("No output to copy", Priority::High);
            return;
        }
        let text = lines[start..end].join(platform::LINE_BREAK) + platform::LINE_BREAK;
        let count = end - start;
        self.copy_to_clipboard(&text, &format!("Copied output, {count} {}", if count == 1 { "line" } else { "lines" }));
    }

    pub fn copy_all(&mut self) {
        let text = self.session.transcript.lines.join(platform::LINE_BREAK);
        self.copy_to_clipboard(&text, "Copied entire transcript");
    }

    fn copy_to_clipboard(&mut self, text: &str, announce: &str) {
        if Clipboard::get().set_text(text) {
            self.announcer.announce_now(announce, Priority::High);
        } else {
            self.announcer.announce_now("Could not copy", Priority::High);
        }
    }

    fn append_external(&mut self, lines: &[String]) {
        self.remote_generation += 1;
        self.session.append_external(lines);
        self.mirror_appended(lines);
    }

    fn mirror_appended(&mut self, lines: &[String]) {
        if lines.is_empty() || self.screen_lines.is_some() {
            return;
        }
        let follow = self.should_follow_output();
        self.rich.append_lines(lines, follow);
    }

    /// Blank lines went from the end of the transcript (see Session::drop_blank_tail): the
    /// text goes from `offset` on. A caret that was in them is left at the end.
    fn mirror_truncated(&mut self, offset: usize) {
        self.last_command_offset = self.last_command_offset.filter(|&o| o <= offset);
        if self.screen_lines.is_some() || offset >= self.rich.len() {
            return;
        }
        let follow = self.should_follow_output();
        let length = self.rich.len() - offset;
        self.rich.replace(offset, length, "", follow);
    }

    fn mirror_edits(&mut self, edits: &[crate::transcript::Edit]) {
        if edits.is_empty() || self.screen_lines.is_some() {
            return;
        }
        let follow = self.should_follow_output();
        for edit in edits {
            self.rich.replace(edit.location, edit.length, &edit.text, follow);
            let delta = utf16_len(&edit.text) as isize - edit.length as isize;
            if let Some(offset) = self.last_command_offset {
                if offset >= edit.location + edit.length {
                    self.last_command_offset = Some((offset as isize + delta).max(0) as usize);
                }
            }
        }
    }

    // -- What is said ---------------------------------------------------------------------

    /// `skip_edits`: the redrawn lines were said another way (as the selected item).
    fn announce_update(&mut self, update: &TerminalUpdate, extra: Vec<String>, already_spoken: &str, skip_edits: bool) {
        let s = settings::get();
        self.news.speak_prompt = s.speak_prompt;
        self.announcer.add_periods = s.add_periods;
        let mut lines = self.news.news(update);
        if skip_edits {
            let redrawn: std::collections::HashSet<&str> = update.edits.iter().map(|e| e.text.as_str()).collect();
            lines.retain(|l| !redrawn.contains(l.as_str()));
        }
        // The question, said when it was asked, is not said again when it becomes a line,
        // with or without the answer echoed after it.
        lines.retain(|l| {
            let text = trim_ws(l);
            !((!already_spoken.is_empty() && text == already_spoken) || self.is_answered(text))
        });
        self.drop_echo(&mut lines, update);
        let key_window = self.is_key_window();
        if ((!key_window || !self.announcer.enabled) && !self.remote_watched) || self.enter_pending() {
            return;
        }
        // The current line is often the last line just printed: said once, not twice.
        let extra: Vec<String> = extra.into_iter().filter(|e| !lines.iter().any(|l| trim_ws(l) == trim_ws(e))).collect();
        lines.extend(extra);
        prepare_speech(&mut lines, update, s.announce_colors);
        self.tell_remote(&lines);
        if key_window {
            self.announcer.enqueue_output(lines, update);
        }
    }

    /// Whether the Enter of a line just sent is still on its way (see `enter_delay`). Until it
    /// arrives, what the program shows is its reaction to the text being typed -- the text
    /// in its input box, the suggestions it offers for it -- not news, and it is not said.
    fn enter_pending(&self) -> bool {
        self.scheduled.iter().any(|(_, action)| matches!(action, Scheduled::Send(bytes) if bytes.as_slice() == b"\r"))
    }

    /// Whether this is the question the user answered last, as the screen shows it now:
    /// alone, or with the answer echoed after it.
    fn is_answered(&self, text: &str) -> bool {
        let Some((question, answer)) = &self.answered else { return false };
        let Some(rest) = text.strip_prefix(question.as_str()) else { return false };
        let rest = trim_ws(rest);
        rest.is_empty() || rest == answer.as_str()
    }

    fn expect_selection(&mut self) {
        if self.screen_lines.is_none() && settings::get().track_selection {
            self.selection_due = Some(Instant::now() + Duration::from_millis(1500));
        }
    }

    /// After Up or Down went to a program, the item its redraw selected, if one can be told.
    fn take_selection(&mut self, update: &TerminalUpdate) -> Option<String> {
        let due = self.selection_due?;
        if Instant::now() > due {
            self.selection_due = None;
            return None;
        }
        if update.edits.is_empty() {
            return None;
        }
        self.selection_due = None;
        selected_item(&update.edits)
    }

    /// Drops the echo of the command just sent, wherever the markers did not catch it. It
    /// comes back once, right after the command goes, so it is matched once and forgotten.
    fn drop_echo(&mut self, lines: &mut Vec<String>, update: &TerminalUpdate) {
        let Some(echo) = self.pending_echo.clone() else { return };
        if !update.user_echo_lines.is_empty() {
            self.pending_echo = None;
            return;
        }
        if let Some(index) = lines.iter().position(|l| is_echo(l, &echo)) {
            lines.remove(index);
            self.pending_echo = None;
        }
    }

    /// A program's question, when this batch brought a new one: a prompt that waits for an
    /// answer never ends in a newline, so nothing else would ever say it.
    fn live_question(&mut self, update: &TerminalUpdate) -> Vec<String> {
        if !update.program_is_running {
            self.announced_live_text.clear();
            self.live_news.reset();
            return vec![];
        }
        if update.live_text_is_user_echo {
            return vec![];
        }
        let question = trim_ws(&update.live_text).to_string();
        if question.is_empty() {
            return vec![];
        }
        // The same question on a fresh line after the last one was answered is asked again
        // (one per file, say), and is said again.
        let asked_again = self.reask_armed
            && !update.live_text_is_fallback
            && self.answered.as_ref().is_some_and(|(q, _)| *q == question);
        if asked_again {
            self.answered = None;
            self.reask_armed = false;
            self.live_news.note(&update.live_text);
            self.announced_live_text = question.clone();
            return vec![question];
        } else if question == self.announced_live_text || self.is_answered(&question) {
            return vec![];
        }
        self.announced_live_text = question;
        // What changed in it: the cursor's line when it changed (what it added, when it grew),
        // and what shows under it once. Not the line just sent, shown back in the program's
        // input box before it takes it.
        let echo = self.pending_echo.clone();
        let mut news = self.live_news.news(&update.live_text, update.live_text_is_fallback);
        news.retain(|line| !echo.as_deref().is_some_and(|echo| is_echo(line, echo)));
        news
    }

    fn set_passthrough(&mut self, on: bool) {
        if on {
            let input_had_focus = self.input.has_focus();
            let pending = self.input.get_value();
            if !pending.is_empty() {
                self.set_input("", 0);
                self.session.send(pending.as_bytes());
                self.flush_outbox();
            }
            self.vi.reset();
            self.input_label.set_label("Pro&gram input");
            self.input.hide();
            self.pane.show(true);
            self.panel.layout();
            if input_had_focus {
                self.pane.set_focus();
            }
        } else {
            let pane_had_focus = self.pane.has_focus();
            self.input_label.set_label("Co&mmand line");
            self.pane.hide();
            self.input.show(true);
            self.panel.layout();
            if pane_had_focus {
                self.input.set_focus();
            }
        }
    }

    /// What a browser watching this terminal should hear (remote access).
    fn tell_remote(&mut self, lines: &[String]) {
        if !self.remote_watched {
            return;
        }
        let add_periods = settings::get().add_periods;
        // Said as the screen reader here hears it: each line on its own, blank lines and
        // lines of nothing but drawing left out.
        for text in crate::announcer::speakable(lines) {
            if self.remote_speech.len() < 500 {
                self.remote_speech.push(if add_periods { crate::announcer::with_period(&text) } else { text });
            }
        }
    }

    fn did_update(&mut self, mut update: TerminalUpdate) {
        self.remote_generation += 1;
        let key_window = self.is_key_window();
        if let Some(screen) = update.alternate_screen.take() {
            let previous = self.screen_lines.take();
            if previous.as_ref() != Some(&screen) {
                let mut text = String::new();
                let mut length = 0;
                for row in &screen {
                    text.push_str(row);
                    text.push('\n');
                    length += utf16_len(row) + 1;
                }
                self.rich.set_all(&text, length);
            }
            match previous {
                None => {
                    self.announcer.discard_pending();
                    // Establish the cursor position now. Otherwise the first
                    // arrow key merely establishes a baseline and goes unheard.
                    if let Some(frame) = &update.alternate_frame {
                        self.narrator.narrate(frame);
                    }
                    self.set_passthrough(true);
                    self.tell_remote(&["Full-screen program started".to_string()]);
                    if key_window {
                        self.announcer.announce_now("Full-screen program started", Priority::High);
                    }
                }
                Some(previous) if key_window || self.remote_watched => {
                    let s = settings::get();
                    let mut narration: Option<Vec<String>> = None;
                    if s.track_cursor {
                        if let Some(frame) = &update.alternate_frame {
                            self.narrator.speaks_symbols = s.speak_symbols;
                            self.narrator.indentation = s.indentation;
                            self.narrator.repeat_threshold = s.repeat_threshold;
                            narration = self.narrator.narrate(frame);
                            if s.indentation == Indentation::Tones && key_window {
                                if let Some(tone) = self.narrator.last_tone {
                                    tone::play(tone);
                                }
                            }
                        }
                    }
                    match narration {
                        Some(narration) => {
                            if !narration.is_empty() {
                                self.tell_remote(&[narration.join(" ")]);
                                if key_window {
                                    self.announcer.announce_now(&narration.join("\n"), Priority::High);
                                }
                            }
                        }
                        None => {
                            let mut changed = Vec::new();
                            for (i, row) in screen.iter().enumerate() {
                                if i >= previous.len() || previous[i] != *row {
                                    changed.push(row.clone());
                                    if changed.len() >= 10 {
                                        break;
                                    }
                                }
                            }
                            self.tell_remote(&changed);
                            if key_window {
                                self.announcer.enqueue(changed);
                            }
                        }
                    }
                }
                Some(_) => {}
            }
            if let Some(frame) = update.alternate_frame {
                // The review caret goes where the program's cursor is, quietly, so leaving
                // the program input to read starts there.
                let cursor = screen_cursor(&screen, frame.cursor_row, frame.cursor_col);
                self.last_frame = Some(frame);
                self.move_caret(cursor);
            }
            self.screen_lines = Some(screen);
            return;
        }

        if self.screen_lines.take().is_some() {
            self.announcer.discard_pending();
            self.narrator.reset();
            self.last_frame = None;
            self.set_passthrough(false);
            let transcript = &self.session.transcript;
            let text = transcript.text("\n");
            let length = transcript.length;
            self.rich.set_all(&text, length);
            self.move_caret(length);
            self.rich.scroll_to_end();
            self.tell_remote(&["Returned to transcript".to_string()]);
            if key_window {
                self.announcer.announce_now("Returned to transcript", Priority::High);
            }
        } else {
            // After a full-screen program, set_all above already includes the
            // returning prompt and any output in this update.
            self.mirror_edits(&update.edits);
            self.mirror_appended(&update.new_lines);
            if let Some((_, offset)) = update.truncated {
                self.mirror_truncated(offset);
            }
        }
        let failures: Vec<String> = update
            .finished_commands
            .iter()
            .filter(|b| b.failed())
            .map(|b| format!("exit code {}", b.exit_code.unwrap_or(0)))
            .collect();
        let already = self.announced_live_text.clone();
        if self.answered.is_some() && !update.new_lines.is_empty() {
            self.reask_armed = true;
        }
        let question = self.live_question(&update);
        let selected = self.take_selection(&update);
        let extra: Vec<String> = match &selected {
            Some(item) => {
                let item_line = item.clone();
                self.tell_remote(&[item_line]);
                if key_window {
                    // Interrupts: what the last arrow press selected is stale now.
                    self.announcer.discard_pending();
                    self.announcer.announce_now(item, Priority::High);
                }
                failures
            }
            None => failures.into_iter().chain(question).collect(),
        };
        self.announce_update(&update, extra, &already, selected.is_some());

        // What the bell reads after "Attention": the last line, unless it is a question
        // already answered and nothing has been printed under it yet.
        let live = trim_ws(&update.live_text);
        let still_asking = !update.live_text_is_fallback && self.reask_armed;
        self.live_text = if !live.is_empty() && self.is_answered(live) && !still_asking { String::new() } else { update.live_text.clone() };

        let s = settings::get();
        if s.auto_clear && self.session.transcript.length > s.auto_clear_limit.max(1000) {
            self.trim_transcript(s.auto_clear_limit.max(1000));
        }
    }

    /// Takes out only as many of the oldest lines as it takes to bring the transcript back
    /// under `limit` characters, so as much as the limit allows is always kept. The newest
    /// lines, where the caret usually is, stay as they were.
    fn trim_transcript(&mut self, limit: usize) {
        let transcript = &self.session.transcript;
        let cut_at = transcript.length.saturating_sub(limit);
        let first = transcript.offsets.partition_point(|&offset| offset < cut_at).min(transcript.count().saturating_sub(1));
        let follow = self.should_follow_output();
        let removed = self.session.trim_front(first);
        if removed == 0 {
            return;
        }
        self.news.forget_before(first);
        self.lines_trimmed += first as u64;
        self.remote_generation += 1;
        self.last_command_offset = self.last_command_offset.and_then(|o| o.checked_sub(removed));
        if self.screen_lines.is_none() {
            self.rich.replace(0, removed, "", follow);
        }
    }

    /// Empties the transcript, leaving `note` as its only line.
    fn clear_transcript(&mut self, note: &str) {
        self.transcript_epoch += 1;
        self.remote_generation += 1;
        self.session.clear_transcript();
        self.news = LineNews::default();
        self.last_command_offset = None;
        self.rich.set_all("", 0);
        self.append_external(&[note.to_string()]);
    }

    /// Terminal > Clear Transcript.
    pub fn clear_transcript_now(&mut self) {
        if self.screen_lines.is_some() {
            self.announcer.announce_now("Not available while a full-screen program is running", Priority::High);
            return;
        }
        self.clear_transcript("[Transcript cleared]");
        self.announcer.announce_now("Transcript cleared", Priority::High);
    }

    /// What the output review shows: the transcript with its commands marked, or the screen
    /// while a full-screen program has it.
    pub fn review_snapshot(&self) -> crate::review::Snapshot {
        let (lines, colors, commands, sections) = match &self.screen_lines {
            Some(screen) => (screen.clone(), vec![], std::collections::HashMap::new(), vec![]),
            None => (self.session.transcript.lines.clone(), self.session.transcript.colors.clone(), self.review_headings(&settings::get()), self.sections()),
        };
        crate::review::Snapshot { source: self.title.clone(), lines, colors, commands, sections }
    }

    /// The transcript lines that are commands and turns, and the heading level the output
    /// review (and the remote page) gives each.
    pub fn review_headings(&self, s: &settings::Settings) -> std::collections::HashMap<usize, u8> {
        let level = |l: u8| (l >= crate::review::MIN_LEVEL).then(|| l.min(crate::review::MAX_LEVEL));
        let (command_level, turn_level) = (level(s.review_command_level), level(s.review_turn_level));
        let mut commands = std::collections::HashMap::new();
        for block in self.navigable_blocks() {
            if let Some(level) = command_level {
                commands.insert(block.command_line(), level);
            }
            if let Some(level) = turn_level {
                for turn in &block.turns {
                    commands.insert(turn.command_line(), level);
                }
            }
        }
        commands
    }

    /// Where each command, and each turn inside one, starts and ends, in transcript lines,
    /// oldest first: the regions of the output review and of the remote page.
    pub fn sections(&self) -> Vec<crate::review::Section> {
        use crate::review::{Section, SectionKind};
        let count = self.session.transcript.count();
        let section = |kind, block: &CommandBlock| {
            let lines = block.all_lines();
            // A turn that never said it finished is over once the next one begins.
            let is_finished = block.is_finished || lines.end < count;
            Section { kind, lines, is_finished, exit_code: block.exit_code }
        };
        let mut sections = Vec::new();
        for block in self.navigable_blocks() {
            sections.push(section(SectionKind::Command, &block));
            sections.extend(block.turns.iter().map(|turn| section(SectionKind::Turn, turn)));
        }
        sections
    }

    /// Alt+1 to Alt+0: the nth line from the end that has words in it. Blank lines and
    /// lines drawn only from symbols (rules, box edges) are skipped; box edges are trimmed.
    pub fn read_recent(&mut self, n: usize) {
        let said = {
            let source: &[String] = match &self.screen_lines {
                Some(screen) => screen,
                None => &self.session.transcript.lines,
            };
            source
                .iter()
                .rev()
                .map(|l| strip_frame(l))
                .filter(|l| l.chars().any(char::is_alphanumeric))
                .nth(n.max(1) - 1)
                .map(collapse_spaces)
        };
        let said = said.unwrap_or_else(|| format!("No line {n}"));
        self.announcer.announce_now(&said, Priority::High);
    }

    fn did_ring_bell(&mut self) {
        crate::sounds::bell();
        if self.completion_in_flight.is_some() {
            return;
        }
        let full_screen = self.screen_lines.is_some();
        let key = self.is_key_window();
        if full_screen && !settings::get().speak_bell_in_full_screen && key {
            return;
        }
        let detail = if self.live_text.is_empty() || full_screen { String::new() } else { format!(" {}", self.live_text) };
        self.tell_remote(&[format!("Attention.{detail}")]);
        if key {
            self.announcer.announce_now(&format!("Attention.{detail}"), Priority::High);
        } else {
            let name = self.title.clone();
            self.announcer.announce_now(&format!("Attention in {name}.{detail}"), Priority::High);
        }
    }

    fn did_terminate(&mut self, code: Option<u32>) {
        if self.exited {
            return;
        }
        self.exited = true;
        let message = match code {
            Some(code) => format!("[Shell exited with code {}]", code as i32),
            None => "[Shell exited]".to_string(),
        };
        if self.screen_lines.is_some() {
            self.screen_lines = None;
            self.set_passthrough(false);
            let text = self.session.transcript.text("\n");
            let length = self.session.transcript.length;
            self.rich.set_all(&text, length);
        }
        self.append_external(&[message.clone()]);
        self.tell_remote(&[message.clone()]);
        self.input.enable(false);
        if self.is_key_window() {
            self.announcer.announce_now(&format!("{message}. {} closes this tab.", keymap::hint("close_tab")), Priority::High);
        } else {
            let name = self.title.clone();
            self.announcer.announce_now(&format!("Shell exited in {name}"), Priority::High);
        }
    }

    // -- Menu actions ---------------------------------------------------------------------

    /// Ctrl+1: the transcript, with the caret on the last line, and nothing said but what the
    /// screen reader says on arriving. Commands are Alt+Up and Alt+Down from there.
    pub fn focus_transcript(&mut self) {
        self.move_caret(self.last_line_start());
        self.transcript_ctrl.set_focus();
    }

    pub fn focus_command_line(&mut self) {
        if self.screen_lines.is_some() {
            self.pane.set_focus();
        } else {
            self.input.set_focus();
        }
    }

    pub fn go_to_end(&mut self) {
        let offset = self.last_line_start();
        self.land_caret(offset, None);
    }

    /// Says the line, word or character at the cursor again: the program's cursor while one
    /// has the screen, otherwise the command line's caret.
    pub fn read_cursor(&mut self, unit: CursorUnit) {
        let s = settings::get();
        let mut reader = self.narrator.clone();
        reader.speaks_symbols = s.speak_symbols;
        reader.indentation = s.indentation;
        reader.repeat_threshold = s.repeat_threshold;
        let said = if let Some(frame) = &self.last_frame {
            let reading = reader.reading(frame);
            match unit {
                CursorUnit::Line => {
                    if let (Some(tone), Indentation::Tones) = (reading.tone, s.indentation) {
                        tone::play(tone);
                    }
                    reading.line
                }
                CursorUnit::Word => reading.word,
                CursorUnit::Character => reading.character,
            }
        } else {
            let text = self.input.get_value();
            let chars: Vec<char> = text.chars().collect();
            let caret = self.input_caret();
            match unit {
                CursorUnit::Line => {
                    if chars.is_empty() { "blank".into() } else { reader.phrase(&text) }
                }
                CursorUnit::Word => reader.phrase(&ScreenNarrator::word(caret, &chars)),
                CursorUnit::Character => ScreenNarrator::character(caret, &chars),
            }
        };
        self.announcer.announce_now(&said, Priority::High);
    }

    pub fn repeat_last(&mut self) {
        self.announcer.repeat_last();
    }

    pub fn toggle_speak_output(&mut self) {
        self.announcer.enabled = !self.announcer.enabled;
        self.announcer.discard_pending();
        let said = if self.announcer.enabled { "Speak output on" } else { "Speak output off" };
        self.announcer.announce_now(said, Priority::High);
    }

    pub fn reset_narrator(&mut self) {
        self.narrator.reset();
    }

    pub fn interrupt(&mut self) {
        self.send_bytes(&[0x03]);
    }

    pub fn send_escape(&mut self) {
        self.send_bytes(&[0x1b]);
    }

    pub fn send_shift_tab(&mut self) {
        self.send_bytes(b"\x1b[Z");
    }

    /// Finds `text` in the transcript, forward or back from the caret, wrapping around.
    pub fn find(&mut self, text: &str, forward: bool) {
        self.find_text = text.to_string();
        let needle = text.to_lowercase();
        if needle.is_empty() {
            return;
        }
        let lines: Vec<String> = match &self.screen_lines {
            Some(screen) => screen.clone(),
            None => self.session.transcript.lines.clone(),
        };
        if lines.is_empty() {
            return;
        }
        let mut offsets = Vec::with_capacity(lines.len());
        let mut offset = 0;
        for line in &lines {
            offsets.push(offset);
            offset += utf16_len(line) + 1;
        }
        let (start, end) = self.rich.selection();
        let here = match offsets.binary_search(&start) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let within = start - offsets[here];
        let n = lines.len();
        // The caret's own line first (past the current match), then the rest, wrapping.
        for step in 0..=n {
            let index = if forward { (here + step) % n } else { (here + n - step % n) % n };
            let lower = lines[index].to_lowercase();
            let found = if step == 0 {
                if forward {
                    let skip = utf16_to_byte(&lines[index], (end - offsets[here]).max(within + 1).min(utf16_len(&lines[index])));
                    lower.get(skip..).and_then(|rest| rest.find(&needle)).map(|p| p + skip)
                } else {
                    let limit = utf16_to_byte(&lines[index], within);
                    lower.get(..limit).and_then(|head| head.rfind(&needle))
                }
            } else if forward {
                lower.find(&needle)
            } else {
                lower.rfind(&needle)
            };
            if let Some(byte) = found {
                if step == n && index == here {
                    // Wrapped all the way round to where we started.
                }
                let from = offsets[index] + utf16_len(&lines[index][..byte.min(lines[index].len())]);
                let to = from + utf16_len(text);
                self.rich.set_selection(from, to);
                self.transcript_ctrl.set_focus();
                let line = collapse_spaces(&lines[index]);
                self.quiet_generation += 1;
                let generation = self.quiet_generation;
                self.after(Duration::from_millis(100), Scheduled::Announce { generation, text: line });
                return;
            }
        }
        self.announcer.announce_now(&format!("{text} not found"), Priority::High);
    }

    // -- Remote access --------------------------------------------------------------------

    /// The screen of the full-screen program that has it, if one does.
    pub fn screen(&self) -> Option<&Vec<String>> {
        self.screen_lines.as_ref()
    }

    /// What a browser asked this terminal to do.
    pub fn remote_action(&mut self, action: crate::remote::Action) {
        use crate::remote::Action;
        if self.exited {
            return;
        }
        match action {
            Action::Line(text) => self.remote_line(&text),
            Action::Complete { text, cursor } => self.remote_complete(&text, cursor),
            Action::Text(text) => {
                let text = text.replace("\r\n", "\r").replace('\n', "\r");
                self.send_bytes(text.as_bytes());
            }
            Action::Paste(text) => {
                let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
                self.paste_to_program(&normalized);
            }
            Action::Key(key) => {
                if let Some(bytes) = self.remote_key_bytes(&key) {
                    if !key.ctrl && !key.alt && matches!(key.key.as_str(), "Up" | "Down") {
                        self.expect_selection();
                    }
                    self.send_bytes(&bytes);
                }
            }
        }
    }

    /// A line typed in a browser, sent with Enter. Several lines at the shell's prompt are
    /// saved as a script and the command that runs it is sent, as a paste on the command
    /// line is; to a running program they go as a paste.
    fn remote_line(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let line = normalized.strip_suffix('\n').unwrap_or(&normalized);
        if !line.contains('\n') {
            if self.screen_lines.is_some() {
                self.send_bytes(line.as_bytes());
                let delay = self.enter_delay();
                self.after(delay, Scheduled::Send(b"\r".to_vec()));
            } else {
                self.submit_text(line);
            }
            return;
        }
        let ended = format!("{line}\n");
        let at_prompt = !self.program_has_input() && self.screen_lines.is_none();
        match at_prompt.then(|| self.save_as_script(&ended)).flatten() {
            Some(command) => self.submit_text(&command),
            None => {
                self.paste_to_program(line);
                let delay = self.enter_delay();
                self.after(delay, Scheduled::Send(b"\r".to_vec()));
            }
        }
    }

    /// The bytes for a key a browser sent, encoded as the program asked (application cursor
    /// keys, say), the way the program input pane encodes them.
    fn remote_key_bytes(&self, key: &crate::remote::RemoteKey) -> Option<Vec<u8>> {
        let code = match key.key.as_str() {
            "Up" => WXK_UP,
            "Down" => WXK_DOWN,
            "Left" => WXK_LEFT,
            "Right" => WXK_RIGHT,
            "Home" => WXK_HOME,
            "End" => WXK_END,
            "PageUp" => WXK_PAGEUP,
            "PageDown" => WXK_PAGEDOWN,
            "Insert" => WXK_INSERT,
            "Delete" => WXK_DELETE,
            "Enter" => WXK_RETURN,
            "Backspace" => WXK_BACK,
            "Tab" => WXK_TAB,
            "Escape" => WXK_ESCAPE,
            f if f.len() <= 3 && f.starts_with('F') && f[1..].parse::<i32>().is_ok_and(|n| (1..=12).contains(&n)) => {
                WXK_F1 + f[1..].parse::<i32>().unwrap() - 1
            }
            _ => {
                let mut chars = key.key.chars();
                let ch = chars.next()?;
                if chars.next().is_some() {
                    return None;
                }
                if key.ctrl && !key.alt {
                    // Ctrl with a letter or one of @ [ \ ] ^ _ is that control character.
                    let upper = ch.to_ascii_uppercase();
                    return match upper {
                        '@'..='_' => Some(vec![upper as u8 - b'@']),
                        ' ' | '2' => Some(vec![0]),
                        '6' => Some(vec![0x1e]),
                        '-' | '/' => Some(vec![0x1f]),
                        '?' => Some(vec![0x7f]),
                        _ => None,
                    };
                }
                if key.ctrl && key.alt {
                    let upper = ch.to_ascii_uppercase();
                    return ('@'..='_').contains(&upper).then(|| vec![0x1b, upper as u8 - b'@']);
                }
                return Some(keys::encode_char(ch, key.alt, false));
            }
        };
        keys::encode_special(code, key.shift, key.alt, key.ctrl, self.session.application_cursor_keys())
    }
}

/// How long the Enter after a typed line waits behind its text. At the shell's own prompt a
/// moment is enough. A program gets longer: many tell a paste from typing by timing --
/// on Windows a console program cannot count on bracketed paste, so Codex, for one, takes
/// characters arriving together as a paste and an Enter that follows within about a tenth
/// of a second as a new line inside it, not as "send". No hand types an Enter that fast.
pub(crate) fn enter_delay(program_has_input: bool) -> Duration {
    Duration::from_millis(if program_has_input { 150 } else { 20 })
}

fn utf16_to_byte(text: &str, units: usize) -> usize {
    let mut count = 0;
    for (byte, c) in text.char_indices() {
        if count >= units {
            return byte;
        }
        count += c.len_utf16();
    }
    text.len()
}

/// A window title as worth hearing. Console programs on Windows set the title to their own
/// full path ("C:\Program Files\...\pwsh.exe"): that is said as the program's name.
fn short_title(title: &str) -> String {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return "AccessTerm".into();
    }
    let (prefix, rest) = match trimmed.split_once(": ") {
        Some((p, r)) if r.contains('\\') => (format!("{p}: "), r),
        _ => (String::new(), trimmed),
    };
    let is_exe_path = rest.contains('\\') && rest.to_lowercase().ends_with(".exe");
    if is_exe_path {
        let name = rest.rsplit('\\').next().unwrap_or(rest);
        let stem = &name[..name.len() - 4];
        return format!("{prefix}{stem}");
    }
    trimmed.to_string()
}

/// Whether a committed line is `command` coming back: the command on its own, or a prompt
/// with the command typed on the end of it. The prompt has to end the way prompts do -- a
/// ">", "$", "%" and so on, then a space -- so a line merely ending in the same word is not
/// mistaken for it.
/// Characters a menu puts before the item that is selected.
const SELECTION_MARKERS: &[char] = &['>', '\u{276f}', '\u{203a}', '\u{25b6}', '\u{25ba}', '\u{2192}', '\u{25cf}', '\u{25c9}', '\u{25c6}', '*', '\u{279c}', '\u{25b8}', '\u{00bb}', '\u{2b9e}', '\u{2771}'];

/// A line without the box it is drawn in: box-drawing characters, bars and spaces at
/// either end.
fn strip_frame(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '|' || ('\u{2500}'..='\u{257f}').contains(&c))
}

fn selection_marker(line: &str) -> Option<char> {
    strip_frame(line).chars().next().filter(|c| SELECTION_MARKERS.contains(c))
}

fn leading_spaces(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ').count()
}

/// Of the lines a menu redrew, the one now selected: the one that gained the marker, or,
/// when two lines traded places, the one that moved left (a marker took its padding).
pub(crate) fn selected_item(edits: &[crate::transcript::Edit]) -> Option<String> {
    let gained = edits.iter().find(|e| selection_marker(&e.text).is_some() && selection_marker(&e.old) != selection_marker(&e.text));
    let moved = || {
        if edits.len() != 2 {
            return None;
        }
        edits.iter().find(|e| leading_spaces(&e.text) < leading_spaces(&e.old) && trim_ws(&e.text) != trim_ws(&e.old))
    };
    let edit = gained.or_else(moved)?;
    let text = strip_frame(&edit.text).trim_start_matches(SELECTION_MARKERS);
    let text = collapse_spaces(trim_ws(text));
    if text.is_empty() { None } else { Some(text) }
}

/// Whether the current line reads as a question waiting for an answer.
fn looks_like_question(text: &str) -> bool {
    let text = text.trim_end();
    !text.is_empty() && matches!(text.chars().last(), Some('?' | ':' | ']' | ')'))
}

fn is_echo(line: &str, command: &str) -> bool {
    let text = trim_ws(line);
    if text == command {
        return true;
    }
    let Some(prompt) = text.strip_suffix(command) else { return false };
    let Some(prompt) = prompt.strip_suffix(' ') else { return false };
    matches!(prompt.chars().last(), Some('%' | '$' | '#' | '>' | ':' | '\u{276f}' | '\u{203a}' | '\u{00bb}'))
}

/// The token the caret sits at the end of: the word a completion just produced.
fn completed_word(buffer: &str, cursor: usize) -> String {
    let c: Vec<char> = buffer.chars().collect();
    let mut end = cursor.min(c.len());
    while end > 0 && c[end - 1].is_whitespace() {
        end -= 1;
    }
    let mut start = end;
    while start > 0 && !c[start - 1].is_whitespace() {
        start -= 1;
    }
    c[start..end].iter().collect()
}


/// The labels Claude Code's screen reader mode starts each message with.
const MESSAGE_LABELS: [&str; 9] =
    ["you:", "claude:", "thinking:", "tool error:", "tool:", "error:", "warning:", "permission required:", "cost:"];

/// Whether a line starts one of Claude Code's messages.
fn starts_message(line: &str) -> bool {
    let line = line.trim_start();
    MESSAGE_LABELS.iter().any(|label| line.get(..label.len()).is_some_and(|start| start.eq_ignore_ascii_case(label)))
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::Edit;

    fn edit(old: &str, text: &str) -> Edit {
        Edit { line: 0, location: 0, length: 0, text: text.into(), old: old.into() }
    }

    #[test]
    fn claude_code_messages_start_with_their_label() {
        for line in ["you: hello", "claude: Hi.", "  tool: Bash(ls)", "tool error: exit 1", "Permission Required: Bash", "Cost: $0.10"] {
            assert!(starts_message(line), "{line}");
        }
        for line in ["", "a.txt", "the tool: none", "claude", "youth: no"] {
            assert!(!starts_message(line), "{line}");
        }
    }

    #[test]
    fn selection_is_the_line_that_gained_the_marker() {
        let edits = vec![edit("\u{276f} 1. Yes", "  1. Yes"), edit("  2. No", "\u{276f} 2. No")];
        assert_eq!(selected_item(&edits).as_deref(), Some("2. No"));
        let boxed = vec![edit("\u{2502} > Allow   \u{2502}", "\u{2502}   Allow   \u{2502}"), edit("\u{2502}   Deny    \u{2502}", "\u{2502} > Deny    \u{2502}")];
        assert_eq!(selected_item(&boxed).as_deref(), Some("Deny"));
        assert_eq!(selected_item(&[edit("Downloading 10%", "Downloading 20%")]), None);
    }

    #[test]
    fn frames_and_questions() {
        assert_eq!(strip_frame("\u{2502} hello \u{2502}"), "hello");
        assert_eq!(strip_frame("\u{256d}\u{2500}\u{2500}\u{256e}"), "");
        assert!(looks_like_question("Continue? [y/N] "));
        assert!(looks_like_question("Password:"));
        assert!(!looks_like_question("? for shortcuts"));
    }

    #[test]
    fn pastes_cannot_escape_their_brackets() {
        assert_eq!(defang_paste("a\x1b[20\x1b[201~1~\rrm -rf\u{9b}x"), "a[20[201~1~\rrm -rfx");
        assert_eq!(defang_paste("plain\ntext"), "plain\ntext");
    }

    #[test]
    fn echo_matching() {
        assert!(is_echo("PS C:\\Users\\me> dir", "dir"));
        assert!(is_echo("dir", "dir"));
        assert!(!is_echo("the dir", "dir"));
        assert_eq!(completed_word("git checkout ", 13), "checkout");
        assert_eq!(char_index("a😀b", 3), 2);
        assert_eq!(utf16_index("a😀b", 2), 3);
        assert_eq!(short_title(r"C:\Program Files\WindowsApps\Microsoft.PowerShell_7.7.0.0_x64__8wekyb3d8bbwe\pwsh.exe"), "pwsh");
        assert_eq!(short_title(r"Administrator: C:\Windows\system32\cmd.exe"), "Administrator: cmd");
        assert_eq!(short_title("vim x.txt"), "vim x.txt");
    }
}
