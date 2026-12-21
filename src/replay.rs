//! Replays a raw log (see ACCESSTERM_LOG) through the transcript assembly and prints the
//! transcript it produces, without a window, a shell or a pseudo console. It is how a capture
//! of a program that misbehaves becomes a repeatable check.

use crate::announcer::{LineNews, prepare_speech};
use crate::narrator::{ScreenNarrator, trim_ws};
use crate::session::{Session, SessionEvent, TerminalUpdate};

/// What the UI would have said about a batch of updates, with the UI's rules.
#[derive(Default)]
pub struct ReplaySink {
    pub announced: Vec<String>,
    pub live_text: String,
    /// Up or Down just went to the program: its next redraw says which item is selected,
    /// as the app's command line expects after an arrow.
    pub expecting_selection: bool,
    /// A line's text has gone and its Enter has not: what the program shows meanwhile is not
    /// said, as in the app.
    pub enter_pending: bool,
    news: LineNews,
    announced_live_text: String,
    live_news: crate::announcer::LiveNews,
    narrator: ScreenNarrator,
}

impl ReplaySink {
    pub fn take(&mut self, session: &mut Session) {
        for event in std::mem::take(&mut session.events) {
            match event {
                SessionEvent::Update(update) => self.update(&update),
                SessionEvent::CompleteLine { buffer, cursor, .. } => {
                    self.announced.push(format!("completion: {buffer} (cursor {cursor})"))
                }
                _ => {}
            }
        }
    }

    fn update(&mut self, update: &TerminalUpdate) {
        if let Some(frame) = &update.alternate_frame {
            match self.narrator.narrate(frame) {
                Some(speech) => {
                    if !speech.is_empty() {
                        self.announced.push(format!("screen: {}", speech.join(" / ")));
                    }
                }
                None => self.announced.push("screen: (row diff)".into()),
            }
            return;
        }
        self.live_text = update.live_text.clone();
        let already = self.announced_live_text.clone();
        let mut lines = self.news.news(update);
        if std::env::var_os("ACCESSTERM_DRIVE_DEBUG").is_some() {
            for edit in &update.edits {
                self.announced.push(format!("    [edit {}: {:?} -> {:?}]", edit.line, edit.old, edit.text));
            }
            for (i, text) in update.new_lines.iter().enumerate() {
                self.announced.push(format!("    [new {}: {:?}]", update.first_new_line + i, text));
            }
        }
        if !already.is_empty() {
            lines.retain(|l| trim_ws(l) != already);
        }
        // As the app does after an arrow: the item the redraw selected, and not the redraw.
        let mut selected = None;
        if self.expecting_selection && !update.edits.is_empty() {
            self.expecting_selection = false;
            selected = crate::tab::selected_item(&update.edits);
            if selected.is_some() {
                let redrawn: std::collections::HashSet<&str> = update.edits.iter().map(|e| e.text.as_str()).collect();
                lines.retain(|l| !redrawn.contains(l.as_str()));
            }
        }
        // As the app does: the current line is often the last line printed, said once.
        let question: Vec<String> = self
            .live_question(update)
            .into_iter()
            .filter(|q| !lines.iter().any(|l| trim_ws(l) == trim_ws(q.trim_start_matches("(live) "))))
            .collect();
        if let Some(item) = selected {
            self.announced.push(format!("selected: {item}"));
        }
        if self.enter_pending {
            return;
        }
        lines.extend(question);
        prepare_speech(&mut lines, update, crate::settings::get().announce_colors);
        self.announced.extend(crate::announcer::speakable(&lines));
    }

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
        if question.is_empty() || question == self.announced_live_text {
            return vec![];
        }
        self.announced_live_text = question;
        self.live_news.news(&update.live_text, update.live_text_is_fallback).into_iter().map(|l| format!("(live) {l}")).collect()
    }
}

pub fn run(path: &str) -> i32 {
    let Ok(bytes) = std::fs::read(path) else {
        eprintln!("cannot read {path}");
        return 1;
    };
    let mut session = Session::new(160, 50);
    let mut sink = ReplaySink::default();
    // Fed in small chunks, with an update every few of them, so the assembly sees the bytes
    // arriving the way they arrived from the pseudo console rather than as one lump.
    for (index, chunk) in bytes.chunks(512).enumerate() {
        session.data_received(chunk);
        if index % 15 == 14 {
            session.update_due = None;
            session.publish_update(false);
        }
        sink.take(&mut session);
    }
    session.update_due = None;
    session.publish_update(false);
    sink.take(&mut session);

    println!("--- transcript ---");
    for line in &session.transcript.lines {
        println!("{line}");
    }
    println!("--- announced ---");
    for line in &sink.announced {
        println!("{line}");
    }
    println!("--- blocks ---");
    for block in session.command_blocks().iter().filter(|b| !b.command.is_empty()) {
        println!(
            "block {}: {} output {}..{}{}{}",
            block.command_line(),
            block.command,
            block.output_lines.start,
            block.output_lines.end,
            if block.is_finished { " finished" } else { " running" },
            block.exit_code.map(|c| format!(" exit {c}")).unwrap_or_default()
        );
        for turn in &block.turns {
            println!(
                "  turn {}: {} output {}..{}{}",
                turn.command_line(),
                turn.command,
                turn.output_lines.start,
                turn.output_lines.end,
                if turn.is_finished { " finished" } else { " running" }
            );
        }
    }
    eprintln!("--- live: {}", sink.live_text);
    0
}

/// Replays a hex log (ACCESSTERM_HEXLOG, or the one `--drive` writes beside its raw log)
/// with the same first-reply and redraw windows as a live session.
/// Prints what would be spoken and the transcript.
pub fn run_timed(path: &str) -> i32 {
    let Ok(text) = std::fs::read_to_string(path) else {
        eprintln!("cannot read {path}");
        return 1;
    };
    let mut session = Session::new(160, 50);
    let mut sink = ReplaySink::default();
    let mut batch_due: Option<i64> = None;
    let mut previous: Option<i64> = None;
    // A second look the session asked for (see Session::drop_blank_tail), and when.
    let mut look_at: Option<i64> = None;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(at), Some(tag), Some(count)) = (fields.next(), fields.next(), fields.next()) else { continue };
        if tag != "RX" {
            continue;
        }
        let Ok(at) = at.parse::<i64>() else { continue };
        let count: usize = count.trim_matches(|c| c == '[' || c == ']').parse().unwrap_or(0);
        let bytes: Vec<u8> = fields.take(count).filter_map(|h| u8::from_str_radix(h, 16).ok()).collect();
        if let Some(due) = batch_due.filter(|&due| at >= due) {
            session.update_due = None;
            session.publish_update(false);
            sink.take(&mut session);
            batch_due = None;
            look_at = session.update_due.take().map(|_| due + crate::session::BLANK_TAIL_DELAY.as_millis() as i64);
        }
        if look_at.is_some_and(|due| at >= due) {
            look_at = None;
            session.publish_update(false);
            sink.take(&mut session);
            session.update_due = None;
        }
        let gap = previous.replace(at).map(|p| std::time::Duration::from_millis((at - p).max(0) as u64));
        let due = at + crate::session::frame_delay(gap).as_millis() as i64;
        batch_due.get_or_insert_with(|| look_at.take().map_or(due, |cleanup| cleanup.min(due)));
        session.data_received(&bytes);
        session.events.retain(|e| !matches!(e, SessionEvent::Update(_)));
        sink.take(&mut session);
    }
    for _ in 0..2 {
        session.update_due = None;
        session.publish_update(false);
        sink.take(&mut session);
    }
    println!("--- spoken ---");
    for line in &sink.announced {
        println!("{line}");
    }
    println!("--- transcript ---");
    for (i, line) in session.transcript.lines.iter().enumerate() {
        println!("{i:4} {line}");
    }
    0
}

#[cfg(test)]
pub mod tests {
    //! A real tmux session (captured chunk by chunk with timestamps) replayed through the
    //! session and the narrator with the app's frame timing. Ported from the Mac's TmuxReplayTests.

    use crate::narrator::{ScreenFrame, ScreenNarrator};
    use crate::session::{Session, SessionEvent};

    struct Step {
        frame: ScreenFrame,
        spoken: Option<Vec<String>>,
    }

    fn replay(name: &str) -> Vec<Step> {
        let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
        let text = std::fs::read_to_string(path).unwrap();
        let mut session = Session::new(80, 24);
        let mut narrator = ScreenNarrator::default();
        let mut steps = Vec::new();
        let mut previous = None;
        let mut deadline = None;
        let flush = |session: &mut Session, steps: &mut Vec<Step>, narrator: &mut ScreenNarrator| {
            session.events.clear();
            session.publish_update(false);
            for event in std::mem::take(&mut session.events) {
                if let SessionEvent::Update(update) = event {
                    if let Some(frame) = update.alternate_frame {
                        let spoken = narrator.narrate(&frame);
                        steps.push(Step { frame, spoken });
                    }
                }
            }
        };
        for line in text.lines() {
            let line = line.trim();
            if !line.starts_with('[') {
                continue;
            }
            let inner = &line[1..line.len() - 1];
            let (at, hex) = inner.split_once(',').unwrap();
            let at: i64 = at.trim().parse().unwrap();
            let hex = hex.trim().trim_matches('"');
            if deadline.is_some_and(|due| at >= due) {
                flush(&mut session, &mut steps, &mut narrator);
                deadline = None;
            }
            let bytes: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
            let gap = previous.replace(at).map(|p: i64| std::time::Duration::from_millis((at - p).max(0) as u64));
            deadline.get_or_insert_with(|| at + crate::session::frame_delay(gap).as_millis() as i64);
            session.data_received(&bytes);
            session.events.retain(|e| !matches!(e, SessionEvent::Update(_)));
        }
        if deadline.is_some() {
            flush(&mut session, &mut steps, &mut narrator);
        }
        steps
    }

    pub fn replay_pub(name: &str) -> Vec<(ScreenFrame, Option<Vec<String>>)> {
        replay(name).into_iter().map(|s| (s.frame, s.spoken)).collect()
    }

    #[test]
    fn typing_at_the_prompt_is_silent() {
        for name in ["tmux-shell-vim.jsonl", "tmux-shell-vim-nostatus.jsonl"] {
            let steps = replay(name);
            let mut typed = 0;
            for pair in steps.windows(2) {
                let (a, b) = (&pair[0].frame, &pair[1].frame);
                let (ar, br) = (&a.rows[a.cursor_row], &b.rows[b.cursor_row]);
                if b.cursor_row == a.cursor_row
                    && b.cursor_col == a.cursor_col + 1
                    && br.starts_with("% ")
                    && ar.starts_with("% ")
                    && br.chars().count() == ar.chars().count() + 1
                    && b.rows.last() == a.rows.last()
                {
                    typed += 1;
                    assert_eq!(pair[1].spoken.clone().unwrap_or(vec!["row diff".into()]), Vec::<String>::new(), "{name}: typing was spoken");
                }
            }
            assert!(typed > 8, "{name}: only {typed} typed frames");
        }
    }

    #[test]
    fn enter_reads_output_then_prompt() {
        for name in ["tmux-shell-vim.jsonl", "tmux-shell-vim-nostatus.jsonl"] {
            let steps = replay(name);
            let spoken: Vec<String> = steps.iter().filter_map(|s| s.spoken.as_ref().map(|v| v.join(" / "))).collect();
            assert!(spoken.iter().any(|s| s == "hi / percent"), "{name}: echo hi; got {spoken:?}");
            assert!(
                spoken.iter().any(|s| s.ends_with("tmux dot log / percent") || s.ends_with("tmux dot jsonl / percent")),
                "{name}: ls output then the prompt; got {spoken:?}"
            );
            assert!(!spoken.iter().any(|s| s == "space"), "{name}: a bare 'space' after Return");
        }
    }
}
#[cfg(test)]
mod debug_dump {
    #[test]
    #[ignore]
    fn dump() {
        let steps = super::tests::replay_pub("tmux-shell-vim.jsonl");
        for (i, s) in steps.iter().enumerate() {
            let f = &s.0;
            println!("{i}: row {} col {} vis {} | {:?} | last {:?} | spoken {:?}", f.cursor_row, f.cursor_col, f.cursor_visible, f.rows[f.cursor_row], f.rows.last().unwrap(), s.1);
        }
    }
}
