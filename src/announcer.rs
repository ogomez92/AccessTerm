//! What in a batch of transcript changes is worth speaking, and the batching that turns a
//! burst of lines into one utterance. A port of the Mac's Announcer.swift.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::narrator::trim_ws;
use crate::session::TerminalUpdate;
use crate::speech;

/// Picks the lines worth speaking: not blank, not the echo of what the user just typed, and
/// not what was last announced for that same line.
pub struct LineNews {
    announced: HashMap<usize, String>,
    /// Say the prompt when the shell shows a new one: where a command left you.
    pub speak_prompt: bool,
}

impl Default for LineNews {
    fn default() -> Self {
        LineNews { announced: HashMap::new(), speak_prompt: true }
    }
}

impl LineNews {
    /// The oldest lines were trimmed: line `first` is line 0 now.
    pub fn forget_before(&mut self, first: usize) {
        self.announced = std::mem::take(&mut self.announced).into_iter().filter(|(l, _)| *l >= first).map(|(l, t)| (l - first, t)).collect();
    }

    pub fn news(&mut self, update: &TerminalUpdate) -> Vec<String> {
        let news = self.news_of(update);
        // Blank lines taken off the end: a line that comes again at their place is news.
        if let Some((start, _)) = update.truncated {
            self.announced.retain(|&line, _| line < start);
        }
        news
    }

    fn news_of(&mut self, update: &TerminalUpdate) -> Vec<String> {
        // What the rows this batch rewrote said before, where it had been said: text a
        // program pushed down the screen by printing above it (a status line, a prompt box,
        // the item list of a menu that scrolled) arrives as a "new" line further down.
        let mut displaced: std::collections::HashSet<String> = std::collections::HashSet::new();
        for edit in &update.edits {
            if self.announced.get(&edit.line) == Some(&edit.old) && has_words(&edit.old) {
                displaced.insert(squeeze(&edit.old));
                displaced.insert(gist(&edit.old));
            }
        }
        let mut by_line: std::collections::BTreeMap<usize, &str> = std::collections::BTreeMap::new();
        for edit in &update.edits {
            by_line.insert(edit.line, &edit.text);
        }
        for (index, text) in update.new_lines.iter().enumerate() {
            by_line.insert(update.first_new_line + index, text);
        }
        let mut spoken = Vec::new();
        for (line, text) in by_line {
            // The line the cursor is on at the shell is the prompt. A new prompt is said once,
            // when the shell has finished drawing it (cd tells you where you are now). What is
            // typed after it is not: the command is said when it runs.
            if update.cursor_line == Some(line) && !update.program_is_running {
                if self.speak_prompt
                    && update.prompt_line == Some(line)
                    && !self.announced.contains_key(&line)
                    && !trim_ws(text).is_empty()
                {
                    self.announced.insert(line, text.to_string());
                    spoken.push(text.to_string());
                }
                continue;
            }
            // Said already: the same text, spaced the same or not (a row repainted with or
            // without the padding after it is the same line).
            if trim_ws(text).is_empty() || update.user_echo_lines.contains(&line) || self.announced.get(&line).is_some_and(|said| squeeze(said) == squeeze(text)) {
                continue;
            }
            let previous = self.announced.insert(line, text.to_string());
            if !has_words(text) {
                continue;
            }
            // The same line with only its numbers or its spinner changed: a timer ticking, a
            // percentage rising. Said when it appeared, and again when its words change.
            if previous.as_deref().is_some_and(|p| same_words(p, text)) {
                continue;
            }
            if displaced.contains(&squeeze(text)) || (has_letters(&gist(text)) && displaced.contains(&gist(text))) {
                continue;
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
    !crate::review::strip_drawing(trim_ws(text)).trim().is_empty()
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
            return if changed { vec![trim_ws(live).to_string()] } else { vec![] };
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

/// How long output waits before it goes to the screen reader while it trickles in: barely
/// at all. The session has already gathered each frame, so there is nothing to wait for.
const QUICK: Duration = Duration::from_millis(15);
/// How long output gathers while it floods in, so the screen reader hears the latest of it
/// instead of falling ever further behind.
const FLOOD_GATHER: Duration = Duration::from_millis(400);
/// The window a flood is measured over.
const FLOOD_WINDOW: Duration = Duration::from_millis(1500);

/// Sends output to the screen reader as soon as it appears. While output trickles in, each
/// batch is queued behind the last, so nothing is cut off. When it floods in (more than
/// `max_lines` lines inside a second and a half) the screen reader could never keep up, so
/// batches are gathered for a moment, only the last `max_lines` lines of each are spoken, and
/// they interrupt the stale backlog: what is heard stays current.
pub struct Announcer {
    /// When off, streamed output is silent. Bells and explicit reads still speak.
    pub enabled: bool,
    pub max_lines: usize,
    pending: Vec<String>,
    flush_at: Option<Instant>,
    pub last_spoken: String,
    /// When each recent line was sent, for telling a trickle from a flood.
    recent: std::collections::VecDeque<Instant>,
    /// End lines without punctuation of their own with a period (see `with_period`).
    pub add_periods: bool,
}

impl Default for Announcer {
    fn default() -> Self {
        Announcer {
            enabled: true,
            max_lines: 30,
            pending: Vec::new(),
            flush_at: None,
            last_spoken: String::new(),
            recent: std::collections::VecDeque::new(),
            add_periods: true,
        }
    }
}

impl Announcer {
    pub fn enqueue(&mut self, lines: Vec<String>) {
        if !self.enabled {
            return;
        }
        let useful: Vec<String> =
            speakable(&lines).into_iter().map(|l| if self.add_periods { with_period(&l) } else { l }).collect();
        if useful.is_empty() {
            return;
        }
        self.pending.extend(useful);
        if self.flush_at.is_none() {
            // One big batch goes at once; only output that keeps flooding in is gathered.
            let now = Instant::now();
            self.forget_old(now);
            let delay = if self.recent.len() > self.max_lines { FLOOD_GATHER } else { QUICK };
            self.flush_at = Some(now + delay);
        }
    }

    fn forget_old(&mut self, now: Instant) {
        while self.recent.front().is_some_and(|&t| now.duration_since(t) > FLOOD_WINDOW) {
            self.recent.pop_front();
        }
    }

    fn flooding(&mut self, now: Instant) -> bool {
        self.forget_old(now);
        self.recent.len() + self.pending.len() > self.max_lines
    }

    /// Drops output not yet spoken: a key the user pressed makes it stale.
    pub fn discard_pending(&mut self) {
        self.pending.clear();
        self.flush_at = None;
    }

    pub fn announce_now(&mut self, text: &str, priority: Priority) {
        self.post(text, priority);
    }

    pub fn tick(&mut self, now: Instant) {
        if self.flush_at.is_some_and(|at| at <= now) {
            self.flush_at = None;
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let now = Instant::now();
        let flooding = self.flooding(now);
        let start = self.pending.len().saturating_sub(self.max_lines);
        let text = self.pending[start..].join("\n");
        // Only whether there were more than max_lines matters, so no more are remembered.
        for _ in 0..self.pending.len().min(self.max_lines + 1) {
            self.recent.push_back(now);
        }
        self.pending.clear();
        // In a flood, the newest output replaces whatever is still queued in the reader.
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

/// The hint spoken after a yes/no prompt, so that what pressing Enter alone does is heard
/// rather than inferred from which letter a program happened to capitalise. Only the
/// announcement gets the hint: the transcript stays verbatim.
pub fn prompt_default_spoken(line: &str) -> String {
    match prompt_default_hint(line) {
        Some(hint) => format!("{line}{hint}"),
        None => line.to_string(),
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
