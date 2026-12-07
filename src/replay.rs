//! Replays a raw log (see ACCESSTERM_LOG) through the transcript assembly and prints the
//! transcript it produces, without a window, a shell or a pseudo console. It is how a capture
//! of a program that misbehaves becomes a repeatable check.

use crate::announcer::{LineNews, prompt_default_spoken};
use crate::narrator::{ScreenNarrator, trim_ws};
use crate::session::{Session, SessionEvent, TerminalUpdate};

/// What the UI would have said about a batch of updates, with the UI's rules.
#[derive(Default)]
pub struct ReplaySink {
    pub announced: Vec<String>,
    pub live_text: String,
    news: LineNews,
    announced_live_text: String,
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
        if !already.is_empty() {
            lines.retain(|l| trim_ws(l) != already);
        }
        // As the app does: the current line is often the last line printed, said once.
        let question: Vec<String> =
            self.live_question(update).into_iter().filter(|q| !lines.iter().any(|l| trim_ws(l) == trim_ws(q))).collect();
        self.announced.extend(lines.into_iter().chain(question).map(|l| prompt_default_spoken(&l)));
    }

    fn live_question(&mut self, update: &TerminalUpdate) -> Vec<String> {
        if !update.program_is_running {
            self.announced_live_text.clear();
            return vec![];
        }
        if update.live_text_is_user_echo {
            return vec![];
        }
        let question = trim_ws(&update.live_text).to_string();
        if question.is_empty() || question == self.announced_live_text {
            return vec![];
        }
        self.announced_live_text = question.clone();
        vec![question]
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

#[cfg(test)]
pub mod tests {
    //! A real tmux session (captured chunk by chunk with timestamps) replayed through the
    //! session and the narrator the way the app does: bytes that arrive within 30 ms of each
    //! other become one frame. Ported from the Mac's TmuxReplayTests.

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
        let mut window_start: i64 = -1000;
        let mut pending = false;
        let mut flush = |session: &mut Session, steps: &mut Vec<Step>, narrator: &mut ScreenNarrator| {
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
            if pending && at - window_start >= 30 {
                flush(&mut session, &mut steps, &mut narrator);
                pending = false;
            }
            let bytes: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
            if !pending {
                window_start = at;
                pending = true;
            }
            session.data_received(&bytes);
            session.events.retain(|e| !matches!(e, SessionEvent::Update(_)));
        }
        if pending {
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
