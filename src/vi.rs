//! vi-style modal editing for a single line, with no UI in it: the command line gives it keys
//! and its text and caret, and gets back what to say. A port of the Mac's ViLineEditor.
//!
//! What it knows: counts (`3w`, `2x`), the motions `h l 0 ^ $ w b e W B E f F t T ; ,`, the
//! operators `d c y` with those motions or doubled for the whole line, `x X D C s S Y`,
//! `i a I A`, `r`, `~`, `p P`, `u` and Control-R, and `j k` as history down and up.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViMode {
    Insert,
    Normal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// Text the caret landed on, said as the command line says any text.
    Say(String),
    /// Said as it is.
    Message(String),
    Deleted(String),
    Yanked(String),
    Pasted(String),
    /// `j` and `k`: history, newer and older.
    History { older: bool },
    /// A key that does nothing here.
    Invalid,
}

#[derive(Clone)]
struct Snapshot {
    text: Vec<char>,
    caret: usize,
}

#[derive(Clone, Copy)]
struct Motion {
    end: isize,
    inclusive: bool,
}

#[derive(PartialEq, Clone, Copy)]
enum Class {
    Blank,
    Word,
    Punctuation,
}

pub struct ViLineEditor {
    pub mode: ViMode,
    /// What `d`, `c`, `y`, `x` and friends last took, for `p`.
    pub register: String,
    count: String,
    operator_key: Option<char>,
    operator_count: Option<usize>,
    awaiting: Option<char>,
    last_find: Option<(char, char)>,
    undo_stack: Vec<Snapshot>,
    redo_stack: Vec<Snapshot>,
    insert_needs_checkpoint: bool,
}

impl Default for ViLineEditor {
    fn default() -> Self {
        ViLineEditor {
            mode: ViMode::Insert,
            register: String::new(),
            count: String::new(),
            operator_key: None,
            operator_count: None,
            awaiting: None,
            last_find: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            insert_needs_checkpoint: true,
        }
    }
}

fn is_blank(c: char) -> bool {
    c == ' ' || c == '\t'
}

fn kind(c: char, big: bool) -> Class {
    if is_blank(c) {
        Class::Blank
    } else if big || c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punctuation
    }
}

fn first_non_blank(text: &[char]) -> usize {
    text.iter().position(|&c| !is_blank(c)).unwrap_or(text.len().saturating_sub(1))
}

fn next_word_start(index: usize, text: &[char], big: bool) -> usize {
    let mut j = index;
    if j < text.len() {
        let k = kind(text[j], big);
        if k != Class::Blank {
            while j < text.len() && kind(text[j], big) == k {
                j += 1;
            }
        }
    }
    while j < text.len() && kind(text[j], big) == Class::Blank {
        j += 1;
    }
    j
}

fn previous_word_start(index: usize, text: &[char], big: bool) -> usize {
    if text.is_empty() {
        return 0;
    }
    let mut j = index.min(text.len()) as isize - 1;
    while j > 0 && kind(text[j as usize], big) == Class::Blank {
        j -= 1;
    }
    if j <= 0 {
        return 0;
    }
    let k = kind(text[j as usize], big);
    while j > 0 && kind(text[j as usize - 1], big) == k {
        j -= 1;
    }
    j as usize
}

fn word_end(index: isize, text: &[char], big: bool) -> isize {
    let mut j = index + 1;
    while (j as usize) < text.len() && kind(text[j as usize], big) == Class::Blank {
        j += 1;
    }
    if j as usize >= text.len() {
        return text.len().saturating_sub(1) as isize;
    }
    let k = kind(text[j as usize], big);
    while (j + 1) < text.len() as isize && kind(text[j as usize + 1], big) == k {
        j += 1;
    }
    j
}

fn word_text(index: usize, text: &[char], big: bool) -> String {
    if index >= text.len() {
        return String::new();
    }
    let k = kind(text[index], big);
    if k == Class::Blank {
        return "space".into();
    }
    let (mut start, mut end) = (index, index);
    while start > 0 && kind(text[start - 1], big) == k {
        start -= 1;
    }
    while end + 1 < text.len() && kind(text[end + 1], big) == k {
        end += 1;
    }
    text[start..=end].iter().collect()
}

impl ViLineEditor {
    pub fn reset(&mut self) {
        *self = ViLineEditor::default();
    }

    /// Called before any edit made in insert mode, so a stretch of typing is one undo step.
    pub fn note_insert_edit(&mut self, text: &[char], caret: usize) {
        if !self.insert_needs_checkpoint {
            return;
        }
        self.insert_needs_checkpoint = false;
        self.checkpoint(text, caret);
    }

    /// Escape: leaves insert mode with the caret on the character before it, or cancels a
    /// half-typed command in normal mode.
    pub fn escape(&mut self, text: &[char], caret: &mut usize) -> Vec<Effect> {
        if self.mode == ViMode::Insert {
            self.mode = ViMode::Normal;
            self.insert_needs_checkpoint = true;
            *caret = (*caret as isize - 1).min(text.len() as isize - 1).max(0) as usize;
            return vec![Effect::Message("Normal mode".into())];
        }
        self.clear_pending();
        vec![]
    }

    /// The caret may sit past the last character only in insert mode.
    pub fn clamped(&self, caret: usize, text: &[char]) -> usize {
        if self.mode != ViMode::Normal {
            return caret;
        }
        (caret as isize).min(text.len() as isize - 1).max(0) as usize
    }

    pub fn normal(&mut self, key: char, text: &mut Vec<char>, caret: &mut usize) -> Vec<Effect> {
        if let Some(waiting) = self.awaiting.take() {
            return self.finish(waiting, key, text, caret);
        }
        if key.is_ascii_digit() && (key != '0' || !self.count.is_empty()) {
            self.count.push(key);
            return vec![];
        }
        let typed: Option<usize> = self.count.parse().ok();
        self.count.clear();

        if let Some(op) = self.operator_key {
            if key == op {
                self.clear_pending();
                return self.apply(op, 0, text.len(), text, caret);
            }
            if "fFtT".contains(key) {
                self.operator_count = Some(self.operator_count.unwrap_or(1) * typed.unwrap_or(1));
                self.awaiting = Some(key);
                return vec![];
            }
            let total = self.operator_count.unwrap_or(1) * typed.unwrap_or(1);
            self.clear_pending();
            return match self.motion(key, total, text, *caret, Some(op)) {
                Some(motion) => self.apply_range(op, motion, text, caret),
                None => vec![Effect::Invalid],
            };
        }

        let n = typed.unwrap_or(1);
        match key {
            'h' | 'l' | '0' | '^' | '$' | 'w' | 'b' | 'e' | 'W' | 'B' | 'E' | ';' | ',' => {
                match self.motion(key, n, text, *caret, None) {
                    Some(target) => self.move_to(target.end, key, text, caret),
                    None => vec![Effect::Invalid],
                }
            }
            'f' | 'F' | 't' | 'T' | 'r' => {
                self.operator_count = typed;
                self.awaiting = Some(key);
                vec![]
            }
            'd' | 'c' | 'y' => {
                self.operator_key = Some(key);
                self.operator_count = typed;
                vec![]
            }
            'x' => self.apply('d', *caret, (*caret + n).min(text.len()), text, caret),
            'X' => self.apply('d', caret.saturating_sub(n), *caret, text, caret),
            'D' => self.apply('d', *caret, text.len(), text, caret),
            'C' => self.apply('c', *caret, text.len(), text, caret),
            's' => self.apply('c', *caret, (*caret + n).min(text.len()), text, caret),
            'S' => self.apply('c', 0, text.len(), text, caret),
            'Y' => self.apply('y', 0, text.len(), text, caret),
            'i' => self.insert_at(*caret, text, caret),
            'a' => self.insert_at(if text.is_empty() { 0 } else { *caret + 1 }, text, caret),
            'I' => self.insert_at(first_non_blank(text), text, caret),
            'A' => self.insert_at(text.len(), text, caret),
            '~' => self.toggle_case(n, text, caret),
            'p' | 'P' => self.put(key == 'P', n, text, caret),
            'u' => self.undo(text, caret),
            '\u{12}' => self.redo(text, caret),
            'j' => vec![Effect::History { older: false }],
            'k' => vec![Effect::History { older: true }],
            _ => vec![Effect::Invalid],
        }
    }

    fn clear_pending(&mut self) {
        self.count.clear();
        self.operator_key = None;
        self.operator_count = None;
        self.awaiting = None;
    }

    fn checkpoint(&mut self, text: &[char], caret: usize) {
        self.undo_stack.push(Snapshot { text: text.to_vec(), caret });
        self.redo_stack.clear();
    }

    fn finish(&mut self, waiting: char, key: char, text: &mut Vec<char>, caret: &mut usize) -> Vec<Effect> {
        let op = self.operator_key.take();
        let total = self.operator_count.take().unwrap_or(1);
        if waiting == 'r' {
            if text.is_empty() || *caret + total > text.len() {
                return vec![Effect::Invalid];
            }
            self.checkpoint(text, *caret);
            for offset in 0..total {
                text[*caret + offset] = key;
            }
            *caret += total - 1;
            return vec![Effect::Say(key.to_string())];
        }
        self.last_find = Some((waiting, key));
        let Some(motion) = Self::find(waiting, key, total, text, *caret) else {
            return vec![Effect::Message("not found".into())];
        };
        if let Some(op) = op {
            return self.apply_range(op, motion, text, caret);
        }
        self.move_to(motion.end, waiting, text, caret)
    }

    fn move_to(&mut self, target: isize, key: char, text: &[char], caret: &mut usize) -> Vec<Effect> {
        let landed = target.min(text.len() as isize - 1).max(0) as usize;
        if landed == *caret {
            let at_start = "hbB0^FT,".contains(key);
            return vec![Effect::Message(if at_start { "start of line" } else { "end of line" }.into())];
        }
        *caret = landed;
        if text.is_empty() {
            return vec![];
        }
        if "wbeWBE".contains(key) {
            return vec![Effect::Say(word_text(landed, text, key.is_uppercase()))];
        }
        vec![Effect::Say(text[landed].to_string())]
    }

    fn apply_range(&mut self, op: char, motion: Motion, text: &mut Vec<char>, caret: &mut usize) -> Vec<Effect> {
        let here = *caret as isize;
        let mut low = here.min(motion.end);
        let mut high = here.max(motion.end);
        if motion.inclusive && motion.end >= here {
            high += 1;
        }
        low = low.max(0);
        high = high.min(text.len() as isize);
        if high < low {
            high = low;
        }
        self.apply(op, low as usize, high as usize, text, caret)
    }

    fn apply(&mut self, op: char, low: usize, high: usize, text: &mut Vec<char>, caret: &mut usize) -> Vec<Effect> {
        if high <= low || high > text.len() {
            if op == 'c' {
                let at = *caret;
                return self.insert_at(at, text, caret);
            }
            return vec![Effect::Message(if text.is_empty() { "empty" } else { "nothing" }.into())];
        }
        let taken: String = text[low..high].iter().collect();
        self.register = taken.clone();
        match op {
            'y' => {
                *caret = low;
                vec![Effect::Yanked(taken)]
            }
            'd' => {
                self.checkpoint(text, *caret);
                text.drain(low..high);
                *caret = self.clamped(low, text);
                vec![Effect::Deleted(taken)]
            }
            _ => {
                self.checkpoint(text, *caret);
                text.drain(low..high);
                self.mode = ViMode::Insert;
                self.insert_needs_checkpoint = false;
                *caret = low;
                vec![Effect::Deleted(taken), Effect::Message("Insert mode".into())]
            }
        }
    }

    fn insert_at(&mut self, position: usize, text: &[char], caret: &mut usize) -> Vec<Effect> {
        self.mode = ViMode::Insert;
        self.insert_needs_checkpoint = true;
        *caret = position.min(text.len());
        vec![Effect::Message("Insert mode".into())]
    }

    fn toggle_case(&mut self, count: usize, text: &mut [char], caret: &mut usize) -> Vec<Effect> {
        if text.is_empty() {
            return vec![Effect::Invalid];
        }
        self.checkpoint(text, *caret);
        let end = (*caret + count).min(text.len());
        for c in &mut text[*caret..end] {
            let flipped: Vec<char> = if c.is_uppercase() { c.to_lowercase().collect() } else { c.to_uppercase().collect() };
            if flipped.len() == 1 {
                *c = flipped[0];
            }
        }
        *caret = self.clamped(end, text);
        let at = (end as isize - 1).min(text.len() as isize - 1).max(0) as usize;
        vec![Effect::Say(text[at].to_string())]
    }

    fn put(&mut self, before: bool, count: usize, text: &mut Vec<char>, caret: &mut usize) -> Vec<Effect> {
        if self.register.is_empty() {
            return vec![Effect::Message("nothing to paste".into())];
        }
        self.checkpoint(text, *caret);
        let pasted: Vec<char> = self.register.repeat(count).chars().collect();
        let at = if before || text.is_empty() { *caret } else { *caret + 1 };
        let at_clamped = at.min(text.len());
        text.splice(at_clamped..at_clamped, pasted.iter().copied());
        *caret = at + pasted.len() - 1;
        vec![Effect::Pasted(self.register.clone())]
    }

    fn undo(&mut self, text: &mut Vec<char>, caret: &mut usize) -> Vec<Effect> {
        let Some(last) = self.undo_stack.pop() else {
            return vec![Effect::Message("already at oldest change".into())];
        };
        self.redo_stack.push(Snapshot { text: text.clone(), caret: *caret });
        *text = last.text;
        *caret = self.clamped(last.caret, text);
        vec![Effect::Message("undone".into())]
    }

    fn redo(&mut self, text: &mut Vec<char>, caret: &mut usize) -> Vec<Effect> {
        let Some(next) = self.redo_stack.pop() else {
            return vec![Effect::Message("already at newest change".into())];
        };
        self.undo_stack.push(Snapshot { text: text.clone(), caret: *caret });
        *text = next.text;
        *caret = self.clamped(next.caret, text);
        vec![Effect::Message("redone".into())]
    }

    fn motion(&self, key: char, n: usize, text: &[char], caret: usize, op: Option<char>) -> Option<Motion> {
        let last = text.len().saturating_sub(1) as isize;
        let c = caret as isize;
        let n_i = n as isize;
        match key {
            'h' => Some(Motion { end: (c - n_i).max(0), inclusive: false }),
            'l' => Some(Motion { end: (c + n_i).min(if op.is_none() { last } else { text.len() as isize }), inclusive: false }),
            '0' => Some(Motion { end: 0, inclusive: false }),
            '^' => Some(Motion { end: first_non_blank(text) as isize, inclusive: false }),
            '$' => Some(Motion { end: last, inclusive: true }),
            'w' | 'W' => {
                let big = key == 'W';
                if op == Some('c') && caret < text.len() && !is_blank(text[caret]) {
                    let mut end = c;
                    for step in 0..n {
                        end = word_end(if step == 0 { c - 1 } else { end }, text, big);
                    }
                    return Some(Motion { end, inclusive: true });
                }
                let mut end = caret;
                for _ in 0..n {
                    end = next_word_start(end, text, big);
                }
                let end = end as isize;
                Some(Motion { end: if op.is_none() { end.min(last) } else { end }, inclusive: false })
            }
            'b' | 'B' => {
                let mut end = caret;
                for _ in 0..n {
                    end = previous_word_start(end, text, key == 'B');
                }
                Some(Motion { end: end as isize, inclusive: false })
            }
            'e' | 'E' => {
                let mut end = c;
                for _ in 0..n {
                    end = word_end(end, text, key == 'E');
                }
                Some(Motion { end, inclusive: true })
            }
            ';' | ',' => {
                let (mut kind, target) = self.last_find?;
                if key == ',' {
                    kind = if kind.is_uppercase() { kind.to_ascii_lowercase() } else { kind.to_ascii_uppercase() };
                }
                Self::find(kind, target, n, text, caret)
            }
            _ => None,
        }
    }

    /// `f x` and its kin. `t` and `T` stop one short.
    fn find(kind: char, target: char, n: usize, text: &[char], caret: usize) -> Option<Motion> {
        let forward = kind == 'f' || kind == 't';
        let step: isize = if forward { 1 } else { -1 };
        let mut position = caret as isize;
        for _ in 0..n {
            let mut next = position + step;
            while next >= 0 && (next as usize) < text.len() && text[next as usize] != target {
                next += step;
            }
            if next < 0 || next as usize >= text.len() {
                return None;
            }
            position = next;
        }
        if kind == 't' {
            position -= 1;
        } else if kind == 'T' {
            position += 1;
        }
        Some(Motion { end: position, inclusive: forward })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Harness {
        editor: ViLineEditor,
        text: Vec<char>,
        caret: usize,
        effects: Vec<Vec<Effect>>,
    }

    impl Harness {
        fn new(line: &str, caret: usize) -> Harness {
            let mut editor = ViLineEditor::default();
            let text: Vec<char> = line.chars().collect();
            let mut position = caret;
            editor.escape(&text, &mut position);
            Harness { editor, text, caret, effects: vec![] }
        }
        fn keys(&mut self, keys: &str) {
            for key in keys.chars() {
                let e = if key == '\u{1b}' {
                    self.editor.escape(&self.text, &mut self.caret)
                } else {
                    self.editor.normal(key, &mut self.text, &mut self.caret)
                };
                self.effects.push(e);
            }
        }
        fn line(&self) -> String {
            self.text.iter().collect()
        }
        fn last(&self) -> Vec<Effect> {
            self.effects.last().cloned().unwrap_or_default()
        }
    }

    fn say(s: &str) -> Vec<Effect> {
        vec![Effect::Say(s.into())]
    }
    fn msg(s: &str) -> Vec<Effect> {
        vec![Effect::Message(s.into())]
    }

    #[test]
    fn escape_and_character_motions() {
        let mut e = ViLineEditor::default();
        let mut caret = 5;
        assert_eq!(e.escape(&"hello".chars().collect::<Vec<_>>(), &mut caret), msg("Normal mode"));
        assert_eq!(caret, 4);

        let mut h = Harness::new("ls -l", 0);
        h.keys("l");
        assert_eq!((h.caret, h.last()), (1, say("s")));
        h.keys("l");
        assert_eq!(h.last(), say(" "));
        h.keys("l");
        assert_eq!(h.last(), say("-"));
        h.keys("$");
        assert_eq!(h.caret, 4);
        h.keys("l");
        assert_eq!(h.last(), msg("end of line"));
        h.keys("0");
        assert_eq!(h.caret, 0);
        h.keys("h");
        assert_eq!(h.last(), msg("start of line"));
    }

    #[test]
    fn words() {
        let mut h = Harness::new("git commit -m fix", 0);
        h.keys("w");
        assert_eq!((h.caret, h.last()), (4, say("commit")));
        h.keys("w");
        assert_eq!((h.caret, h.last()), (11, say("-")));
        h.keys("w");
        assert_eq!((h.caret, h.last()), (12, say("m")));
        h.keys("b");
        assert_eq!(h.caret, 11);
        h.keys("e");
        assert_eq!(h.caret, 12);

        let mut h = Harness::new("ls -la /tmp/x", 0);
        h.keys("W");
        assert_eq!(h.last(), say("-la"));
        h.keys("E");
        assert_eq!(h.caret, 5);
        h.keys("W");
        assert_eq!(h.last(), say("/tmp/x"));
        h.keys("B");
        assert_eq!(h.caret, 3);
        h.keys("$");
        h.keys("b");
        assert_eq!(h.caret, 11);
    }

    #[test]
    fn deletes_changes_finds() {
        let mut h = Harness::new("one two three four", 0);
        h.keys("2w");
        assert_eq!(h.caret, 8);
        h.keys("0");
        h.keys("dw");
        assert_eq!(h.line(), "two three four");
        assert_eq!(h.last(), vec![Effect::Deleted("one ".into())]);
        h.keys("2dw");
        assert_eq!(h.line(), "four");

        let mut h = Harness::new("abc def", 1);
        h.keys("x");
        assert_eq!(h.line(), "ac def");
        h.keys("3x");
        assert_eq!(h.line(), "aef");
        h.keys("dd");
        assert_eq!(h.line(), "");
        assert_eq!(h.editor.register, "aef");
        h.keys("x");
        assert_eq!(h.last(), msg("empty"));

        let mut h = Harness::new("echo hello world", 5);
        h.keys("D");
        assert_eq!((h.line().as_str(), h.caret), ("echo ", 4));
        h.keys("d0");
        assert_eq!(h.line(), " ");
        let mut g = Harness::new("echo hello world", 5);
        g.keys("d$");
        assert_eq!(g.line(), "echo ");

        let mut h = Harness::new("echo hello world", 5);
        h.keys("cw");
        assert_eq!(h.line(), "echo  world");
        assert_eq!(h.editor.mode, ViMode::Insert);
        assert_eq!(h.last(), vec![Effect::Deleted("hello".into()), Effect::Message("Insert mode".into())]);
        assert_eq!(h.caret, 5);

        let mut h = Harness::new("a=b;c=d", 0);
        h.keys("f;");
        assert_eq!((h.caret, h.last()), (3, say(";")));
        h.keys("0");
        h.keys("t;");
        assert_eq!(h.caret, 2);
        h.keys("0");
        h.keys("fz");
        assert_eq!(h.last(), msg("not found"));
        h.keys("$");
        h.keys("F=");
        assert_eq!(h.caret, 5);
        h.keys("0");
        h.keys("df;");
        assert_eq!(h.line(), "c=d");

        let mut h = Harness::new("a,b,c,d", 0);
        h.keys("f,");
        assert_eq!(h.caret, 1);
        h.keys(";");
        assert_eq!(h.caret, 3);
        h.keys(",");
        assert_eq!(h.caret, 1);
    }

    #[test]
    fn replace_case_yank_put_insert_undo() {
        let mut h = Harness::new("abc", 0);
        h.keys("rx");
        assert_eq!(h.line(), "xbc");
        h.keys("~");
        assert_eq!((h.line().as_str(), h.caret), ("Xbc", 1));
        h.keys("2~");
        assert_eq!(h.line(), "XBC");

        let mut h = Harness::new("one two", 0);
        h.keys("yw");
        assert_eq!(h.last(), vec![Effect::Yanked("one ".into())]);
        h.keys("$");
        h.keys("p");
        assert_eq!(h.line(), "one twoone ");
        h.keys("0");
        h.keys("P");
        assert_eq!((h.line().as_str(), h.caret), ("one one twoone ", 3));

        let mut h = Harness::new("abc", 1);
        h.keys("a");
        assert_eq!((h.caret, h.editor.mode), (2, ViMode::Insert));
        let mut g = Harness::new("  abc", 4);
        g.keys("I");
        assert_eq!(g.caret, 2);
        let mut i = Harness::new("abc", 0);
        i.keys("A");
        assert_eq!(i.caret, 3);

        let mut h = Harness::new("one two", 0);
        h.keys("dw");
        h.keys("x");
        assert_eq!(h.line(), "wo");
        h.keys("u");
        assert_eq!((h.line().as_str(), h.last()), ("two", msg("undone")));
        h.keys("u");
        assert_eq!(h.line(), "one two");
        h.keys("u");
        assert_eq!(h.last(), msg("already at oldest change"));
        h.keys("\u{12}");
        assert_eq!(h.line(), "two");
    }

    #[test]
    fn misc() {
        let mut e = ViLineEditor::default();
        let mut text: Vec<char> = vec![];
        e.note_insert_edit(&text, 0);
        text = "ls".chars().collect();
        e.note_insert_edit(&text, 2);
        let mut caret = 2;
        e.escape(&text, &mut caret);
        e.normal('u', &mut text, &mut caret);
        assert!(text.is_empty());

        let mut h = Harness::new("x", 0);
        h.keys("k");
        assert_eq!(h.last(), vec![Effect::History { older: true }]);
        h.keys("q");
        assert_eq!(h.last(), vec![Effect::Invalid]);

        let mut h = Harness::new("abc def", 0);
        h.keys("d\u{1b}w");
        assert_eq!((h.line().as_str(), h.caret), ("abc def", 4));

        let mut h = Harness::new("abc", 2);
        h.keys("x");
        assert_eq!((h.line().as_str(), h.caret), ("ab", 1));
        h.keys("$");
        h.keys("l");
        assert_eq!(h.caret, 1);
    }
}
