//! What in a batch of transcript changes is worth speaking, and the batching that turns a
//! burst of lines into one utterance. A port of the Mac's Announcer.swift.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::narrator::trim_ws;
use crate::session::TerminalUpdate;
use crate::speech;

/// Picks the lines worth speaking: not blank, not the echo of what the user just typed, and
/// not what was last announced for that same line.
pub struct LineNews {
    // Indexed like the transcript. Trimming its front only drops the corresponding
    // entries here, even when a long-running command scrolls one line at a time.
    announced: VecDeque<Option<String>>,
    /// Say the prompt when the shell shows a new one: where a command left you.
    pub speak_prompt: bool,
}

impl Default for LineNews {
    fn default() -> Self {
        LineNews { announced: VecDeque::new(), speak_prompt: true }
    }
}

impl LineNews {
    /// The oldest lines were trimmed: line `first` is line 0 now.
    pub fn forget_before(&mut self, first: usize) {
        self.announced.drain(..first.min(self.announced.len()));
    }

    pub fn news(&mut self, update: &TerminalUpdate) -> Vec<String> {
        let news = self.news_of(update);
        // Blank lines taken off the end: a line that comes again at their place is news.
        if let Some((start, _)) = update.truncated {
            self.announced.truncate(start);
        }
        news
    }

    fn news_of(&mut self, update: &TerminalUpdate) -> Vec<String> {
        // What the rows this batch rewrote said before, where it had been said: text a
        // program pushed down the screen by printing above it (a status line, a prompt box,
        // the item list of a menu that scrolled) arrives as a "new" line further down.
        let mut displaced: std::collections::HashSet<String> = std::collections::HashSet::new();
        for edit in &update.edits {
            if self.announced.get(edit.line).and_then(Option::as_ref) == Some(&edit.old) && has_words(&edit.old) {
                displaced.insert(squeeze(&edit.old));
                displaced.insert(gist(&edit.old));
            }
        }
        // Only edits can arrive out of order or more than once. Appended lines
        // are already consecutive, even when thousands arrive in one batch.
        let mut edits = std::collections::BTreeMap::new();
        for edit in &update.edits {
            if update.new_lines.is_empty() || edit.line < update.first_new_line {
                edits.insert(edit.line, edit.text.as_str());
            }
        }
        let appended = update.new_lines.iter().enumerate().map(|(i, s)| (update.first_new_line + i, s.as_str()));
        let mut spoken = Vec::new();
        for (line, text) in edits.into_iter().chain(appended) {
            if line >= self.announced.len() {
                self.announced.resize_with(line + 1, || None);
            }
            let slot = &mut self.announced[line];
            // The line the cursor is on at the shell is the prompt. A new prompt is said once,
            // when the shell has finished drawing it (cd tells you where you are now). What is
            // typed after it is not: the command is said when it runs.
            if update.cursor_line == Some(line) && !update.program_is_running {
                if self.speak_prompt
                    && update.prompt_line == Some(line)
                    && slot.is_none()
                    && !trim_ws(text).is_empty()
                {
                    *slot = Some(text.to_string());
                    spoken.push(text.to_string());
                }
                continue;
            }
            // Said already: the same text, spaced the same or not (a row repainted with or
            // without the padding after it is the same line).
            if trim_ws(text).is_empty() || update.user_echo_lines.contains(&line)
                || slot.as_ref().is_some_and(|said| said.split_whitespace().eq(text.split_whitespace()))
            {
                continue;
            }
            let previous = slot.replace(text.to_string());
            if !has_words(text) {
                continue;
            }
            // The same line with only its numbers or its spinner changed: a timer ticking, a
            // percentage rising. Said when it appeared, and again when its words change.
            if previous.is_some() || !displaced.is_empty() {
                let summary = gist(text);
                if has_letters(&summary) && (displaced.contains(&summary) || previous.as_deref().is_some_and(|p| gist(p) == summary)) {
                    continue;
                }
                if !displaced.is_empty() && displaced.contains(&squeeze(text)) {
                    continue;
                }
            }
            // A line that grew (a reply streaming in): only what it added.
            if let Some(added) = previous.as_deref().and_then(|p| growth(p, text)) {
                if has_words(added) {
                    spoken.push(trim_ws(added).to_string());
                }
                continue;
            }
            spoken.push(text.to_string());
        }
        spoken
    }
}

/// Whether a line says anything: it is not blank, and not nothing but drawing -- a rule
/// across the screen, a box's border, a progress bar on its own.
pub fn has_words(text: &str) -> bool {
    // None of the drawing or progress bar patterns can remove an ASCII letter
    // or digit. Ordinary output needs no allocation or regex pass.
    text.bytes().any(|b| b.is_ascii_alphanumeric()) || !crate::review::strip_drawing(trim_ws(text)).trim().is_empty()
}

fn has_letters(text: &str) -> bool {
    text.chars().any(char::is_alphabetic)
}

/// A line's text with its runs of blanks made one space and its ends trimmed.
fn squeeze(text: &str) -> String {
    trim_ws(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Characters that move in place while a line stays the same: spinners (braille, stars,
/// dots, shapes) and the cells of a bar.
fn is_moving(c: char) -> bool {
    matches!(c,
        '\u{00b7}' | '\u{2022}' | '\u{2219}' | '*'
        | '\u{2580}'..='\u{259f}'
        | '\u{25a0}'..='\u{25ff}'
        | '\u{2722}'..='\u{274b}'
        | '\u{2800}'..='\u{28ff}')
}

/// What a line says, for telling whether it changed: drawing and bars out (as the output
/// review takes them out), numbers become #, spinner characters become *, ASCII spinner frames (| / - \\ on their own) become *, and blanks
/// one space.
pub fn gist(text: &str) -> String {
    let mut out = String::new();
    for word in crate::review::strip_drawing(trim_ws(text)).split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        if matches!(word, "|" | "/" | "-" | "\\") {
            continue;
        }
        let mut token = String::new();
        let mut in_number = false;
        for c in word.chars() {
            if c.is_ascii_digit() {
                if !in_number {
                    token.push('#');
                }
                in_number = true;
                continue;
            }
            in_number = false;
            if !is_moving(c) {
                token.push(c);
            }
        }
        if !token.is_empty() {
            if !out.is_empty() {
                out.push(' ');
            }
            out.push_str(&token);
        }
    }
    out
}

/// What a line that grew added: the text after what was said before, from the start of the
/// word that was cut off if it was cut mid-word, so the word is heard whole. None when the
/// line did not grow from what was said.
pub fn growth<'a>(said: &str, now: &'a str) -> Option<&'a str> {
    let said = said.trim_end();
    if said.is_empty() || now.len() <= said.len() || !now.starts_with(said) {
        return None;
    }
    let rest = &now[said.len()..];
    if trim_ws(rest).is_empty() {
        return None;
    }
    let cut_mid_word = said.chars().last().is_some_and(char::is_alphanumeric) && rest.chars().next().is_some_and(char::is_alphanumeric);
    if cut_mid_word {
        let start = said.rfind(char::is_whitespace).map_or(0, |i| i + said[i..].chars().next().map_or(1, char::len_utf8));
        return Some(&now[start..]);
    }
    Some(rest)
}

/// What is new in the live text -- the line the cursor is on, and what a program shows under
/// it -- while a program runs. The cursor's line is said when it changes, or only what it
/// added when it grew. The lines under it (an input box's hints, a footer, a status bar) are
/// said once each while the program runs, and again only when their words change: a program
/// redraws them over and over, toggling between the same few states.
#[derive(Default)]
pub struct LiveNews {
    last_first: String,
    last_fallback: String,
    said_below: std::collections::HashSet<String>,
}

impl LiveNews {
    /// The program ended: what it showed is forgotten.
    pub fn reset(&mut self) {
        self.last_first.clear();
        self.last_fallback.clear();
        self.said_below.clear();
    }

    /// Remembers live text said some other way, so it is not said again.
    pub fn note(&mut self, live: &str) {
        let mut lines = live.split('\n');
        self.last_first = lines.next().unwrap_or("").to_string();
        for line in lines.filter(|l| has_words(l)) {
            self.said_below.insert(gist(line));
        }
    }

    /// `fallback`: the live text is not at the cursor but the last line of what was just
    /// drawn (the cursor is hidden, or resting on an empty row): it is compared with the last
    /// such line, and leaves what the cursor's line said alone -- a frame caught while a
    /// program had the cursor hidden for a moment must not make its input line news again.
    pub fn news(&mut self, live: &str, fallback: bool) -> Vec<String> {
        if fallback {
            let changed = trim_ws(live) != trim_ws(&self.last_fallback) && has_words(live) && !same_words(&self.last_fallback, live);
            self.last_fallback = live.to_string();
            if !changed || trim_ws(live) == trim_ws(&self.last_first) {
                return vec![];
            }
            // When the cursor moves below a streamed line, LineNews has the
            // last increment. Match that increment so it is only spoken once.
            let added = growth(&self.last_first, live).unwrap_or(live);
            return vec![trim_ws(added).to_string()];
        }
        let mut lines = live.split('\n');
        let first = lines.next().unwrap_or("");
        let mut out = Vec::new();
        if trim_ws(first) != trim_ws(&self.last_first) && has_words(first) && !same_words(&self.last_first, first) {
            match growth(&self.last_first, first) {
                Some(added) => out.push(trim_ws(added).to_string()),
                None => out.push(trim_ws(first).to_string()),
            }
        }
        self.last_first = first.to_string();
        for line in lines {
            if has_words(line) && self.said_below.insert(gist(line)) {
                out.push(trim_ws(line).to_string());
            }
        }
        out
    }
}

/// Whether two versions of a line say the same words, and differ only in numbers and
/// spinners. Lines of nothing but numbers are not counters: "39" then "40" is news.
pub fn same_words(old: &str, new: &str) -> bool {
    let g = gist(new);
    has_letters(&g) && gist(old) == g
}

/// The lines of a batch as they are spoken: each line of each item on its own, blank lines
/// and lines of nothing but drawing left out.
pub fn speakable(items: &[String]) -> Vec<String> {
    items.iter().flat_map(|item| item.split('\n')).map(trim_ws).filter(|l| has_words(l)).map(str::to_string).collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// Interrupts whatever is being said.
    High,
    /// Waits its turn.
    Medium,
}

// Keep the most recent complete lines. A long result in isolation still gets
// read in full (up to the line limit). Several rapid updates can build a speech
// backlog even if each was a single long line.
const FLOOD_LINES: usize = 30;
const FLOOD_WORDS: usize = 60;
const FLOOD_WINDOW: Duration = Duration::from_millis(1500);
const FLOOD_GATHER: Duration = Duration::from_millis(400);
const FLOOD_QUIET: Duration = Duration::from_millis(120);
const WORD_WAIT: Duration = Duration::from_millis(100);

struct Batch {
    at: Instant,
    lines: usize,
    words: usize,
}

pub struct Announcer {
    /// When off, streamed output is silent. Bells and explicit reads still speak.
    pub enabled: bool,
    pending: VecDeque<String>,
    /// The end of a reply still being written, possibly halfway through a word.
    fragment: Option<(String, Instant)>,
    last_input: Option<Instant>,
    last_interrupt: Option<Instant>,
    pub last_spoken: String,
    recent: VecDeque<Batch>,
    /// End lines without punctuation of their own with a period (see `with_period`).
    pub add_periods: bool,
}

impl Default for Announcer {
    fn default() -> Self {
        Announcer {
            enabled: true,
            pending: VecDeque::new(),
            fragment: None,
            last_input: None,
            last_interrupt: None,
            last_spoken: String::new(),
            recent: VecDeque::new(),
            add_periods: true,
        }
    }
}

impl Announcer {
    /// An increment can start with the whole word that the previous frame cut
    /// in two. Rejoin using the actual edit, never by guessing from similar
    /// words on neighbouring lines. Leave decorated lines and prompts alone.
    pub fn enqueue_output(&mut self, mut lines: Vec<String>, update: &TerminalUpdate) {
        if !self.enabled || lines.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut joined = false;
        if let Some((mut held, _)) = self.fragment.take() {
            let continuation = update.edits.iter().find_map(|edit| {
                let old = edit.old.trim_end();
                let added = growth(old, &edit.text)?;
                if old.ends_with(&held) && trim_ws(added) == trim_ws(&lines[0]) {
                    edit.text.strip_prefix(old)
                } else {
                    None
                }
            });
            if let Some(rest) = continuation {
                held.push_str(rest);
                lines[0] = held;
                joined = true;
            } else {
                self.enqueue_at(&[held], now);
            }
        }

        let mut open_line = false;
        if update.program_is_running && update.cursor_line.is_some() && !update.live_text_is_fallback {
            let live = update.live_text.split('\n').next().unwrap_or("");
            let single = lines.len() == 1;
            let last = lines.last_mut().unwrap();
            let growing = (joined && single) || update.edits.iter().any(|e| {
                Some(e.line) == update.cursor_line && growth(&e.old, &e.text).is_some_and(|s| trim_ws(s) == trim_ws(last))
            });
            let tail = trim_ws(last);
            if !tail.is_empty() && trim_ws(live).ends_with(tail) && (growing || trim_ws(live) == tail) {
                let words = tail.split_whitespace().take(8).count();
                let open = tail.ends_with(|c: char| c.is_alphanumeric() || matches!(c, '-' | '\'' | '’'));
                // A new paragraph may start in the very frame that flushes a
                // flood batch. Its first word can still be incomplete.
                let streaming = self.last_interrupt.is_some_and(|at| now.duration_since(at) < FLOOD_WINDOW);
                if (growing || streaming) && open && words < 8 {
                    // Group short increments into phrases. A pause also finishes
                    // the phrase, including a final word without punctuation.
                    self.fragment = Some((tail.to_string(), now));
                    lines.pop();
                } else if open && words >= 2 {
                    // This is a phrase inside a line. Do not add a spoken full stop.
                    open_line = true;
                    if !live.ends_with(char::is_whitespace) {
                        if let Some((ready, held)) = tail.rsplit_once(char::is_whitespace) {
                            self.fragment = Some((held.to_string(), now));
                            *last = ready.to_string();
                        }
                    }
                }
            }
        }
        self.queue_lines(&lines, now, open_line);
    }

    pub fn enqueue(&mut self, lines: Vec<String>) {
        self.enqueue_at(&lines, Instant::now());
    }

    fn enqueue_at(&mut self, lines: &[String], now: Instant) {
        self.queue_lines(lines, now, false);
    }

    fn queue_lines(&mut self, lines: &[String], now: Instant, open_line: bool) {
        if !self.enabled {
            return;
        }
        // One extra line records that the batch overflowed. Work backwards so
        // skipped lines in a big burst never need formatting or storing.
        let newest = lines.iter().rev().flat_map(|s| s.rsplit('\n')).map(trim_ws)
            .filter(|s| has_words(s)).take(FLOOD_LINES + 1);
        let mut batch = Vec::new();
        for (index, line) in newest.enumerate() {
            let period = self.add_periods && !(open_line && index == 0);
            batch.push(if period { with_period(line) } else { line.to_string() });
        }
        if batch.is_empty() {
            return;
        }
        self.last_input = Some(now);
        let drop_count = (self.pending.len() + batch.len()).saturating_sub(FLOOD_LINES + 1);
        self.pending.drain(..drop_count);
        self.pending.extend(batch.into_iter().rev());
    }

    /// The user muted, left this terminal, or asked for something more recent.
    pub fn discard_pending(&mut self) {
        self.pending.clear();
        self.fragment = None;
        self.recent.clear();
        self.last_interrupt = None;
        self.last_input = None;
    }

    pub fn announce_now(&mut self, text: &str, priority: Priority) {
        self.post(text, priority);
    }

    /// All changes in this UI tick have arrived. Send ordinary output now.
    /// During sustained output avoid interrupting every frame, but send the
    /// tail promptly when the stream pauses (often at a question or prompt).
    pub fn tick(&mut self, now: Instant) {
        if !self.enabled {
            self.discard_pending();
            return;
        }
        if self.fragment.as_ref().is_some_and(|(_, at)| now.duration_since(*at) >= WORD_WAIT) {
            let (tail, at) = self.fragment.take().unwrap();
            self.enqueue_at(&[tail], at);
        }
        let Some(last) = self.last_input else { return };
        if self.last_interrupt.is_some_and(|at| now.duration_since(at) < FLOOD_GATHER)
            && (self.fragment.is_some() || now.duration_since(last) < FLOOD_QUIET)
        {
            return;
        }
        self.last_input = None;
        while self.recent.front().is_some_and(|b| now.duration_since(b.at) > FLOOD_WINDOW) {
            self.recent.pop_front();
        }
        let lines = self.pending.len();
        let words = self.pending.iter().flat_map(|l| l.split_whitespace()).take(FLOOD_WORDS + 1).count();
        let flooding = lines + self.recent.iter().map(|b| b.lines).sum::<usize>() > FLOOD_LINES
            || (self.recent.len() >= 2 && words + self.recent.iter().map(|b| b.words).sum::<usize>() > FLOOD_WORDS);
        self.recent.push_back(Batch { at: now, lines, words });

        if flooding {
            self.last_interrupt = Some(now);
            // Never split a line or lose the latest question, even if it is long.
            let mut left = FLOOD_WORDS;
            let mut keep = 0;
            for line in self.pending.iter().rev().take(FLOOD_LINES) {
                let count = line.split_whitespace().take(left + 1).count();
                if count > left {
                    break;
                }
                left -= count;
                keep += 1;
            }
            self.pending.drain(..lines - keep.max(1));
        }
        let text = self.pending.make_contiguous().join("\n");
        self.pending.clear();
        self.post(&text, if flooding { Priority::High } else { Priority::Medium });
    }

    pub fn repeat_last(&mut self) {
        let text = if self.last_spoken.is_empty() { "Nothing to repeat".to_string() } else { self.last_spoken.clone() };
        self.post(&text, Priority::High);
    }

    fn post(&mut self, text: &str, priority: Priority) {
        if text != "Nothing to repeat" {
            self.last_spoken = text.to_string();
        }
        speech::speak(text, priority == Priority::High);
    }
}

/// A line as spoken: with a period at the end when it has no punctuation of its own there.
/// Speech runs lines together otherwise ("On branch main Your branch is up to date"); with
/// it, each is heard as a line, with the pause a full stop gives.
pub fn with_period(line: &str) -> String {
    let line = line.trim_end();
    match line.chars().last() {
        None => String::new(),
        Some(c) if ".!?:;,\u{2026}\u{3002}\u{ff01}\u{ff1f}".contains(c) => line.to_string(),
        Some(_) => format!("{line}."),
    }
}

/// Add colour names and yes/no defaults to speech only. Both the live UI
/// and diagnostic replays prepare a whole batch together.
pub fn prepare_speech(lines: &mut [String], update: &TerminalUpdate, announce_colors: bool) {
    if announce_colors {
        crate::colors::annotate(lines, update);
    }
    for line in lines {
        if let Some(hint) = prompt_default_hint(line) {
            line.push_str(hint);
        }
    }
}

const YES: &str = " Press Enter for yes.";
const NO: &str = " Press Enter for no.";

pub fn prompt_default_hint(line: &str) -> Option<&'static str> {
    let tail = line.trim_matches(|c| c == ' ' || c == '\t' || c == ':');
    if let (true, Some(open)) = (tail.ends_with(']'), tail.rfind('[')) {
        return hint_for_choices(&tail[open + 1..tail.len() - 1]);
    }
    if let (true, Some(open)) = (tail.ends_with(')'), tail.rfind('(')) {
        let words: String = tail[open + 1..tail.len() - 1].to_lowercase().chars().filter(|c| !" \t:=".contains(*c)).collect();
        return match words.as_str() {
            "defaultyes" => Some(YES),
            "defaultno" => Some(NO),
            _ => None,
        };
    }
    None
}

fn hint_for_choices(choices: &str) -> Option<&'static str> {
    let parts: Vec<&str> = choices.split('/').collect();
    let letters: Vec<char> = parts
        .iter()
        .filter_map(|p| {
            let mut chars = p.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_alphabetic() => Some(c),
                _ => None,
            }
        })
        .collect();
    if letters.len() != parts.len()
        || parts.len() < 2
        || !letters.iter().any(|c| c.eq_ignore_ascii_case(&'y'))
        || !letters.iter().any(|c| c.eq_ignore_ascii_case(&'n'))
    {
        return None;
    }
    let capitals: Vec<char> = letters.iter().copied().filter(|c| c.is_uppercase()).collect();
    match capitals.as_slice() {
        ['Y'] => Some(YES),
        ['N'] => Some(NO),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture_speech() -> std::rc::Rc<std::cell::RefCell<Vec<String>>> {
        let captured = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = captured.clone();
        speech::set_sink(Some(Box::new(move |s| log.borrow_mut().push(s.to_string()))));
        captured
    }

    #[test]
    fn ordinary_output_goes_in_order_in_the_same_tick() {
        let heard = capture_speech();
        let mut a = Announcer::default();
        let now = Instant::now();
        a.enqueue_at(&["First\nSecond".into()], now);
        a.enqueue_at(&["Third".into()], now);
        a.tick(now);
        a.tick(now + FLOOD_GATHER);
        assert_eq!(*heard.borrow(), ["First.\nSecond.\nThird."]);
        let long = "A single paragraph with more than sixty words. ".repeat(10);
        let later = now + Duration::from_secs(2);
        a.enqueue_at(std::slice::from_ref(&long), later);
        a.tick(later);
        assert_eq!(a.last_spoken, long.trim_end());
        assert!(a.last_interrupt.is_none());
        speech::set_sink(None);
    }

    #[test]
    fn a_wrapped_reply_joins_partial_words_and_finishes_only_once() {
        use crate::session::{Session, SessionEvent};
        let heard = capture_speech();
        let mut session = Session::new(16, 8);
        let mut a = Announcer::default();
        let mut news = LineNews::default();
        let mut live = LiveNews::default();
        for bytes in ["\x1b]133;C\x07Early that morning the s", "un rose ov", "er Córdoba.\r\n"] {
            session.data_received(bytes.as_bytes());
            session.tick(session.update_due.unwrap());
            for event in std::mem::take(&mut session.events) {
                if let SessionEvent::Update(update) = event {
                    let mut lines = news.news(&update);
                    for extra in live.news(&update.live_text, update.live_text_is_fallback) {
                        if !lines.contains(&extra) {
                            lines.push(extra);
                        }
                    }
                    a.enqueue_output(lines, &update);
                }
            }
            a.tick(Instant::now());
        }
        a.tick(Instant::now() + WORD_WAIT);
        assert_eq!(*heard.borrow(), ["Early that morning the", "sun rose over Córdoba."]);
        speech::set_sink(None);
    }

    #[test]
    fn a_pause_releases_the_final_word_and_mute_cancels_it() {
        let heard = capture_speech();
        let mut a = Announcer::default();
        let u = TerminalUpdate {
            program_is_running: true, cursor_line: Some(0), live_text: "All tests passed".into(),
            ..Default::default()
        };
        a.enqueue_output(vec![u.live_text.clone()], &u);
        a.tick(Instant::now());
        a.tick(Instant::now() + WORD_WAIT);
        assert_eq!(*heard.borrow(), ["All tests", "passed."]);
        a.enqueue_output(vec![u.live_text.clone()], &u);
        a.discard_pending();
        a.tick(Instant::now() + WORD_WAIT);
        assert_eq!(heard.borrow().len(), 2);
        speech::set_sink(None);
    }

    #[test]
    fn a_thousand_words_in_long_lines_catch_up_and_keep_the_final_question() {
        use crate::session::{Session, SessionEvent};
        let heard = capture_speech();
        let mut a = Announcer::default();
        let mut news = LineNews::default();
        let mut session = Session::new(160, 50);
        let mut now = Instant::now();
        let mut expected = Vec::new();
        // Ten lines per second never reaches the old 30-line threshold.
        for i in 0..50 {
            let line = (i * 20..(i + 1) * 20).map(|j| format!("word{j}")).collect::<Vec<_>>().join(" ");
            session.data_received(format!("{line}\r\n").as_bytes());
            session.tick(session.update_due.unwrap());
            for event in std::mem::take(&mut session.events) {
                if let SessionEvent::Update(update) = event {
                    a.enqueue_at(&news.news(&update), now);
                }
            }
            a.tick(now);
            expected.push(line);
            now += Duration::from_millis(100);
        }
        assert_eq!(session.transcript.lines, expected);
        assert!(a.last_interrupt.is_some());
        assert!(heard.borrow().len() < 25);
        a.enqueue_at(&["Continue? [y/N] Press Enter for no.".into()], now);
        a.tick(now + FLOOD_QUIET);
        assert!(a.last_spoken.ends_with("Continue? [y/N] Press Enter for no."));
        assert!(heard.borrow().iter().any(|s| s.contains("word999.")));
        assert!(a.pending.is_empty());
        speech::set_sink(None);
    }

    #[test]
    fn flood_is_bounded_and_muting_drops_the_backlog() {
        let heard = capture_speech();
        let mut a = Announcer::default();
        let now = Instant::now();
        let batch: Vec<_> = (0..1000).map(|i| i.to_string()).collect();
        a.enqueue_at(&batch, now);
        assert_eq!(a.pending.len(), FLOOD_LINES + 1);
        a.tick(now);
        assert_eq!(a.last_spoken.lines().count(), FLOOD_LINES);
        assert!(a.last_spoken.starts_with("970.\n"));
        assert!(a.last_spoken.ends_with("999."));
        a.enqueue_at(&["Stale".into()], now);
        a.tick(now);
        a.enabled = false;
        a.tick(now + FLOOD_GATHER);
        a.enabled = true;
        a.enqueue_at(&["Fresh".into()], now + FLOOD_GATHER);
        a.tick(now + FLOOD_GATHER);
        assert_eq!(heard.borrow().len(), 2);
        assert_eq!(a.last_spoken, "Fresh.");
        assert!(a.last_interrupt.is_none());
        speech::set_sink(None);
    }

    #[test]
    fn trimming_and_reusing_line_numbers_preserves_redraw_history() {
        use crate::transcript::Edit;
        let mut n = LineNews::default();
        n.news(&TerminalUpdate { new_lines: vec!["old".into(), "".into(), "still here".into()], ..Default::default() });
        n.forget_before(1);
        let edit = Edit { line: 1, location: 1, length: 10, text: "still  here".into(), old: "still here".into() };
        assert!(n.news(&TerminalUpdate { edits: vec![edit], truncated: Some((1, 1)), ..Default::default() }).is_empty());
        let reused = TerminalUpdate { new_lines: vec!["still here".into()], first_new_line: 1, ..Default::default() };
        assert_eq!(n.news(&reused), ["still here"]);
    }

    #[test]
    fn counters_and_spinners_are_not_news() {
        assert!(same_words("Working (5s \u{2022} esc to interrupt)", "Working (6s \u{2022} esc to interrupt)"));
        assert!(same_words("\u{280b} Compiling", "\u{2819} Compiling"));
        assert!(same_words("Downloading 45% [####    ]", "Downloading 46% [#####   ]"));
        assert!(same_words("| Loading", "/ Loading"));
        assert!(!same_words("Working (5s)", "Worked for 8s"));
        assert!(!same_words("39", "40"));
        assert!(!same_words("Compiling foo", "Compiling bar"));
    }

    #[test]
    fn a_growing_line_says_what_it_added_in_whole_words() {
        assert_eq!(growth("\u{2022} The", "\u{2022} The sea sh"), Some(" sea sh"));
        assert_eq!(growth("\u{2022} The sea sh", "\u{2022} The sea shimmers in"), Some("shimmers in"));
        assert_eq!(growth("The sea shimmers in", "The sea shimmers in the sun."), Some(" the sun."));
        assert_eq!(growth("Caf\u{e9}", "Caf\u{e9}s open"), Some("Caf\u{e9}s open"));
        assert_eq!(growth("abc", "xyz abc"), None);
        assert_eq!(growth("abc", "abc"), None);
        assert_eq!(growth("abc ", "abc   "), None);
    }

    impl LiveNews {
        fn news_t(&mut self, live: &str) -> Vec<String> {
            self.news(live, false)
        }
    }

    #[test]
    fn what_shows_under_the_cursor_is_said_once() {
        let mut live = LiveNews::default();
        assert_eq!(live.news_t("> Ask anything\n\u{2500}\u{2500}\n  ? for shortcuts"), vec!["> Ask anything", "? for shortcuts"]);
        assert_eq!(live.news_t("> Ask anything\n\u{2500}\u{2500}\n  esc to interrupt"), vec!["esc to interrupt"]);
        assert!(live.news_t("> Ask anything\n\u{2500}\u{2500}\n  ? for shortcuts").is_empty());
        assert_eq!(live.news_t("Your name:"), vec!["Your name:"]);
        assert_eq!(live.news_t("Downloading 4%"), vec!["Downloading 4%"]);
        assert!(live.news_t("Downloading 5%").is_empty());
        live.reset();
        assert_eq!(live.news_t("x\n  ? for shortcuts"), vec!["x", "? for shortcuts"]);
        // A frame caught with the cursor hidden says its last line, and leaves the cursor's
        // line as it was: coming back to it is not news.
        assert_eq!(live.news("Working", true), vec!["Working"]);
        assert!(live.news_t("x\n  ? for shortcuts").is_empty());
    }

    #[test]
    fn drawing_alone_is_not_spoken() {
        assert!(!has_words("\u{2500}\u{2500}\u{2500}\u{2500}"));
        assert!(!has_words("  \u{256d}\u{2500}\u{256e}  "));
        assert!(has_words("\u{2502} hello \u{2502}"));
        assert!(has_words("$"));
        assert_eq!(speakable(&["a\n\u{2500}\u{2500}\u{2500}\n  b  ".to_string(), "  ".to_string()]), vec!["a", "b"]);
    }

    /// A program that prints above its prompt box pushes the box down: the box's lines arrive
    /// as new lines under what was printed, and are not said again.
    #[test]
    fn text_pushed_down_is_not_said_again() {
        use crate::transcript::Edit;
        let mut news = LineNews::default();
        let first = TerminalUpdate { new_lines: vec!["Working (5s)".into(), "> Ask anything".into()], program_is_running: true, ..Default::default() };
        assert_eq!(news.news(&first), vec!["Working (5s)", "> Ask anything"]);
        let edit = |line: usize, old: &str, text: &str| Edit { line, location: 0, length: 0, text: text.into(), old: old.into() };
        let pushed = TerminalUpdate {
            edits: vec![edit(0, "Working (5s)", "answer line 1"), edit(1, "> Ask anything", "answer line 2")],
            new_lines: vec!["Working (6s)".into(), "> Ask anything".into()],
            first_new_line: 2,
            program_is_running: true,
            ..Default::default()
        };
        assert_eq!(news.news(&pushed), vec!["answer line 1", "answer line 2"]);
    }

    #[test]
    fn lines_get_a_period_unless_they_have_punctuation() {
        assert_eq!(with_period("Claude Code v2.1.337"), "Claude Code v2.1.337.");
        assert_eq!(with_period("auto mode on (shift+tab to cycle)"), "auto mode on (shift+tab to cycle).");
        assert_eq!(with_period("$"), "$.");
        assert_eq!(with_period("On branch main"), "On branch main.");
        assert_eq!(with_period("Your name:"), "Your name:");
        assert_eq!(with_period("Done."), "Done.");
        assert_eq!(with_period("Really?  "), "Really?");
    }

    #[test]
    fn prompt_defaults() {
        assert_eq!(prompt_default_hint("Continue? [y/N]"), Some(NO));
        assert_eq!(prompt_default_hint("Overwrite? [Y/n/a]: "), Some(YES));
        assert_eq!(prompt_default_hint("Go? [y/n]"), None);
        assert_eq!(prompt_default_hint("Go? [Y/N]"), None);
        assert_eq!(prompt_default_hint("Proceed (default: yes)"), Some(YES));
        assert_eq!(prompt_default_hint("Path (default: .)"), None);
    }
}
