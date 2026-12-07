//! What in a batch of transcript changes is worth speaking, and the batching that turns a
//! burst of lines into one utterance. A port of the Mac's Announcer.swift.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::narrator::trim_ws;
use crate::session::TerminalUpdate;
use crate::speech;

/// Picks the lines worth speaking: not blank, not the echo of what the user just typed, and
/// not what was last announced for that same line.
#[derive(Default)]
pub struct LineNews {
    announced: HashMap<usize, String>,
}

impl LineNews {
    pub fn news(&mut self, update: &TerminalUpdate) -> Vec<String> {
        let mut by_line: std::collections::BTreeMap<usize, &str> = std::collections::BTreeMap::new();
        for edit in &update.edits {
            by_line.insert(edit.line, &edit.text);
        }
        for (index, text) in update.new_lines.iter().enumerate() {
            by_line.insert(update.first_new_line + index, text);
        }
        let mut spoken = Vec::new();
        for (line, text) in by_line {
            if trim_ws(text).is_empty() || update.user_echo_lines.contains(&line) || self.announced.get(&line).map(String::as_str) == Some(text) {
                continue;
            }
            self.announced.insert(line, text.to_string());
            spoken.push(text.to_string());
        }
        spoken
    }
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
        }
    }
}

impl Announcer {
    pub fn enqueue(&mut self, lines: Vec<String>) {
        if !self.enabled {
            return;
        }
        let useful: Vec<String> = lines.iter().map(|l| trim_ws(l).to_string()).filter(|l| !l.is_empty()).collect();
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
    fn prompt_defaults() {
        assert_eq!(prompt_default_hint("Continue? [y/N]"), Some(NO));
        assert_eq!(prompt_default_hint("Overwrite? [Y/n/a]: "), Some(YES));
        assert_eq!(prompt_default_hint("Go? [y/n]"), None);
        assert_eq!(prompt_default_hint("Go? [Y/N]"), None);
        assert_eq!(prompt_default_hint("Proceed (default: yes)"), Some(YES));
        assert_eq!(prompt_default_hint("Path (default: .)"), None);
    }
}
