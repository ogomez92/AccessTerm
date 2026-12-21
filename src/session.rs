//! Turns the terminal grid into the transcript of logical lines the UI presents. A port of
//! the Mac's TerminalSession, minus the process (the pseudo console lives in the UI layer).
//!
//! Rows become lines as the cursor passes them, and a row that is redrawn afterwards rewrites
//! the line it produced, so a program that repaints its own output in place reads as one
//! changing line rather than as one copy per frame. OSC 133 markers divide the transcript
//! into command blocks, and turns inside a command that holds a conversation of its own.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::Write;
use std::ops::Range;
use std::time::{Duration, Instant};

use base64::Engine;

use crate::narrator::{ScreenFrame, trim_ws};
use crate::transcript::{Edit, Transcript, utf16_len};
use crate::vt::{self, Attr, Row, Terminal, VtEvent};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TermColor {
    Ansi(u8),
    Rgb(u8, u8, u8),
}

/// A run of characters in one transcript line sharing one visual style. Only speech uses
/// it, to name colours (see colors.rs): the text is the record.
#[derive(Clone, Debug, PartialEq)]
pub struct StyleRun {
    /// UTF-16 offset and length within the line.
    pub start: usize,
    pub len: usize,
    pub color: Option<TermColor>,
    pub background: Option<TermColor>,
    pub bold: bool,
    pub underline: bool,
}

impl StyleRun {
    fn is_plain(&self) -> bool {
        self.color.is_none() && self.background.is_none() && !self.bold && !self.underline
    }
    fn same_style(&self, other: &StyleRun) -> bool {
        self.color == other.color && self.background == other.background && self.bold == other.bold && self.underline == other.underline
    }
}

/// One batch of changes derived from the terminal buffer.
#[derive(Clone, Debug, Default)]
pub struct TerminalUpdate {
    pub new_lines: Vec<String>,
    pub first_new_line: usize,
    pub edits: Vec<Edit>,
    pub new_line_styles: Vec<Vec<StyleRun>>,
    pub edit_styles: Vec<Vec<StyleRun>>,
    /// Everything at and below the cursor that is not yet part of a line.
    pub live_text: String,
    /// Some while a full-screen program owns the alternate screen.
    pub alternate_screen: Option<Vec<String>>,
    pub alternate_frame: Option<ScreenFrame>,
    pub program_is_running: bool,
    pub finished_commands: Vec<CommandBlock>,
    pub user_echo_lines: HashSet<usize>,
    pub live_text_is_user_echo: bool,
    /// The live text is not below the cursor but the last line of the frame just painted,
    /// which is already a transcript line: the cursor sits on an empty row under it.
    pub live_text_is_fallback: bool,
    /// The transcript line the cursor is on, which is still being written.
    pub cursor_line: Option<usize>,
    /// The line of a prompt the shell has finished drawing (it marked where the command goes)
    /// and no command has run from yet. Without command markers, the cursor's line when it
    /// first appears.
    pub prompt_line: Option<usize>,
    /// Blank lines at the end went (see `drop_blank_tail`): the first line that went, and
    /// where it started in the text. A mirror applies the edits and the new lines first,
    /// then cuts its text there.
    pub truncated: Option<(usize, usize)>,
}

/// One command, its output and how it ended, as marked by OSC 133, in transcript lines.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CommandBlock {
    pub prompt_lines: Range<usize>,
    pub command: String,
    pub output_lines: Range<usize>,
    pub exit_code: Option<i32>,
    pub is_finished: bool,
    pub turns: Vec<CommandBlock>,
}

impl CommandBlock {
    /// The line the command is on, which is the last line of the prompt.
    pub fn command_line(&self) -> usize {
        self.prompt_lines.start.max(self.prompt_lines.end.saturating_sub(1))
    }
    /// Prompt, command and output together: what "the block the caret is in" means.
    pub fn all_lines(&self) -> Range<usize> {
        self.prompt_lines.start.min(self.output_lines.start)..self.prompt_lines.end.max(self.output_lines.end)
    }
    pub fn failed(&self) -> bool {
        self.exit_code.unwrap_or(0) != 0
    }
}

#[derive(Debug)]
pub enum SessionEvent {
    Update(TerminalUpdate),
    /// The shell completed a line and handed it back. `cursor` counts characters.
    CompleteLine { buffer: String, cursor: usize, candidates: Vec<String> },
    Bell,
    Title(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Anchor {
    Prompt,
    Command,
    OutputStart,
    OutputEnd,
}

#[derive(Clone, Debug, Default)]
struct RawBlock {
    command_column: usize,
    command_row: Option<usize>,
    exit_code: Option<i32>,
    is_finished: bool,
    did_run: bool,
    prompt_line: Option<usize>,
    command_line: Option<usize>,
    output_start: Option<usize>,
    output_end: Option<usize>,
    command: String,
}

#[derive(Clone, Debug)]
struct RawTurn {
    block: usize,
    command_line: usize,
    command: String,
    output_end: Option<usize>,
    is_finished: bool,
}

const TURN_PREFIX: &str = "you: ";

/// Open a short window for the first reply, then give ongoing redraws time to
/// settle so we do not read a streamed word a character at a time.
pub fn frame_delay(gap: Option<Duration>) -> Duration {
    if gap.is_none_or(|d| d >= Duration::from_millis(100)) {
        Duration::from_millis(12)
    } else {
        Duration::from_millis(30)
    }
}

pub const BLANK_TAIL_DELAY: Duration = Duration::from_millis(150);

pub struct Session {
    pub cols: usize,
    pub rows: usize,
    pub transcript: Transcript,
    terminal: Terminal,

    extent_row: usize,
    mapped_from: usize,
    line_rows: Vec<Range<usize>>,
    row_to_line: HashMap<usize, usize>,
    last_top: usize,
    last_trimmed: usize,
    frame_start: usize,

    raw_blocks: Vec<RawBlock>,
    raw_turns: Vec<RawTurn>,
    pending_turn_starts: usize,
    pending_turn_ends: usize,
    program_marks_turns: bool,
    pending_anchors: HashMap<usize, Vec<(usize, Anchor)>>,
    just_finished: Vec<usize>,
    user_echo_lines: HashSet<usize>,

    /// Set when the screen has been wiped and nothing has been drawn on it since: its blank
    /// rows are not lines, wherever the cursor was left.
    wiped: bool,
    /// Where a run of blank lines at the end of the transcript began at the last update: one
    /// still there at the next update goes (see `drop_blank_tail`).
    blank_tail: Option<usize>,
    /// When the coalesced update is due; None when none is scheduled.
    pub update_due: Option<Instant>,
    last_input: Option<Instant>,
    pub is_running: bool,
    /// The folder the shell last said it was in (OSC 7 or 9;9), at its prompt.
    pub directory: Option<String>,

    /// What the session has to say to the UI, in order.
    pub events: Vec<SessionEvent>,
    /// Bytes to write to the shell: replies the terminal owes the program.
    pub outbox: Vec<u8>,

    raw_log: Option<File>,
    hex_log: Option<File>,
}

fn open_log(path: &str, truncate: bool) -> Option<File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(!truncate).write(true);
    if truncate {
        options.truncate(true);
    }
    options.open(path).ok()
}

impl Session {
    pub fn new(cols: usize, rows: usize) -> Session {
        let raw_path = std::env::var("ACCESSTERM_LOG").ok().filter(|p| !p.is_empty());
        let hex_path = std::env::var("ACCESSTERM_HEXLOG")
            .ok()
            .filter(|p| !p.is_empty())
            .or_else(|| raw_path.as_ref().map(|p| format!("{p}.hex")));
        Session {
            cols,
            rows,
            transcript: Transcript::default(),
            terminal: Terminal::new(cols, rows, 20_000, &[133, 7770]),
            extent_row: 0,
            mapped_from: 0,
            line_rows: Vec::new(),
            row_to_line: HashMap::new(),
            last_top: 0,
            last_trimmed: 0,
            frame_start: 0,
            raw_blocks: Vec::new(),
            raw_turns: Vec::new(),
            pending_turn_starts: 0,
            pending_turn_ends: 0,
            program_marks_turns: false,
            pending_anchors: HashMap::new(),
            just_finished: Vec::new(),
            user_echo_lines: HashSet::new(),
            wiped: false,
            blank_tail: None,
            update_due: None,
            last_input: None,
            is_running: true,
            directory: None,
            events: Vec::new(),
            outbox: Vec::new(),
            raw_log: raw_path.and_then(|p| open_log(&p, false)),
            hex_log: hex_path.and_then(|p| open_log(&p, true)),
        }
    }

    fn hex_log(&mut self, tag: &str, bytes: &[u8]) {
        let Some(log) = self.hex_log.as_mut() else { return };
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() % 100_000_000)
            .unwrap_or(0);
        let hex: Vec<String> = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let printable: String = bytes.iter().map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' }).collect();
        let _ = writeln!(log, "{ms} {tag} [{}] {}  |{printable}|", bytes.len(), hex.join(" "));
    }

    /// Queues bytes for the shell (the caller drains `outbox` to the pseudo console).
    pub fn send(&mut self, bytes: &[u8]) {
        if !self.is_running || bytes.is_empty() {
            return;
        }
        self.hex_log("TX", bytes);
        self.outbox.extend_from_slice(bytes);
    }

    pub fn take_outbox(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.outbox)
    }

    pub fn bracketed_paste_mode(&self) -> bool {
        self.terminal.grid.bracketed_paste
    }

    /// Whether the running program asked for application cursor keys (DECCKM). Read at the
    /// keystroke, never stored: the mode can change at any write.
    pub fn application_cursor_keys(&self) -> bool {
        self.terminal.grid.application_cursor
    }

    #[allow(dead_code)]
    pub fn is_alternate(&self) -> bool {
        self.terminal.is_alternate()
    }

    /// Diagnostic: the screen as it stands, one string per row, and the cursor (column, row).
    pub fn screen_dump(&self) -> (Vec<String>, usize, usize) {
        let rows = (0..self.rows)
            .map(|r| self.terminal.screen_line(r).map(|l| l.text(true, None, self.cols)).unwrap_or_default())
            .collect();
        (rows, self.terminal.cursor_x(), self.terminal.cursor_y())
    }

    // -- Bytes in -------------------------------------------------------------------------

    pub fn data_received(&mut self, slice: &[u8]) {
        if let Some(log) = self.raw_log.as_mut() {
            let _ = log.write_all(slice);
        }
        self.hex_log("RX", slice);
        // What is on the screen becomes lines before anything wipes it: the feed is split at
        // the wipe, so it makes no difference whether the two arrived together.
        let mut index = 0;
        while let Some(wipe) = first_screen_wipe(&slice[index..]).map(|w| w + index) {
            if wipe > index {
                self.feed_noting_blank_screens(&slice[index..wipe]);
                self.publish_update(true);
            }
            let end = (wipe + if slice.get(wipe + 1) == Some(&b'[') { 4 } else { 2 }).min(slice.len());
            self.feed(&slice[wipe..end]);
            self.note_screen_erase();
            index = end;
        }
        if index < slice.len() {
            self.feed_noting_blank_screens(&slice[index..]);
        }
        // A wipe split across two reads is not spotted above; this catches the usual shape of
        // one, cheaply, because the cursor is hardly ever at the top left corner.
        if self.terminal.cursor_x() == 0 && self.terminal.cursor_y() == 0 {
            self.note_screen_erase();
        }
        // ConPTY clears the screen (cls, Clear-Host) without saying so: it sends the cursor
        // home and blanks every row in turn. A screen left entirely blank is a wipe however it
        // was done.
        self.note_screen_erase();
        self.schedule_update(Instant::now());
    }

    /// Feeds bytes, checking for a blank screen just before each "cursor home": that is the
    /// moment between ConPTY blanking the rows of a cleared screen and drawing what comes next.
    fn feed_noting_blank_screens(&mut self, bytes: &[u8]) {
        let mut start = 0;
        let mut search = 0;
        while let Some(found) = find_home(&bytes[search..]).map(|h| h + search) {
            if found > start {
                self.feed(&bytes[start..found]);
                start = found;
                // A screen blanked since the last home is a wipe; otherwise what is on it is
                // read now, before the rows can be blanked, as before any other wipe.
                if !self.terminal.is_alternate() && !self.wiped && !self.screen_is_blank() {
                    self.publish_update(true);
                }
                self.note_screen_erase();
            }
            search = found + 1;
        }
        if start < bytes.len() {
            self.feed(&bytes[start..]);
        }
    }

    /// Feeds the parser, stopping at each hooked OSC to handle it with the screen exactly as
    /// it stood when the OSC arrived.
    fn feed(&mut self, bytes: &[u8]) {
        let mut rest = bytes;
        while !rest.is_empty() {
            let (used, hooked) = self.terminal.feed(rest);
            rest = &rest[used..];
            let stalled = used == 0 && hooked.is_none();
            if let Some(osc) = hooked {
                match osc.code {
                    133 => self.handle_command_marker(&osc.payload),
                    7770 => self.handle_completion_report(&osc.payload),
                    _ => {}
                }
            }
            if stalled {
                break;
            }
        }
        for event in self.terminal.take_events() {
            match event {
                VtEvent::Bell => self.events.push(SessionEvent::Bell),
                VtEvent::Title(title) => self.events.push(SessionEvent::Title(title)),
                VtEvent::Directory(path) => self.directory = Some(path),
            }
        }
        let replies = self.terminal.take_replies();
        if !replies.is_empty() && self.is_running {
            self.hex_log("TX-reply", &replies);
            self.outbox.extend_from_slice(&replies);
        }
    }

    /// Lets go of the rows when the screen has been wiped.
    fn note_screen_erase(&mut self) {
        if self.terminal.is_alternate() {
            return;
        }
        for row in 0..self.rows {
            let Some(line) = self.terminal.screen_line(row) else { break };
            if !trim_ws(&line.text(true, None, self.cols)).is_empty() {
                return;
            }
        }
        let restart = self.terminal.total_lines_trimmed() + self.terminal.top_visible_row();
        if !(self.wiped && self.extent_row == restart) {
            self.resync_rows(restart);
        }
        self.wiped = true;
    }

    fn screen_is_blank(&self) -> bool {
        (0..self.rows).all(|row| {
            self.terminal.screen_line(row).is_none_or(|line| trim_ws(&line.text(true, None, self.cols)).is_empty())
        })
    }

    /// The lines already in the transcript keep their text and let go of the rows they were
    /// built from. Reading starts again at `restart`.
    fn resync_rows(&mut self, restart: usize) {
        self.row_to_line.clear();
        for rows in &mut self.line_rows {
            *rows = 0..0;
        }
        let waiting: Vec<(usize, Anchor)> = self.pending_anchors.drain().flat_map(|(_, v)| v).collect();
        if !waiting.is_empty() {
            self.pending_anchors.insert(restart, waiting);
        }
        self.extent_row = restart;
        self.mapped_from = restart;
        self.frame_start = restart;
    }

    pub fn process_terminated(&mut self) {
        self.is_running = false;
        self.raw_log = None;
        self.hex_log = None;
        self.publish_update(false);
    }

    // -- Command blocks -------------------------------------------------------------------

    /// Whether a command is running right now, which is what makes a marker a turn marker.
    pub fn program_is_running(&self) -> bool {
        self.raw_blocks.last().is_some_and(|b| b.did_run && !b.is_finished)
    }

    /// Whether the shell is at a prompt it has finished drawing, waiting for a command.
    pub fn prompt_ready(&self) -> bool {
        self.raw_blocks.last().is_some_and(|b| !b.did_run && !b.is_finished && b.command_line.is_some())
    }

    pub fn has_command_markers(&self) -> bool {
        !self.raw_blocks.is_empty()
    }

    /// The commands seen so far, oldest first.
    pub fn command_blocks(&self) -> Vec<CommandBlock> {
        if !self.has_command_markers() {
            return vec![CommandBlock {
                prompt_lines: 0..0,
                command: String::new(),
                output_lines: 0..self.transcript.count(),
                exit_code: None,
                is_finished: false,
                turns: vec![],
            }];
        }
        self.raw_blocks
            .iter()
            .enumerate()
            .filter_map(|(index, raw)| {
                let mut block = self.published(raw)?;
                block.turns = self
                    .raw_turns
                    .iter()
                    .filter(|t| t.block == index)
                    .map(|t| self.published_turn(t, &block))
                    .collect();
                Some(block)
            })
            .collect()
    }

    fn published_turn(&self, turn: &RawTurn, block: &CommandBlock) -> CommandBlock {
        let output_start = turn.command_line + 1;
        let end = turn.output_end.unwrap_or(if block.is_finished { block.output_lines.end } else { self.transcript.count() });
        let output_end = output_start.max(end);
        CommandBlock {
            prompt_lines: turn.command_line..output_start,
            command: turn.command.clone(),
            output_lines: output_start..output_end,
            exit_code: None,
            is_finished: turn.is_finished,
            turns: vec![],
        }
    }

    fn published(&self, block: &RawBlock) -> Option<CommandBlock> {
        if !(block.did_run || block.is_finished || !block.command.is_empty()) {
            return None;
        }
        let count = self.transcript.count();
        let prompt = block.prompt_line.or(block.command_line).unwrap_or(count);
        let command = prompt.max(block.command_line.unwrap_or(prompt));
        let output_start = (command + 1).max(block.output_start.unwrap_or(count));
        let output_end = output_start.max(block.output_end.unwrap_or(count));
        Some(CommandBlock {
            prompt_lines: prompt..command + 1,
            command: block.command.clone(),
            output_lines: output_start..output_end,
            exit_code: block.exit_code,
            is_finished: block.is_finished,
            turns: vec![],
        })
    }

    fn note_turn(&mut self, line: usize, text: &str) {
        if !self.program_is_running() || !text.starts_with(TURN_PREFIX) {
            return;
        }
        let block = self.raw_blocks.len() - 1;
        let command = trim_ws(&text[TURN_PREFIX.len()..]).to_string();
        if command.is_empty() {
            return;
        }
        if let Some(index) = self.raw_turns.iter().rposition(|t| t.block == block && t.command_line == line) {
            self.raw_turns[index].command = command;
            return;
        }
        if !(self.pending_turn_starts > 0 || !self.program_marks_turns) {
            return;
        }
        if let Some(last) = self.raw_turns.last_mut() {
            if last.block == block && last.output_end.is_none() {
                last.output_end = Some(line);
            }
        }
        let mut turn = RawTurn { block, command_line: line, command, output_end: None, is_finished: false };
        if self.pending_turn_ends > 0 {
            turn.is_finished = true;
            self.pending_turn_ends -= 1;
        }
        self.raw_turns.push(turn);
        self.pending_turn_starts = self.pending_turn_starts.saturating_sub(1);
    }

    /// Diagnostic only: the B..C span a transcript line falls in.
    #[allow(dead_code)]
    pub fn echo_span(&self, line: usize) -> Option<(usize, usize, String, bool)> {
        for block in &self.raw_blocks {
            let Some(start) = block.command_line else { continue };
            let end = (start + 1).max(block.output_start.unwrap_or(start + 1));
            if (start..end).contains(&line) {
                return Some((start, end, block.command.clone(), block.output_start.is_some()));
            }
        }
        None
    }

    /// Empties the transcript. What is below the cursor stays live, and rows still on the
    /// screen become lines again only if a program redraws them. A command that is running
    /// keeps running as a block; finished ones are forgotten with their lines.
    pub fn clear_transcript(&mut self) {
        let trimmed = self.terminal.total_lines_trimmed();
        let screen_top = trimmed + self.terminal.top_visible_row();
        let mut restart = screen_top + self.terminal.cursor_y();
        while restart > screen_top && self.is_wrapped(restart) {
            restart -= 1;
        }
        self.transcript = Transcript::default();
        self.line_rows.clear();
        self.row_to_line.clear();
        self.blank_tail = None;
        self.pending_anchors.clear();
        self.raw_turns.clear();
        self.user_echo_lines.clear();
        self.just_finished.clear();
        self.pending_turn_starts = 0;
        self.pending_turn_ends = 0;
        let open = self.raw_blocks.pop().filter(|b| !b.is_finished);
        self.raw_blocks.clear();
        if let Some(mut block) = open {
            block.prompt_line = None;
            block.command_line = None;
            block.output_start = None;
            block.output_end = None;
            self.raw_blocks.push(block);
        }
        self.terminal.clear_update_range();
        self.extent_row = restart;
        self.mapped_from = screen_top.max(self.mapped_from);
        self.frame_start = restart;
    }

    /// Drops the oldest lines, keeping the transcript from line `first` on, and returns how
    /// much text went (UTF-16 units, line breaks included). Every line number left moves down
    /// by `first`. A finished command whose lines all went is forgotten; one that straddles
    /// the cut keeps its place at the top; the one that is running is always kept.
    pub fn trim_front(&mut self, first: usize) -> usize {
        let first = first.min(self.transcript.count());
        if first == 0 {
            return 0;
        }
        let removed = self.transcript.offsets.get(first).copied().unwrap_or(self.transcript.length);
        self.blank_tail = None;
        self.transcript.lines.drain(..first);
        self.transcript.colors.drain(..first);
        self.transcript.offsets.drain(..first);
        for offset in &mut self.transcript.offsets {
            *offset -= removed;
        }
        self.transcript.length -= removed;
        self.line_rows.drain(..first.min(self.line_rows.len()));
        self.row_to_line.retain(|_, line| *line >= first);
        for line in self.row_to_line.values_mut() {
            *line -= first;
        }
        self.user_echo_lines = self.user_echo_lines.iter().filter(|&&l| l >= first).map(|l| l - first).collect();

        let last = self.raw_blocks.len().saturating_sub(1);
        let keep: Vec<bool> = self
            .raw_blocks
            .iter()
            .enumerate()
            .map(|(i, b)| i == last || !(b.is_finished && b.output_end.is_some_and(|end| end <= first)))
            .collect();
        let mut remap = vec![None; keep.len()];
        let mut next = 0;
        for (i, kept) in keep.iter().enumerate() {
            if *kept {
                remap[i] = Some(next);
                next += 1;
            }
        }
        let mut index = 0;
        self.raw_blocks.retain(|_| {
            index += 1;
            keep[index - 1]
        });
        let shift = |line: &mut Option<usize>| {
            if let Some(l) = line {
                *l = l.saturating_sub(first);
            }
        };
        for block in &mut self.raw_blocks {
            shift(&mut block.prompt_line);
            shift(&mut block.command_line);
            shift(&mut block.output_start);
            shift(&mut block.output_end);
        }
        self.raw_turns = std::mem::take(&mut self.raw_turns)
            .into_iter()
            .filter_map(|mut turn| {
                if turn.output_end.is_some_and(|end| end <= first) {
                    return None;
                }
                turn.block = remap.get(turn.block).copied().flatten()?;
                turn.command_line = turn.command_line.saturating_sub(first);
                shift(&mut turn.output_end);
                Some(turn)
            })
            .collect();
        self.just_finished = std::mem::take(&mut self.just_finished).into_iter().filter_map(|b| remap.get(b).copied().flatten()).collect();
        for waiting in self.pending_anchors.values_mut() {
            *waiting = std::mem::take(waiting).into_iter().filter_map(|(b, a)| Some((remap.get(b).copied().flatten()?, a))).collect();
        }
        removed
    }

    /// Lines the app puts in the transcript itself: the ready message, the exit message.
    pub fn append_external(&mut self, lines: &[String]) {
        for line in lines {
            self.transcript.append(line);
            self.line_rows.push(0..0);
        }
    }

    fn cursor_row(&self) -> usize {
        self.terminal.total_lines_trimmed() + self.terminal.top_visible_row() + self.terminal.cursor_y()
    }

    /// OSC 7770: the cursor position, a semicolon, the completed line base64 encoded, and
    /// optionally another semicolon and the candidates, base64 encoded, one per line.
    fn handle_completion_report(&mut self, data: &[u8]) {
        let Ok(payload) = std::str::from_utf8(data) else { return };
        let fields: Vec<&str> = payload.split(';').collect();
        if fields.len() < 2 {
            return;
        }
        let Ok(cursor) = fields[0].trim().parse::<usize>() else { return };
        let decode = |s: &str| -> Option<String> {
            let cleaned: String = s.chars().filter(|c| !c.is_whitespace()).collect();
            let bytes = base64::engine::general_purpose::STANDARD.decode(cleaned).ok()?;
            String::from_utf8(bytes).ok()
        };
        let Some(buffer) = decode(fields[1]) else { return };
        let candidates = fields
            .get(2)
            .and_then(|f| decode(f))
            .map(|s| s.lines().filter(|l| !l.is_empty()).map(str::to_string).collect())
            .unwrap_or_default();
        self.events.push(SessionEvent::CompleteLine { buffer, cursor, candidates });
    }

    /// OSC 133: A before the prompt, B where the command is typed, C when it starts running,
    /// D with the exit code when it finishes.
    fn handle_command_marker(&mut self, data: &[u8]) {
        if self.terminal.is_alternate() {
            return;
        }
        let Ok(payload) = std::str::from_utf8(data) else { return };
        let fields: Vec<&str> = payload.split(';').collect();
        let Some(kind) = fields.first().and_then(|f| f.chars().next()) else { return };
        let row = self.cursor_row();

        match kind {
            'A' | 'N' => {
                if self.program_is_running() {
                    self.program_marks_turns = true;
                    self.pending_turn_starts += 1;
                    return;
                }
                match self.raw_blocks.last_mut() {
                    Some(last) if !last.did_run && !last.is_finished => {
                        last.prompt_line = None;
                        last.command_line = None;
                        last.command_row = None;
                    }
                    _ => self.raw_blocks.push(RawBlock::default()),
                }
                self.anchor(Anchor::Prompt, row);
            }
            'B' => {
                if self.program_is_running() {
                    return;
                }
                self.open_block();
                let x = self.terminal.cursor_x();
                let last = self.raw_blocks.last_mut().unwrap();
                last.command_column = x;
                last.command_row = Some(row);
                self.anchor(Anchor::Command, row);
            }
            'C' => {
                if self.program_is_running() {
                    return;
                }
                self.open_block();
                let index = self.raw_blocks.len() - 1;
                self.raw_blocks[index].did_run = true;
                self.capture_command(index, row);
                self.anchor(Anchor::OutputStart, row);
            }
            'D' => {
                if self.program_is_running() && fields.len() == 1 {
                    match self.raw_turns.last_mut() {
                        Some(last) if !last.is_finished && last.output_end.is_none() => last.is_finished = true,
                        _ => self.pending_turn_ends += 1,
                    }
                    return;
                }
                self.open_block();
                let index = self.raw_blocks.len() - 1;
                self.raw_blocks[index].is_finished = true;
                if fields.len() > 1 {
                    self.raw_blocks[index].exit_code = fields[1].trim().parse::<i64>().ok().map(|c| c as i32);
                }
                self.anchor(Anchor::OutputEnd, row);
                self.just_finished.push(index);
                self.pending_turn_starts = 0;
                self.pending_turn_ends = 0;
                self.program_marks_turns = false;
            }
            _ => {}
        }
    }

    fn open_block(&mut self) {
        if self.raw_blocks.last().is_none_or(|b| b.is_finished) {
            self.raw_blocks.push(RawBlock::default());
        }
    }

    fn anchor(&mut self, anchor: Anchor, row: usize) {
        let block = self.raw_blocks.len() - 1;
        if let Some(&line) = self.row_to_line.get(&row) {
            self.resolve(anchor, block, line);
        } else {
            self.pending_anchors.entry(row).or_default().push((block, anchor));
        }
    }

    fn resolve(&mut self, anchor: Anchor, block: usize, line: usize) {
        if block >= self.raw_blocks.len() {
            return;
        }
        let b = &mut self.raw_blocks[block];
        match anchor {
            Anchor::Prompt => b.prompt_line = Some(line),
            Anchor::Command => b.command_line = Some(line),
            Anchor::OutputStart => b.output_start = Some(line),
            Anchor::OutputEnd => b.output_end = Some(line),
        }
        if anchor == Anchor::Command || anchor == Anchor::OutputStart {
            self.note_echo(block);
        }
    }

    fn resolve_anchors(&mut self, row: usize, line: usize) {
        if let Some(waiting) = self.pending_anchors.remove(&row) {
            for (block, anchor) in waiting {
                self.resolve(anchor, block, line);
            }
        }
    }

    /// Takes the block's command off the screen, at the moment the command starts running.
    fn capture_command(&mut self, index: usize, cursor_row: usize) {
        let Some(start) = self.raw_blocks[index].command_row else { return };
        if !self.raw_blocks[index].command.is_empty() || start >= cursor_row {
            return;
        }
        let mut end = start + 1;
        while end < cursor_row && self.is_wrapped(end) {
            end += 1;
        }
        let text: Vec<char> = (start..end).map(|r| self.row_text(r)).collect::<String>().chars().collect();
        let column = self.raw_blocks[index].command_column.min(text.len());
        self.raw_blocks[index].command = trim_ws(&text[column..].iter().collect::<String>()).to_string();
        self.note_echo(index);
    }

    fn note_echo(&mut self, block: usize) {
        let b = &self.raw_blocks[block];
        let Some(line) = b.command_line else { return };
        if b.command.is_empty() {
            return;
        }
        let end = (line + 1).max(b.output_start.unwrap_or(line + 1));
        self.user_echo_lines.extend(line..end);
    }

    // -- Transcript assembly --------------------------------------------------------------

    /// Output arrives in many small chunks; coalesce so whole frames are read, not fragments.
    fn schedule_update(&mut self, now: Instant) {
        let gap = self.last_input.replace(now).map(|last| now.duration_since(last));
        let due = now + frame_delay(gap);
        // A cleanup of trailing blank rows may already be scheduled. Fresh
        // output must not wait for it, nor postpone an earlier frame.
        self.update_due = Some(self.update_due.map_or(due, |old| old.min(due)));
    }

    /// Publishes the scheduled update if it is due.
    pub fn tick(&mut self, now: Instant) {
        if self.update_due.is_some_and(|due| due <= now) {
            self.update_due = None;
            self.publish_update(false);
        }
    }

    pub fn publish_update(&mut self, before_wipe: bool) {
        if self.terminal.is_alternate() {
            self.publish_alternate();
            return;
        }

        let trimmed = self.terminal.total_lines_trimmed();
        let top = self.terminal.top_visible_row();
        let screen_top = trimmed + top;
        let abs_cursor = screen_top + self.terminal.cursor_y();

        if trimmed < self.last_trimmed || screen_top < self.last_trimmed + self.last_top {
            self.resync_rows(abs_cursor);
        }
        self.last_trimmed = trimmed;
        self.last_top = top;

        if self.mapped_from < trimmed {
            self.row_to_line.retain(|&row, _| row >= trimmed);
            self.mapped_from = trimmed;
        }
        if self.extent_row < trimmed {
            self.extent_row = trimmed;
        }

        if self.wiped {
            if self.screen_is_blank() {
                self.terminal.clear_update_range();
                let program_is_running = self.program_is_running();
                let finished: Vec<CommandBlock> = std::mem::take(&mut self.just_finished)
                    .into_iter()
                    .filter_map(|i| self.raw_blocks.get(i).and_then(|b| self.published(b)))
                    .collect();
                self.events.push(SessionEvent::Update(TerminalUpdate {
                    first_new_line: self.transcript.count(),
                    program_is_running,
                    finished_commands: finished,
                    ..Default::default()
                }));
                return;
            }
            self.wiped = false;
        }

        let mut read_from = self.extent_row;
        if let Some(changed) = self.terminal.scroll_invariant_update_start() {
            read_from = read_from.min(changed);
        }
        self.terminal.clear_update_range();
        read_from = read_from.max(self.mapped_from);
        read_from = read_from.max(self.extent_row.min(screen_top));
        if let Some(&line) = self.row_to_line.get(&read_from) {
            if line < self.line_rows.len() && !self.line_rows[line].is_empty() {
                read_from = read_from.min(self.line_rows[line].start);
            }
        }

        let screen_end = screen_top + self.rows;
        // A program that hid the cursor (a menu, a dialog, a frame it is drawing) leaves it
        // wherever its last write happened to end -- ConPTY parks it at the edge of the last
        // row it painted -- so where it is says nothing about where the output ends. What is
        // drawn is read, all of it, and the blank rows under it are not.
        let cursor_hidden = !before_wipe && !self.terminal.grid.cursor_visible;
        let mut read_end = abs_cursor;
        if cursor_hidden {
            read_end = (screen_top..screen_end).rev().find(|&r| !trim_ws(&self.row_text(r)).is_empty()).map_or(screen_top, |r| r + 1);
            while read_end < screen_end && self.is_wrapped(read_end) {
                read_end += 1;
            }
        } else {
            if before_wipe {
                while read_end < screen_end && !trim_ws(&self.row_text(read_end)).is_empty() {
                    read_end += 1;
                }
            }
            while read_end > read_from && self.is_wrapped(read_end) {
                read_end -= 1;
            }
        }
        // The line the cursor is on -- the prompt, a question, a line still being printed -- is
        // in the transcript too, as its last line, rewritten in place as it changes (the command
        // typed after the prompt, say). So the transcript ends with what the screen ends with,
        // and arrowing to the end reaches the prompt.
        let mut cursor_group: Option<usize> = None;
        if !before_wipe && !cursor_hidden {
            let mut start = abs_cursor;
            while start > screen_top && self.is_wrapped(start) {
                start -= 1;
            }
            let text: String = (start..=abs_cursor).map(|r| self.row_text(r)).collect();
            if start >= self.mapped_from && !trim_ws(&text).is_empty() {
                cursor_group = Some(start);
                if read_from <= start {
                    read_end = abs_cursor + 1;
                }
            }
        }
        if cursor_group.is_none() {
            // Blank rows at the bottom of what was printed are not lines until something is
            // printed after them: the cursor resting on an empty row, under a frame that ends
            // in blank rows, has not reached anything yet.
            while read_end > read_from
                && !self.row_to_line.contains_key(&(read_end - 1))
                && trim_ws(&self.row_text(read_end - 1)).is_empty()
            {
                read_end -= 1;
            }
        }
        // Rows below that are lines already are kept up to date wherever the cursor is, so a
        // menu that closed under it, or a frame drawn again shorter, leaves nothing stale
        // behind: those lines say what the screen says now, blank if it is blank.
        while read_end < screen_end && self.row_to_line.contains_key(&read_end) {
            read_end += 1;
        }

        let mut new_lines = Vec::new();
        let mut edits = Vec::new();
        let mut new_line_styles = Vec::new();
        let mut edit_styles = Vec::new();
        let mut touched = HashSet::new();
        let first_new_line = self.transcript.count();

        let mut row = read_from;
        while row < read_end {
            let mut text = self.row_text(row);
            let mut styles = self.row_styles(row, &text);
            let mut end = row + 1;
            while end < read_end && self.is_wrapped(end) {
                let segment = self.row_text(end);
                let shift = utf16_len(&text);
                for mut run in self.row_styles(end, &segment) {
                    run.start += shift;
                    styles.push(run);
                }
                text.push_str(&segment);
                end += 1;
            }
            let group = row..end;
            let color = crate::colors::of_line(&text, &styles);

            // A row is read into the line it started before. A row that used to be the second
            // half of another line (that line has just been read without it) is a line of its
            // own now, and must not overwrite the one it was part of.
            let line = match self.row_to_line.get(&row) {
                Some(&existing) if existing < self.line_rows.len() && self.line_rows[existing].start == row => {
                    if let Some(edit) = self.transcript.revise(existing, &text) {
                        edits.push(edit);
                        edit_styles.push(styles);
                    }
                    existing
                }
                _ => {
                    let line = self.transcript.append(&text);
                    self.line_rows.push(group.clone());
                    new_lines.push(text.clone());
                    new_line_styles.push(styles);
                    line
                }
            };
            self.transcript.colors[line] = color;
            if self.line_rows[line] != group {
                self.line_rows[line] = group.clone();
            }
            for r in group.clone() {
                // A row that started a line of its own and now carries on this one: that line
                // would only repeat the end of this one, so it is emptied and let go.
                if let Some(&other) = self.row_to_line.get(&r) {
                    if r != group.start && other != line && self.line_rows.get(other).is_some_and(|rows| rows.start == r) {
                        if let Some(edit) = self.transcript.revise(other, "") {
                            edits.push(edit);
                            edit_styles.push(vec![]);
                        }
                        self.line_rows[other] = 0..0;
                    }
                }
                self.row_to_line.insert(r, line);
            }
            self.resolve_anchors(row, line);
            self.note_turn(line, &text);
            touched.insert(line);
            row = end;
        }
        if read_end > read_from {
            self.frame_start = read_from;
        }
        // The cursor's line is not settled until the cursor leaves it: reading starts there
        // again next time, even if the screen has scrolled it out of view meanwhile.
        let settled = match cursor_group {
            Some(start) if read_end > abs_cursor => start,
            _ => read_end,
        };
        if settled > self.extent_row {
            self.extent_row = settled;
        }
        self.pending_anchors.retain(|&row, _| row >= trimmed);

        // Live region: from the start of the cursor's line group down, up to the bottom of the
        // screen or to rows that are lines already.
        let mut live: Vec<String> = Vec::new();
        let live_start = cursor_group.unwrap_or(read_end);
        if live_start < screen_end {
            for row in live_start..screen_end {
                if self.terminal.scroll_invariant_line(row).is_none() {
                    break;
                }
                let in_cursor_group = cursor_group.is_some_and(|start| (start..=abs_cursor).contains(&row));
                if !in_cursor_group && self.row_to_line.contains_key(&row) && !(self.is_wrapped(row) && !live.is_empty()) {
                    break;
                }
                let text = self.row_text(row);
                if self.is_wrapped(row) && !live.is_empty() {
                    live.last_mut().unwrap().push_str(&text);
                } else {
                    live.push(text);
                }
            }
        }
        while live.last().is_some_and(|l| trim_ws(l).is_empty()) {
            live.pop();
        }
        let mut live_text = live.join("\n");
        let mut live_is_echo = false;
        let mut live_is_fallback = false;
        if live_text.is_empty() {
            // The cursor is parked on an empty row under the frame that was just painted:
            // the last line of that frame is what is on screen now.
            let floor = self.frame_start.max(self.mapped_from).max(read_end.saturating_sub(self.rows));
            let mut above = read_end as isize - 1;
            while above >= floor as isize {
                let text = self.row_text(above as usize);
                if !trim_ws(&text).is_empty() {
                    let line = self.row_to_line.get(&(above as usize));
                    live_is_echo = line.is_some_and(|l| self.user_echo_lines.contains(l));
                    // A wrapped reply can end halfway through a word on this
                    // physical row. Compare its entire logical line for speech.
                    live_text = line.and_then(|&i| self.transcript.lines.get(i)).cloned().unwrap_or(text);
                    live_is_fallback = true;
                    break;
                }
                above -= 1;
            }
        }

        let finished: Vec<CommandBlock> = std::mem::take(&mut self.just_finished)
            .into_iter()
            .filter_map(|i| self.raw_blocks.get(i).and_then(|b| self.published(b)))
            .collect();

        let cursor_line = cursor_group.and_then(|row| self.row_to_line.get(&row).copied());
        let prompt_line = self.prompt_line(cursor_group, first_new_line);
        let truncated = self.drop_blank_tail(cursor_line);
        let user_echo_lines = self.user_echo_lines.intersection(&touched).copied().collect();
        let program_is_running = self.program_is_running();
        self.events.push(SessionEvent::Update(TerminalUpdate {
            new_lines,
            first_new_line,
            edits,
            new_line_styles,
            edit_styles,
            live_text,
            alternate_screen: None,
            alternate_frame: None,
            program_is_running,
            finished_commands: finished,
            user_echo_lines,
            live_text_is_user_echo: live_is_echo,
            live_text_is_fallback: live_is_fallback,
            cursor_line,
            prompt_line,
            truncated,
        }));
    }

    /// Blank lines at the very end of the transcript, under the cursor's line -- rows a menu,
    /// a list of suggestions or a frame left empty under the last thing on the screen -- are
    /// not kept: the transcript ends with its last line that says something, or the line you
    /// are on. A run of them goes once it is still there at the next update, so a program
    /// that erases its frame and draws it again is never caught in between; another look is
    /// due in a moment, in case nothing else arrives. The rows they were read from are let
    /// go, and read afresh, as new lines, if anything is drawn on them again.
    fn drop_blank_tail(&mut self, cursor_line: Option<usize>) -> Option<(usize, usize)> {
        let count = self.transcript.count();
        let floor = cursor_line.map_or(0, |line| line + 1);
        let mut start = count;
        while start > floor && trim_ws(&self.transcript.lines[start - 1]).is_empty() {
            start -= 1;
        }
        if start == count {
            self.blank_tail = None;
            return None;
        }
        if self.blank_tail != Some(start) {
            self.blank_tail = Some(start);
            if self.update_due.is_none() {
                self.update_due = Some(Instant::now() + BLANK_TAIL_DELAY);
            }
            return None;
        }
        self.blank_tail = None;
        Some(self.truncate_lines(start))
    }

    /// Takes away lines `start` and on from the end of the transcript, and the rows they were
    /// built from with them. Returns `start` and where it began in the text.
    fn truncate_lines(&mut self, start: usize) -> (usize, usize) {
        let offset = self.transcript.offsets.get(start).copied().unwrap_or(self.transcript.length);
        let first_row = self.line_rows[start..].iter().filter(|rows| !rows.is_empty()).map(|rows| rows.start).min();
        self.transcript.lines.truncate(start);
        self.transcript.colors.truncate(start);
        self.transcript.offsets.truncate(start);
        self.transcript.length = offset;
        self.line_rows.truncate(start);
        self.row_to_line.retain(|_, line| *line < start);
        if let Some(row) = first_row {
            self.extent_row = self.extent_row.min(row);
        }
        self.user_echo_lines.retain(|&line| line < start);
        let clamp = |line: &mut Option<usize>| {
            if let Some(l) = line {
                *l = (*l).min(start);
            }
        };
        for block in &mut self.raw_blocks {
            clamp(&mut block.prompt_line);
            clamp(&mut block.command_line);
            clamp(&mut block.output_start);
            clamp(&mut block.output_end);
        }
        for turn in &mut self.raw_turns {
            turn.command_line = turn.command_line.min(start);
            clamp(&mut turn.output_end);
        }
        (start, offset)
    }

    fn prompt_line(&self, cursor_group: Option<usize>, first_new_line: usize) -> Option<usize> {
        let cursor_line = cursor_group.and_then(|row| self.row_to_line.get(&row).copied());
        if !self.has_command_markers() {
            return cursor_line.filter(|&line| line >= first_new_line);
        }
        let block = self.raw_blocks.last().filter(|b| !b.did_run && !b.is_finished)?;
        block.command_line.filter(|&line| Some(line) == cursor_line)
    }

    /// Full-screen programs: hand the whole screen to the UI, build no lines.
    fn publish_alternate(&mut self) {
        let rows = self.rows;
        let mut screen = Vec::with_capacity(rows);
        let mut wrapped = Vec::with_capacity(rows);
        for r in 0..rows {
            let Some(line) = self.terminal.screen_line(r) else { break };
            let continues = r + 1 < rows && self.terminal.screen_row_continues(r + 1);
            screen.push(line.text(!continues, None, self.cols));
            wrapped.push(self.terminal.screen_row_continues(r));
        }
        self.terminal.clear_update_range();
        let trimmed: Vec<String> = screen.iter().map(|row| row.trim_end_matches(' ').to_string()).collect();
        let y = self.terminal.cursor_y();
        let x = self.terminal.cursor_x();
        let frame = ScreenFrame {
            rows: screen,
            wrapped,
            cursor_row: y,
            cursor_col: self.cursor_character_index(y, x),
            cursor_visible: self.terminal.grid.cursor_visible,
            cols: self.cols,
        };
        self.events.push(SessionEvent::Update(TerminalUpdate {
            alternate_screen: Some(trimmed),
            alternate_frame: Some(frame),
            program_is_running: self.program_is_running(),
            ..Default::default()
        }));
    }

    /// Whether a row carries on the line of the row before it: wrapped, and not merely
    /// padded out to the edge (see `Row::continues`).
    fn is_wrapped(&self, row: usize) -> bool {
        self.terminal.row_continues(row)
    }

    /// The cursor's position in its row's text, in characters (the pad after a wide
    /// character is not a character).
    fn cursor_character_index(&self, row: usize, column: usize) -> usize {
        if column == 0 {
            return 0;
        }
        let Some(line) = self.terminal.screen_line(row) else { return column };
        let end = column.min(self.cols);
        line.text(false, Some(end), self.cols).chars().count() + (column - end)
    }

    /// Text of one transcript row. Trailing blanks are kept when the next row is a wrapped
    /// continuation, because there they are real characters at the wrap point. Otherwise
    /// a run of spaces at the end is padding -- ConPTY paints a row out to the edge whenever
    /// a program filled it, and full-screen programs fill every row they draw -- and goes; a
    /// single space stays, as the end of a prompt ("Name: ") that the cursor waits after.
    fn row_text(&self, row: usize) -> String {
        match self.terminal.scroll_invariant_line(row) {
            Some(line) => {
                let continued = self.is_wrapped(row + 1);
                let text = line.text(!continued, None, self.cols);
                if continued { text } else { without_padding(text) }
            }
            None => String::new(),
        }
    }

    fn row_styles(&self, row: usize, text: &str) -> Vec<StyleRun> {
        match self.terminal.scroll_invariant_line(row) {
            Some(line) => line_styles(line, text, self.cols),
            None => vec![],
        }
    }
}

/// A row's text without the padding after it: two or more spaces at the end go, all of them.
fn without_padding(mut text: String) -> String {
    if text.ends_with("  ") {
        let end = text.trim_end_matches(' ').len();
        text.truncate(end);
    }
    text
}

/// Where the cursor is next sent home: CSI H, or CSI 1;1H.
fn find_home(bytes: &[u8]) -> Option<usize> {
    let mut index = 0;
    while index + 2 < bytes.len() {
        if bytes[index] == 0x1b && bytes[index + 1] == b'[' {
            let rest = &bytes[index + 2..];
            if rest.starts_with(b"H") || rest.starts_with(b"1;1H") || rest.starts_with(b";H") {
                return Some(index);
            }
        }
        index += 1;
    }
    None
}

/// Where this chunk erases the screen (ED 2), the scrollback (ED 3) or the terminal (RIS).
fn first_screen_wipe(bytes: &[u8]) -> Option<usize> {
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != 0x1b {
            index += 1;
            continue;
        }
        let rest = &bytes[index..(index + 4).min(bytes.len())];
        if rest.len() > 1 && rest[1] == b'c' {
            return Some(index);
        }
        if rest.len() > 3 && rest[1] == b'[' && rest[3] == b'J' && (rest[2] == b'2' || rest[2] == b'3') {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn terminal_color(color: vt::Color) -> Option<TermColor> {
    match color {
        vt::Color::Default => None,
        vt::Color::Indexed(n) => Some(TermColor::Ansi(n)),
        vt::Color::Rgb(r, g, b) => Some(TermColor::Rgb(r, g, b)),
    }
}

fn style_of(attr: Attr) -> StyleRun {
    let mut color = terminal_color(attr.fg);
    let mut background = terminal_color(attr.bg);
    if attr.flags & vt::INVERSE != 0 && (color.is_some() || background.is_some()) {
        std::mem::swap(&mut color, &mut background);
    }
    StyleRun {
        start: 0,
        len: 0,
        color,
        background,
        bold: attr.flags & vt::BOLD != 0,
        underline: attr.flags & vt::UNDERLINE != 0,
    }
}

/// Style runs for one row, aligned to `text` (what `Row::text` made from it): the cells are
/// walked with the same rules and measured in UTF-16 units. If the walk and the text ever
/// disagree, the runs are dropped and the line draws plain: misplaced colour could decorate
/// the wrong characters, absent colour cannot.
fn line_styles(line: &Row, text: &str, cols: usize) -> Vec<StyleRun> {
    let text_len = utf16_len(text);
    if text_len == 0 {
        return vec![];
    }
    let mut runs = Vec::new();
    let mut current: Option<StyleRun> = None;
    let mut position = 0;
    let mut index = 0;
    while index < cols && position < text_len {
        let (length, attr) = match line.cell(index) {
            Some(cell) => {
                if index > 0 && cell.ch == '\0' && cell.width == 0 {
                    index += 1;
                    continue;
                }
                let length = if cell.ch == '\0' || cell.ch == '\t' {
                    1
                } else {
                    cell.ch.len_utf16() + cell.extra.as_deref().map_or(0, utf16_len)
                };
                (length, cell.attr)
            }
            None => (1, Attr::default()),
        };
        index += 1;
        let mut style = style_of(attr);
        match current.as_mut() {
            Some(run) if run.same_style(&style) => run.len += length,
            _ => {
                if let Some(run) = current.take() {
                    if !run.is_plain() {
                        runs.push(run);
                    }
                }
                style.start = position;
                style.len = length;
                current = Some(style);
            }
        }
        position += length;
    }
    if let Some(run) = current {
        if !run.is_plain() {
            runs.push(run);
        }
    }
    if position != text_len {
        return vec![];
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(s: &mut Session, bytes: &[u8]) {
        s.data_received(bytes);
        s.update_due = None;
        s.publish_update(false);
    }

    fn lines(s: &Session) -> Vec<String> {
        s.transcript.lines.clone()
    }

    #[test]
    fn fresh_output_preempts_blank_cleanup_but_redraws_still_coalesce() {
        let mut s = Session::new(40, 6);
        let start = Instant::now();
        s.update_due = Some(start + BLANK_TAIL_DELAY);
        s.schedule_update(start);
        let first = start + Duration::from_millis(12);
        assert_eq!(s.update_due, Some(first));
        s.schedule_update(start + Duration::from_millis(5));
        assert_eq!(s.update_due, Some(first));
        s.tick(first);
        s.schedule_update(first);
        assert_eq!(s.update_due, Some(first + Duration::from_millis(30)));
        s.tick(first + Duration::from_millis(30));
        let later = start + Duration::from_secs(1);
        s.schedule_update(later);
        assert_eq!(s.update_due, Some(later + Duration::from_millis(12)));
    }

    /// A long reply, wrapped over many rows and scrolling the screen many times over, is in
    /// the transcript whole, however it arrives: in pieces, or all between two updates.
    #[test]
    fn long_output_is_never_cut() {
        let expected: Vec<String> = (0..300)
            .map(|i| match i % 4 {
                0 => String::new(),
                1 => format!("line {i} {}", "word ".repeat(90)).trim_end().to_string(),
                _ => format!("line {i} short"),
            })
            .collect();
        let bytes: Vec<u8> = expected.iter().flat_map(|l| format!("{l}\r\n").into_bytes()).collect();
        for chunk in [7, 4096, bytes.len()] {
            let mut s = Session::new(160, 50);
            for piece in bytes.chunks(chunk) {
                feed(&mut s, piece);
            }
            let got = lines(&s);
            let missing: Vec<&String> = expected.iter().filter(|l| !l.is_empty() && !got.contains(l)).collect();
            assert!(missing.is_empty(), "chunk {chunk}: {} of {} lines missing, first {:?}", missing.len(), expected.len(), missing.first());
        }
    }

    #[test]
    fn rows_become_lines_and_redraws_rewrite_them() {
        let mut s = Session::new(20, 5);
        feed(&mut s, b"one\r\ntwo\r\n");
        assert_eq!(lines(&s), vec!["one", "two"]);
        // Move up and repaint the first line.
        feed(&mut s, b"\x1b[1;1Hthree\x1b[3;1H");
        assert_eq!(lines(&s), vec!["three", "two"]);
    }

    /// The prompt is the transcript's last line as soon as it is drawn, and the command typed
    /// after it rewrites that line rather than adding another. Neither is spoken; the output is.
    #[test]
    fn the_prompt_is_the_last_line() {
        let mut s = Session::new(40, 10);
        let mut news = crate::announcer::LineNews::default();
        let mut spoken = Vec::new();
        let mut step = |s: &mut Session, bytes: &[u8]| {
            feed(s, bytes);
            for event in std::mem::take(&mut s.events) {
                if let SessionEvent::Update(update) = event {
                    spoken.extend(news.news(&update));
                }
            }
        };
        step(&mut s, b"\x1b]133;A\x07PS> \x1b]133;B\x07");
        assert_eq!(lines(&s), vec!["PS> "]);
        step(&mut s, b"ls");
        assert_eq!(lines(&s), vec!["PS> ls"]);
        step(&mut s, b"\r\n\x1b]133;C\x07file1\r\nfile2\r\n\x1b]133;D;0\x07\x1b]133;A\x07PS> \x1b]133;B\x07");
        assert_eq!(lines(&s), vec!["PS> ls", "file1", "file2", "PS> "]);
        let blocks: Vec<_> = s.command_blocks().into_iter().filter(|b| !b.command.is_empty()).collect();
        assert_eq!(blocks[0].command, "ls");
        assert_eq!(blocks[0].command_line(), 0);
        assert_eq!(blocks[0].output_lines, 1..3);
        // A command with no output, like cd, still says where it left you: the new prompt.
        step(&mut s, b"cd dl");
        step(&mut s, b"\r\n\x1b]133;C\x07\x1b]133;D;0\x07\x1b]133;A\x07PS dl> \x1b]133;B\x07");
        assert_eq!(lines(&s), vec!["PS> ls", "file1", "file2", "PS> cd dl", "PS dl> "]);
        // Each prompt once, when drawn; never the typing after it.
        assert_eq!(spoken, vec!["PS> ", "file1", "file2", "PS> ", "PS dl> "]);

        // A prompt drawn in two pieces is said once it is finished, whole.
        let mut s = Session::new(40, 10);
        let mut news = crate::announcer::LineNews::default();
        feed(&mut s, b"\x1b]133;A\x07PS C:\\Users");
        let mut spoken: Vec<String> = Vec::new();
        for event in std::mem::take(&mut s.events) {
            if let SessionEvent::Update(update) = event {
                spoken.extend(news.news(&update));
            }
        }
        assert!(spoken.is_empty(), "half a prompt was said: {spoken:?}");
        feed(&mut s, b"\\Usuario> \x1b]133;B\x07");
        for event in std::mem::take(&mut s.events) {
            if let SessionEvent::Update(update) = event {
                spoken.extend(news.news(&update));
            }
        }
        assert_eq!(spoken, vec!["PS C:\\Users\\Usuario> "]);
    }

    /// Trimming takes the oldest lines out and leaves the rest -- command blocks, the line
    /// the cursor is on, and what comes next -- exactly as it was, numbered from 0.
    #[test]
    fn trimming_keeps_the_newest_lines() {
        let mut s = Session::new(40, 20);
        feed(&mut s, b"\x1b]133;A\x07PS> \x1b]133;B\x07one\r\n\x1b]133;C\x07a\r\nb\r\n\x1b]133;D;0\x07");
        feed(&mut s, b"\x1b]133;A\x07PS> \x1b]133;B\x07two\r\n\x1b]133;C\x07c\r\n\x1b]133;D;1\x07\x1b]133;A\x07PS> \x1b]133;B\x07");
        assert_eq!(lines(&s), vec!["PS> one", "a", "b", "PS> two", "c", "PS> "]);

        let removed = s.trim_front(3);
        assert_eq!(removed, "PS> one\na\nb\n".len());
        assert_eq!(lines(&s), vec!["PS> two", "c", "PS> "]);
        assert_eq!(s.transcript.offsets, vec![0, 8, 10]);
        assert_eq!(s.transcript.length, 15);
        let ran: Vec<_> = s.command_blocks().into_iter().filter(|b| !b.command.is_empty()).collect();
        assert_eq!(ran.len(), 1);
        assert_eq!((ran[0].command.as_str(), ran[0].command_line(), ran[0].output_lines.clone(), ran[0].exit_code), ("two", 0, 1..2, Some(1)));

        // What comes after lands where it should.
        feed(&mut s, b"three\r\n\x1b]133;C\x07d\r\n\x1b]133;D;0\x07\x1b]133;A\x07PS> \x1b]133;B\x07");
        assert_eq!(lines(&s), vec!["PS> two", "c", "PS> three", "d", "PS> "]);
        let ran: Vec<_> = s.command_blocks().into_iter().filter(|b| !b.command.is_empty()).collect();
        assert_eq!((ran[1].command.as_str(), ran[1].command_line(), ran[1].output_lines.clone()), ("three", 2, 3..4));
    }

    #[test]
    fn wrapped_rows_join() {
        let mut s = Session::new(10, 5);
        feed(&mut s, b"0123456789abcdef\r\n");
        assert_eq!(lines(&s), vec!["0123456789abcdef"]);
    }

    #[test]
    fn command_blocks_from_markers() {
        let mut s = Session::new(40, 10);
        feed(&mut s, b"\x1b]133;A\x07PS> \x1b]133;B\x07");
        feed(&mut s, b"ls -la\r\n\x1b]133;C\x07file1\r\nfile2\r\n\x1b]133;D;2\x07\x1b]133;A\x07PS> \x1b]133;B\x07");
        let blocks = s.command_blocks();
        let ran: Vec<_> = blocks.iter().filter(|b| !b.command.is_empty()).collect();
        assert_eq!(ran.len(), 1);
        assert_eq!(ran[0].command, "ls -la");
        assert_eq!(ran[0].exit_code, Some(2));
        assert_eq!(ran[0].output_lines, 1..3);
        assert_eq!(s.transcript.lines[ran[0].command_line()], "PS> ls -la");
    }

    #[test]
    fn completion_report() {
        let mut s = Session::new(40, 10);
        s.data_received(b"\x1b]7770;8;Z2l0IGNoZWM=\x07");
        assert!(s.events.iter().any(|e| matches!(e, SessionEvent::CompleteLine { buffer, cursor: 8, .. } if buffer == "git chec")));
    }

    #[test]
    fn styles_align_with_text() {
        let mut s = Session::new(40, 10);
        feed(&mut s, b"a\x1b[31mred\x1b[0m b\r\n");
        let update = s.events.iter().rev().find_map(|e| match e {
            SessionEvent::Update(u) if !u.new_lines.is_empty() => Some(u.clone()),
            _ => None,
        });
        let update = update.unwrap();
        assert_eq!(update.new_line_styles[0], vec![StyleRun { start: 1, len: 3, color: Some(TermColor::Ansi(1)), background: None, bold: false, underline: false }]);
    }

    /// The colours of the lines stay with their lines, and follow a redraw that changes only
    /// the colour.
    #[test]
    fn lines_keep_their_colour() {
        let mut s = Session::new(40, 10);
        feed(&mut s, b"one\r\n\x1b[31mtwo\x1b[0m\r\nthree\r\n");
        assert_eq!(s.transcript.colors[..3], [None, Some("red".to_string()), None]);
        feed(&mut s, b"\x1b[1;1H\x1b[32mone\x1b[0m\x1b[4;1H");
        assert_eq!(s.transcript.colors[0].as_deref(), Some("green"));
        s.trim_front(1);
        assert_eq!(s.transcript.colors[0].as_deref(), Some("red"));
        assert_eq!(s.transcript.colors.len(), s.transcript.lines.len());
    }
}

#[cfg(test)]
mod conpty_tests {
    use super::*;

    fn feed(s: &mut Session, b: &[u8]) {
        s.data_received(b);
        s.update_due = None;
        s.publish_update(false);
    }

    fn padded(text: &str, cols: usize) -> String {
        format!("{text}{}", " ".repeat(cols - text.chars().count()))
    }

    /// ConPTY sends a row a program filled to the edge with no line break after it, so a
    /// full-screen program's padded rows -- menu items, a rule, the row under it -- arrive
    /// one after the other as if they were one long wrapped line. Each is a line of its own,
    /// without the padding.
    #[test]
    fn padded_rows_are_lines_of_their_own() {
        let mut s = Session::new(20, 8);
        let rule = "\u{2500}".repeat(20);
        let bytes = format!("{}{}{rule}{}\r\n", padded("\u{203a} 1. Alpha", 20), padded("  2. Beta", 20), padded("\u{203a} Ask", 20));
        feed(&mut s, bytes.as_bytes());
        assert_eq!(s.transcript.lines, vec!["\u{203a} 1. Alpha", "  2. Beta", rule.as_str(), "\u{203a} Ask"]);
    }

    /// Text that really runs into the edge is one line, wherever it breaks: in a word, or at
    /// the space between two words.
    #[test]
    fn text_that_wraps_is_one_line() {
        let mut s = Session::new(10, 5);
        feed(&mut s, b"abcd abcd abcd\r\n0123456789abc\r\n");
        assert_eq!(s.transcript.lines, vec!["abcd abcd abcd", "0123456789abc"]);
    }

    /// A program that hid the cursor left it wherever its last write ended -- ConPTY parks it
    /// at the bottom right -- so what it drew is read, all of it, and the blank rows down to
    /// the cursor are not lines. Moving the selection then rewrites two of those lines.
    #[test]
    fn a_hidden_cursor_marks_no_place() {
        let mut s = Session::new(20, 10);
        feed(&mut s, b"Pick a model\r\n\xe2\x80\xba 1. A\r\n  2. B\x1b[?25l\x1b[10;20H");
        assert_eq!(s.transcript.lines, vec!["Pick a model", "\u{203a} 1. A", "  2. B"]);
        s.events.clear();
        feed(&mut s, b"\x1b[2;1H  1. A\x1b[3;1H\xe2\x80\xba 2. B\x1b[10;20H");
        let edits: Vec<(usize, String)> = s
            .events
            .iter()
            .filter_map(|e| if let SessionEvent::Update(u) = e { Some(u.edits.clone()) } else { None })
            .flatten()
            .map(|e| (e.line, e.text))
            .collect();
        assert_eq!(edits, vec![(1, "  1. A".to_string()), (2, "\u{203a} 2. B".to_string())]);
        assert_eq!(s.transcript.count(), 3);
    }

    /// Lines below the cursor say what the screen says now: a menu that closed under the
    /// prompt leaves blank lines, not its items, after the prompt.
    #[test]
    fn rows_below_the_cursor_stay_current() {
        let mut s = Session::new(30, 8);
        feed(&mut s, b"you: /model\r\nSelect\r\n1. A\r\n2. B\r\nPick [1-2]:\r\nhint\x1b[5;12H");
        assert_eq!(s.transcript.lines, vec!["you: /model", "Select", "1. A", "2. B", "Pick [1-2]:"]);
        feed(&mut s, b"\x1b[2;1H\x1b[JKept model\r\n$ ");
        assert_eq!(s.transcript.lines, vec!["you: /model", "Kept model", "$ ", "", ""]);
        // Still blank at the next look: the blank lines at the end go, and the rows they came
        // from are read as new lines when something is drawn there.
        s.update_due = None;
        s.publish_update(false);
        assert_eq!(s.transcript.lines, vec!["you: /model", "Kept model", "$ "]);
        assert_eq!(s.transcript.length, "you: /model\nKept model\n$ \n".len());
        feed(&mut s, b"\r\n1. A\r\n2. B\r\n");
        assert_eq!(s.transcript.lines, vec!["you: /model", "Kept model", "$ ", "1. A", "2. B"]);
    }

    /// A frame erased and drawn again between two updates is not a blank tail: nothing goes.
    #[test]
    fn a_frame_drawn_again_keeps_its_lines() {
        let mut s = Session::new(30, 8);
        feed(&mut s, b"one\r\ntwo\r\nthree");
        feed(&mut s, b"\x1b[1;4H");
        assert_eq!(s.transcript.lines, vec!["one", "two", "three"]);
        feed(&mut s, b"\x1b[2;1H\x1b[J\x1b[1;4H");
        assert_eq!(s.transcript.lines, vec!["one", "", ""]);
        feed(&mut s, b"\x1b[2;1Htwo\r\nthree\x1b[1;4H");
        assert_eq!(s.transcript.lines, vec!["one", "two", "three"]);
        // A blank row the cursor rests on goes with them, as blank rows the cursor reached
        // are not lines yet; it is one again when something is typed there.
        feed(&mut s, b"\x1b[2;1H\x1b[J");
        feed(&mut s, b"");
        assert_eq!(s.transcript.lines, vec!["one"]);
        feed(&mut s, b"x");
        assert_eq!(s.transcript.lines, vec!["one", "x"]);
    }

    /// A row that was the second half of a wrapped line and is a line of its own now does not
    /// overwrite the line it was part of.
    #[test]
    fn a_row_that_stops_continuing_gets_a_line_of_its_own() {
        let mut s = Session::new(10, 5);
        feed(&mut s, b"0123456789abc\r\n");
        assert_eq!(s.transcript.lines, vec!["0123456789abc"]);
        feed(&mut s, b"\x1b[2;1H\x1b[2Kxyz");
        assert_eq!(s.transcript.lines, vec!["0123456789", "xyz"]);
    }

    /// Blank rows at the bottom of what was printed are lines once something follows them.
    #[test]
    fn trailing_blank_rows_wait_for_what_follows() {
        let mut s = Session::new(20, 8);
        feed(&mut s, b"foo\r\n\r\n\r\n");
        assert_eq!(s.transcript.lines, vec!["foo"]);
        feed(&mut s, b"bar\r\n");
        assert_eq!(s.transcript.lines, vec!["foo", "", "", "bar"]);
    }

    /// ConPTY's cls: home, then every row blanked with erase-line, then the next prompt drawn
    /// at the top. The line the command was typed on keeps its text, and the next prompt is a
    /// new line rather than a rewrite of an old one.
    #[test]
    fn conpty_clear_screen_keeps_the_transcript() {
        let mut s = Session::new(40, 6);
        let feed = |s: &mut Session, b: &[u8]| {
            s.data_received(b);
            s.update_due = None;
            s.publish_update(false);
        };
        feed(&mut s, b"PS> echo hi\r\nhi\r\nPS> cls\r\n");
        let mut clear = b"\x1b[H".to_vec();
        for _ in 0..5 {
            clear.extend_from_slice(b"\x1b[K\r\n");
        }
        clear.extend_from_slice(b"\x1b[K\r");
        feed(&mut s, &clear);
        assert_eq!(s.transcript.lines, vec!["PS> echo hi", "hi", "PS> cls"]);
        feed(&mut s, b"\x1b[HPS> dir\r\nout\r\n");
        assert_eq!(s.transcript.lines, vec!["PS> echo hi", "hi", "PS> cls", "PS> dir", "out"]);

        // The command and the clearing in one read.
        let mut s = Session::new(40, 6);
        let mut bytes = b"PS> echo hi\r\nhi\r\nPS> cls\r\n".to_vec();
        bytes.extend_from_slice(&clear);
        bytes.extend_from_slice(b"\x1b[HPS> ");
        feed(&mut s, &bytes);
        assert_eq!(s.transcript.lines, vec!["PS> echo hi", "hi", "PS> cls", "PS> "]);
    }

    /// clear, on a Mac or Linux: the scrollback is erased first, then the screen. What was on
    /// the screen has been read, and is not read again for having fewer rows above it.
    #[test]
    fn erasing_the_scrollback_repeats_nothing() {
        let mut s = Session::new(40, 4);
        let feed = |s: &mut Session, b: &[u8]| {
            s.data_received(b);
            s.update_due = None;
            s.publish_update(false);
        };
        feed(&mut s, b"$ seq 5\r\n1\r\n2\r\n3\r\n4\r\n5\r\n$ clear");
        let before = s.transcript.lines.clone();
        assert_eq!(before.len(), 7);
        feed(&mut s, b"\r\n\x1b[3J\x1b[H\x1b[2J");
        assert_eq!(s.transcript.lines, before);
        feed(&mut s, b"$ echo hi\r\nhi\r\n$ ");
        assert_eq!(s.transcript.lines[7..], ["$ echo hi", "hi", "$ "]);

        // Erased with the screen left as it is: what is on it stays the same lines.
        feed(&mut s, b"1\r\n2\r\n3\r\n4\r\n$ ");
        let before = s.transcript.lines.clone();
        feed(&mut s, b"\x1b[3Jls\r\nfile\r\n$ ");
        let mut after = before[..before.len() - 1].to_vec();
        after.extend(["$ ls", "file", "$ "].map(String::from));
        assert_eq!(s.transcript.lines, after);
    }

    /// Clearing empties the transcript; what comes after it is read as new lines, and the
    /// rows that were on the screen are not read again.
    #[test]
    fn clearing_the_transcript() {
        let mut s = Session::new(40, 6);
        let feed = |s: &mut Session, b: &[u8]| {
            s.data_received(b);
            s.update_due = None;
            s.publish_update(false);
        };
        feed(&mut s, b"one\r\ntwo\r\nPS> ");
        assert_eq!(s.transcript.lines, vec!["one", "two", "PS> "]);
        s.clear_transcript();
        assert!(s.transcript.lines.is_empty());
        assert_eq!(s.transcript.length, 0);
        feed(&mut s, b"three\r\nfour\r\nPS> ");
        assert_eq!(s.transcript.lines, vec!["PS> three", "four", "PS> "]);
        let offsets = s.transcript.offsets.clone();
        assert_eq!(offsets, vec![0, 10, 15]);
    }
}
