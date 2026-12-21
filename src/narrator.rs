//! What to say about a full-screen program, from where its cursor is. A straight port of the
//! Mac's ScreenNarrator, SymbolSpeller and ScreenText.

use std::collections::HashMap;
use std::sync::OnceLock;

/// Trims what Swift's `.whitespaces` trims: blanks and tabs, not line breaks.
pub fn trim_ws(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() && c != '\n' && c != '\r')
}

fn is_blank_line(s: &str) -> bool {
    trim_ws(s).is_empty()
}

/// One read of the alternate screen, with the cursor.
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenFrame {
    /// One string per screen row. A row that a following row wraps onto keeps its trailing
    /// spaces, because there they are real characters; every other row is right-trimmed.
    pub rows: Vec<String>,
    /// `wrapped[i]` is true when row `i` is the continuation of row `i - 1`.
    pub wrapped: Vec<bool>,
    pub cursor_row: usize,
    /// The cursor's position in its row's text, in characters.
    pub cursor_col: usize,
    pub cursor_visible: bool,
    pub cols: usize,
}

#[cfg_attr(not(test), allow(dead_code))]
impl ScreenFrame {
    pub fn new(rows: Vec<String>, cursor_row: usize, cursor_col: usize) -> ScreenFrame {
        let wrapped = vec![false; rows.len()];
        ScreenFrame { rows, wrapped, cursor_row, cursor_col, cursor_visible: true, cols: 160 }
    }

    pub fn with_cols(mut self, cols: usize) -> ScreenFrame {
        self.cols = cols;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Normal,
    Insert,
    Replace,
    Visual,
    Terminal,
}

impl Mode {
    pub fn spoken(self) -> &'static str {
        match self {
            Mode::Normal => "Normal mode",
            Mode::Insert => "Insert mode",
            Mode::Replace => "Replace mode",
            Mode::Visual => "Visual mode",
            Mode::Terminal => "Terminal mode",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Everything,
    ModesAndMessages,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Indentation {
    Off,
    Tones,
    Spoken,
}

#[derive(Clone, Debug)]
struct CommandLine {
    kind: char,
    text: Vec<char>,
    offset: usize,
}

/// The line the cursor is on, as the program drew it: wrapped rows joined, and a line-number
/// gutter (`set number`) left off.
#[derive(Clone, Debug, PartialEq)]
pub struct LogicalLine {
    pub start: usize,
    pub text: String,
    /// The cursor's position in `text`, in characters.
    pub offset: usize,
}

pub struct Reading {
    pub line: String,
    pub word: String,
    pub character: String,
    pub tone: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct ScreenNarrator {
    pub scope: Scope,
    /// Say each symbol by name in a word or line. A single character always is.
    pub speaks_symbols: bool,
    pub indentation: Indentation,
    /// A run of this many identical symbols, or more, is said as a count. 0 is off.
    pub repeat_threshold: usize,
    /// Set by the caller when the last key sent to the program was a word motion (w, b, e,
    /// W, B, E). Used up by the next move.
    pub word_motion: bool,
    /// The indentation to sound a tone for after the last `narrate`, in columns.
    pub last_tone: Option<usize>,
    last_indent: usize,
    command: Option<CommandLine>,
    pub mode: Mode,
    mode_known: bool,
    previous: Option<ScreenFrame>,
    hidden_frames: usize,
    pager: bool,
}

impl Default for ScreenNarrator {
    fn default() -> Self {
        ScreenNarrator {
            scope: Scope::Everything,
            speaks_symbols: true,
            indentation: Indentation::Spoken,
            repeat_threshold: 4,
            word_motion: false,
            last_tone: None,
            last_indent: 0,
            command: None,
            mode: Mode::Normal,
            mode_known: false,
            previous: None,
            hidden_frames: 0,
            pager: false,
        }
    }
}

pub const OUTPUT_LIMIT: usize = 10;

fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

fn string(c: &[char]) -> String {
    c.iter().collect()
}

impl ScreenNarrator {
    pub fn reset(&mut self) {
        *self = ScreenNarrator::default();
    }

    /// What to say about this frame. None when the narrator has nothing to go on -- the
    /// cursor is hidden, or the screen changed in a way a cursor does not explain -- and the
    /// caller then speaks the changed rows.
    pub fn narrate(&mut self, frame: &ScreenFrame) -> Option<Vec<String>> {
        self.last_tone = None;
        if frame.rows.is_empty() || frame.cursor_row >= frame.rows.len() {
            return None;
        }
        let last = frame.rows.len() - 1;

        if !frame.cursor_visible {
            self.hidden_frames += 1;
            return if self.previous.is_some() && self.hidden_frames < 3 { Some(vec![]) } else { None };
        }
        self.hidden_frames = 0;
        let before = match self.previous.replace(frame.clone()) {
            Some(before) if before.rows.len() == frame.rows.len() => before,
            _ => return Some(vec![]),
        };

        let mut spoken: Vec<String> = Vec::new();

        let last_row = &frame.rows[last];
        if let Some(marked) = Self::mode_in(last_row) {
            self.mode_known = true;
            if marked != self.mode {
                self.mode = marked;
                spoken.push(marked.spoken().to_string());
            }
        } else if self.mode_known && self.mode != Mode::Normal && Self::message(last_row, frame.cols).is_empty() {
            self.mode = Mode::Normal;
            spoken.push(Mode::Normal.spoken().to_string());
        }

        let cursor_moved = before.cursor_row != frame.cursor_row || before.cursor_col != frame.cursor_col;
        let word_hint = self.word_motion;
        if cursor_moved {
            self.word_motion = false;
        }

        if let Some(line) = self.pager_line(&before, frame) {
            self.command = None;
            self.pager = true;
            if self.scope == Scope::Everything {
                spoken.push(self.line_utterance(line));
            }
            return Some(spoken);
        }

        let output = if frame.cursor_row == last && Self::is_command_line(last_row) {
            None
        } else {
            Self::new_output(&before, frame)
        };

        if self.mode == Mode::Normal && Self::mode_in(last_row).is_none() {
            let changed = before.rows.iter().zip(&frame.rows).filter(|(a, b)| a != b).count();
            if changed * 2 > frame.rows.len() {
                self.mode_known = false;
            }
        }

        if output.is_none() && !cursor_moved && before.rows[frame.cursor_row] == frame.rows[frame.cursor_row] {
            let mut changed = 0;
            for row in 0..last {
                if row != frame.cursor_row && before.rows[row] != frame.rows[row] {
                    changed += 1;
                }
            }
            if changed >= 2 {
                return None;
            }
        }

        if frame.cursor_row == last && Self::is_command_line(last_row) {
            let row_chars = chars(last_row);
            let mut text: Vec<char> = row_chars[1..].to_vec();
            let offset = frame.cursor_col.saturating_sub(1);
            while text.len() < offset {
                text.push(' ');
            }
            match &self.command {
                Some(was) if was.kind == row_chars[0] => {
                    if self.scope == Scope::Everything {
                        let was = was.clone();
                        spoken.extend(self.command_edit(&was, &text, offset));
                    }
                }
                _ => spoken.push(Self::command_kind(row_chars[0]).to_string()),
            }
            self.command = Some(CommandLine { kind: row_chars[0], text, offset });
            return Some(spoken);
        }
        self.command = None;

        if frame.cursor_row != last {
            let now = Self::message(last_row, frame.cols);
            if now != Self::message(&before.rows[last], before.cols) && !now.is_empty() && Self::mode_in(last_row).is_none() {
                spoken.push(self.phrase(&now));
            }
        }

        if let Some((rows, _)) = &output {
            let shown = rows.len().min(OUTPUT_LIMIT);
            for row in &rows[..shown] {
                spoken.push(self.phrase(row));
            }
            if rows.len() > shown {
                spoken.push(format!("and {} more lines", rows.len() - shown));
            }
        }

        if self.scope == Scope::ModesAndMessages {
            return Some(spoken);
        }

        if let Some((_, true)) = &output {
            let line = Self::logical_line(frame).text;
            spoken.push(self.line_utterance(&line));
            return Some(spoken);
        }

        let was = Self::logical_line(&before);
        let now = Self::logical_line(frame);
        let same_line = was.start == now.start && was.text == now.text;
        let old_chars = chars(&was.text);
        let new_chars = chars(&now.text);

        if same_line {
            let delta = now.offset.abs_diff(was.offset);
            if delta == 1 && !word_hint {
                spoken.push(Self::character(now.offset, &new_chars));
            } else if delta >= 1 {
                spoken.push(self.phrase(&Self::word(now.offset, &new_chars)));
            }
        } else if was.start == now.start {
            let mode = if self.mode_known { Some(self.mode) } else { None };
            if Self::typed_silently(&old_chars, was.offset, &new_chars, now.offset, mode) {
                // Key echo's to say.
            } else if Self::edited_at_cursor(&old_chars, &new_chars, now.offset)
                && !before.rows.contains(&frame.rows[frame.cursor_row])
            {
                if old_chars.len().abs_diff(new_chars.len()) == 1 || old_chars.len() == new_chars.len() {
                    spoken.push(Self::character(now.offset, &new_chars));
                } else {
                    spoken.push(self.phrase(&Self::word(now.offset, &new_chars)));
                }
            } else {
                spoken.push(self.line_utterance(&now.text));
            }
        } else {
            spoken.push(self.line_utterance(&now.text));
        }
        Some(spoken)
    }

    /// less leaves the cursor on a colon while the page scrolls behind it.
    /// Speak the newly revealed edge, or the top of a new page. A colon on
    /// an unchanged screen is still an editor command.
    fn pager_line<'a>(&mut self, before: &ScreenFrame, frame: &'a ScreenFrame) -> Option<&'a str> {
        let last = frame.rows.len() - 1;
        if last < 3 || before.cursor_row != last || frame.cursor_row != last || trim_ws(&frame.rows[last]) != ":" {
            self.pager = false;
            return None;
        }
        let old = &before.rows[..last];
        let new = &frame.rows[..last];
        if old == new {
            return None;
        }
        for shift in 1..=last / 2 {
            if old[shift..] == new[..last - shift] {
                return Some(&new[last - 1]);
            }
            if new[shift..] == old[..last - shift] {
                return Some(&new[0]);
            }
        }
        // A colon by itself can also be an editor or a shell. Only infer
        // a page jump after seeing a scroll or the initial filename prompt.
        let previous = trim_ws(&before.rows[last]);
        let from_title = !previous.is_empty() && !Self::is_command_line(previous);
        let changed = old.iter().zip(new).filter(|(a, b)| a != b).count();
        ((self.pager || from_title) && changed * 2 > last).then_some(new[0].as_str())
    }

    /// The rows of output that arrived between two frames of a screen that works like a
    /// terminal, and whether a line was committed to get there.
    pub fn new_output(before: &ScreenFrame, frame: &ScreenFrame) -> Option<(Vec<String>, bool)> {
        let count = frame.rows.len();
        if count != before.rows.len() || frame.cursor_row == 0 || frame.cursor_row >= count {
            return None;
        }
        let below_end = (frame.cursor_row + 1).max(count - 1);
        for row in (frame.cursor_row + 1)..below_end {
            if !is_blank_line(&frame.rows[row]) {
                return None;
            }
        }
        fn blank(row: &str) -> bool {
            let trimmed = trim_ws(row);
            trimmed.is_empty() || trimmed == "~" || trimmed == "@"
        }
        let (mut best_shift, mut best_matches) = (0usize, 0usize);
        for shift in 0..count {
            let mut matches = 0;
            for index in 0..(count - shift).min(frame.cursor_row) {
                if !blank(&frame.rows[index]) && frame.rows[index] == before.rows[index + shift] {
                    matches += 1;
                }
            }
            if matches > best_matches {
                best_matches = matches;
                best_shift = shift;
            }
        }
        if best_matches == 0 {
            return None;
        }
        let overlap = (before.cursor_row as isize - best_shift as isize)
            .min(frame.cursor_row as isize)
            .min(count as isize - best_shift as isize)
            .max(0) as usize;
        let (mut expected, mut lined) = (0, 0);
        for index in 0..overlap {
            if !blank(&frame.rows[index]) || !blank(&before.rows[index + best_shift]) {
                expected += 1;
                if frame.rows[index] == before.rows[index + best_shift] {
                    lined += 1;
                }
            }
        }
        if lined * 4 < expected * 3 {
            return None;
        }
        let mut rows = Vec::new();
        for index in 0..frame.cursor_row {
            if blank(&frame.rows[index]) {
                continue;
            }
            let was = if index + best_shift < count { before.rows[index + best_shift].as_str() } else { "" };
            if was != frame.rows[index] {
                rows.push(trim_ws(&frame.rows[index]).to_string());
            }
        }
        let committed = best_shift > 0 || frame.cursor_row > before.cursor_row;
        if !committed && rows.is_empty() {
            return None;
        }
        Some((rows, committed))
    }

    /// `text` as it is spoken: symbols by name, long runs of one symbol as a count.
    pub fn phrase(&self, text: &str) -> String {
        symbols_spoken(text, self.speaks_symbols, self.repeat_threshold)
    }

    /// A whole line, with its indentation made known when it differs from the last line read.
    pub fn line_utterance(&mut self, text: &str) -> String {
        if is_blank_line(text) {
            return "blank".to_string();
        }
        let indent = text.chars().take_while(|&c| c == ' ').count();
        let mut prefix = String::new();
        match self.indentation {
            Indentation::Spoken => {
                if indent != self.last_indent {
                    prefix = if indent == 0 { "no indent, ".to_string() } else { format!("indent {indent}, ") };
                }
            }
            Indentation::Tones => {
                if indent > 0 {
                    self.last_tone = Some(indent);
                }
            }
            Indentation::Off => {}
        }
        self.last_indent = indent;
        let body: String = text.chars().skip_while(|&c| c == ' ').collect();
        prefix + &self.phrase(&body)
    }

    pub fn command_kind(prefix: char) -> &'static str {
        match prefix {
            '/' => "Search forward",
            '?' => "Search backward",
            _ => "Command",
        }
    }

    fn command_edit(&self, was: &CommandLine, text: &[char], offset: usize) -> Vec<String> {
        let old = &was.text;
        if old.as_slice() == text {
            let delta = offset.abs_diff(was.offset);
            if delta == 1 {
                return vec![Self::character(offset, text)];
            }
            if delta > 1 {
                return vec![self.phrase(&Self::word(offset, text))];
            }
            return vec![];
        }
        if old.len() > text.len() && offset <= was.offset {
            let removed = old.len() - text.len();
            let from = if offset < was.offset { offset } else { was.offset };
            let to = from + removed;
            let split = from.min(text.len());
            if to <= old.len() && old[..from] == text[..split] && old[to..] == text[split..] {
                let gone = &old[from..to];
                return vec![if gone.len() == 1 { Self::character(0, gone) } else { self.phrase(&string(gone)) }];
            }
        }
        if Self::typed_silently(old, was.offset, text, offset, Some(Mode::Insert)) {
            return vec![];
        }
        let whole = string(text);
        vec![if is_blank_line(&whole) { "blank".to_string() } else { self.phrase(&whole) }]
    }

    /// The line, word and character at the cursor of a frame, said the way the narrator
    /// would, for the commands that read them again on request.
    pub fn reading(&self, frame: &ScreenFrame) -> Reading {
        let mut copy = self.clone();
        copy.last_indent = 0;
        if frame.cursor_row >= frame.rows.len() {
            return Reading { line: "blank".into(), word: "blank".into(), character: "blank".into(), tone: None };
        }
        let last_row = &frame.rows[frame.rows.len() - 1];
        let (text, offset, line);
        if frame.cursor_row == frame.rows.len() - 1 && Self::is_command_line(last_row) {
            let row_chars = chars(last_row);
            text = row_chars[1..].to_vec();
            offset = frame.cursor_col.saturating_sub(1);
            let kind = Self::command_kind(row_chars[0]);
            line = if text.is_empty() { kind.to_string() } else { copy.phrase(&format!("{kind}, {}", string(&text))) };
        } else {
            let logical = Self::logical_line(frame);
            text = chars(&logical.text);
            offset = logical.offset;
            line = copy.line_utterance(&logical.text);
        }
        Reading {
            line,
            word: copy.phrase(&Self::word(offset, &text)),
            character: Self::character(offset, &text),
            tone: copy.last_tone,
        }
    }

    pub fn logical_line(frame: &ScreenFrame) -> LogicalLine {
        let mut start = frame.cursor_row;
        while start > 0 && frame.wrapped[start] {
            start -= 1;
        }
        let mut end = frame.cursor_row;
        while end + 1 < frame.rows.len().saturating_sub(1) && frame.wrapped[end + 1] {
            end += 1;
        }
        let edit = frame.rows.last().is_some_and(|row| Self::edit_status(row));
        let gutter = if edit { 0 } else { Self::gutter_width(frame) };
        let mut text: Vec<char> = Vec::new();
        let mut offset = 0;
        for row in start..=end {
            let raw = &frame.rows[row];
            let mut body = raw.as_str();
            if edit {
                // Windows Edit draws the number, separator and scrollbar in
                // the terminal itself. Preserve indentation after the separator.
                if let Some((number, content)) = raw.split_once(" │ ") {
                    if number.trim().bytes().all(|b| b.is_ascii_digit()) {
                        body = content;
                    }
                }
            }
            let skipped = if edit { raw[..raw.len() - body.len()].chars().count() } else { gutter };
            if edit && raw.chars().count() == frame.cols {
                body = body.strip_suffix('█').unwrap_or(body);
            }
            if row == frame.cursor_row {
                offset = text.len() + frame.cursor_col.saturating_sub(skipped);
            }
            text.extend(body.chars().skip(gutter));
        }
        while text.last() == Some(&' ') && text.len() > offset {
            text.pop();
        }
        LogicalLine { start, text: string(&text), offset }
    }

    /// Width of the number column, or 0.
    pub fn gutter_width(frame: &ScreenFrame) -> usize {
        let mut widths = Vec::new();
        let mut texted = 0;
        let rows = &frame.rows[..frame.rows.len().saturating_sub(1)];
        for row in rows {
            let trimmed = trim_ws(row);
            if trimmed.is_empty() || trimmed == "~" || trimmed == "@" {
                continue;
            }
            texted += 1;
            // Only spaces and ASCII digits can belong to the gutter.
            let c = row.as_bytes();
            let mut index = 0;
            while index < c.len() && c[index] == b' ' {
                index += 1;
            }
            let digits = index;
            while index < c.len() && c[index].is_ascii_digit() {
                index += 1;
            }
            if !(index > digits && index >= 3 && index < c.len() && c[index] == b' ') {
                continue;
            }
            widths.push(index + 1);
        }
        match widths.first() {
            Some(&width) if widths.len() >= 2 && widths.len() * 10 >= texted * 6 && widths.iter().all(|&w| w == width) => width,
            _ => 0,
        }
    }

    pub fn mode_in(row: &str) -> Option<Mode> {
        if row.contains("-- INSERT --") || row.contains("-- (insert)") {
            return Some(Mode::Insert);
        }
        if row.contains("-- REPLACE --") || row.contains("-- VREPLACE --") {
            return Some(Mode::Replace);
        }
        if row.contains("-- VISUAL") || row.contains("-- SELECT") {
            return Some(Mode::Visual);
        }
        if row.contains("-- TERMINAL --") {
            return Some(Mode::Terminal);
        }
        None
    }

    pub fn is_command_line(row: &str) -> bool {
        matches!(row.chars().next(), Some(':') | Some('/') | Some('?'))
    }

    /// Windows Edit's status bar includes the row and column on every move.
    /// Match its format, independent of the language of the indentation label.
    fn edit_status(row: &str) -> bool {
        let mut fields = row.split_whitespace();
        matches!(fields.next(), Some("[LF]" | "[CRLF]" | "[CR]"))
            && fields.next().is_some_and(|s| s.starts_with('[') && s.ends_with(']'))
            && fields.any(|s| s.split_once(':').is_some_and(|(r, c)| r.parse::<usize>().is_ok() && c.parse::<usize>().is_ok()))
    }

    /// The left-aligned part of the last row.
    pub fn message(row: &str, cols: usize) -> String {
        if Self::edit_status(row) {
            return String::new();
        }
        let c = chars(row);
        let cut = cols.saturating_sub(30);
        if c.len() > cut && (cut == 0 || c[cut - 1] == ' ') {
            return trim_ws(&string(&c[..cut])).to_string();
        }
        trim_ws(row).to_string()
    }

    pub fn typed_silently(old: &[char], old_offset: usize, new: &[char], new_offset: usize, mode: Option<Mode>) -> bool {
        let typing = matches!(mode, Some(Mode::Insert) | Some(Mode::Replace));
        if new_offset > old_offset {
            let n = new_offset - old_offset;
            if !(typing || (mode.is_none() && n == 1)) || old_offset > old.len() {
                return false;
            }
            if new_offset <= new.len() && new[..old_offset.min(new.len())] == old[..old_offset] && old_offset <= new.len() {
                return true;
            }
            if new.len() == old.len() + n
                && old_offset <= new.len()
                && new[..old_offset] == old[..old_offset]
                && new[old_offset + n..] == old[old_offset..]
            {
                return true;
            }
            if new.len() == old.len()
                && new_offset <= new.len()
                && old_offset <= new.len()
                && new[..old_offset] == old[..old_offset]
                && new[new_offset..] == old[new_offset.min(old.len())..]
            {
                return true;
            }
        } else if new_offset < old_offset {
            let n = old_offset - new_offset;
            if !typing || new.len() + n != old.len() || old_offset > old.len() {
                return false;
            }
            if new[..new_offset] == old[..new_offset] && new[new_offset..] == old[old_offset..] {
                return true;
            }
        }
        false
    }

    /// An edit that starts at the cursor and leaves the rest of the line alone: x, dw, r.
    pub fn edited_at_cursor(old: &[char], new: &[char], offset: usize) -> bool {
        let shortest = old.len().min(new.len());
        let mut prefix = 0;
        while prefix < shortest && old[prefix] == new[prefix] {
            prefix += 1;
        }
        let mut suffix = 0;
        while suffix < shortest - prefix && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix] {
            suffix += 1;
        }
        prefix >= offset && prefix + suffix + 1 >= shortest && old.len().max(new.len()) > 2
    }

    pub fn character(offset: usize, c: &[char]) -> String {
        if offset >= c.len() || c[offset] == ' ' {
            return "space".to_string();
        }
        symbol_name(c[offset]).map(str::to_string).unwrap_or_else(|| c[offset].to_string())
    }

    /// The word the cursor is on, the way vim's `w` sees it.
    pub fn word(offset: usize, c: &[char]) -> String {
        #[derive(PartialEq)]
        enum Kind {
            Word,
            Space,
            Punctuation,
        }
        fn kind(c: char) -> Kind {
            if c == ' ' || c == '\t' {
                Kind::Space
            } else if c.is_alphanumeric() || c == '_' {
                Kind::Word
            } else {
                Kind::Punctuation
            }
        }
        if offset >= c.len() || kind(c[offset]) == Kind::Space {
            return "space".to_string();
        }
        let k = kind(c[offset]);
        let (mut start, mut end) = (offset, offset);
        while start > 0 && kind(c[start - 1]) == k {
            start -= 1;
        }
        while end + 1 < c.len() && kind(c[end + 1]) == k {
            end += 1;
        }
        string(&c[start..=end])
    }
}

fn names() -> &'static HashMap<char, &'static str> {
    static NAMES: OnceLock<HashMap<char, &'static str>> = OnceLock::new();
    NAMES.get_or_init(|| {
        [
            ('!', "bang"), ('"', "quote"), ('#', "hash"), ('$', "dollar"), ('%', "percent"),
            ('&', "ampersand"), ('\'', "apostrophe"), ('(', "open paren"), (')', "close paren"),
            ('*', "star"), ('+', "plus"), (',', "comma"), ('-', "dash"), ('.', "dot"),
            ('/', "slash"), (':', "colon"), (';', "semicolon"), ('<', "less than"),
            ('=', "equals"), ('>', "greater than"), ('?', "question mark"), ('@', "at"),
            ('[', "open bracket"), ('\\', "backslash"), (']', "close bracket"), ('^', "caret"),
            ('_', "underscore"), ('`', "backtick"), ('{', "open brace"), ('|', "pipe"),
            ('}', "close brace"), ('~', "tilde"), ('\t', "tab"),
            ('\u{2018}', "left quote"), ('\u{2019}', "right quote"),
            ('\u{201C}', "left double quote"), ('\u{201D}', "right double quote"),
            ('\u{2013}', "en dash"), ('\u{2014}', "em dash"), ('\u{2026}', "ellipsis"),
            ('\u{2192}', "right arrow"), ('\u{2190}', "left arrow"), ('\u{00A3}', "pound"),
            ('\u{20AC}', "euro"), ('\u{00B0}', "degrees"), ('\u{2022}', "bullet"),
        ]
        .into_iter()
        .collect()
    })
}

/// The spoken name of a symbol, or None for a letter, a digit or a blank.
pub fn symbol_name(c: char) -> Option<&'static str> {
    names().get(&c).copied()
}

/// `text` with every symbol named.
pub fn symbols_spoken_all(text: &str) -> String {
    symbols_spoken(text, true, 0)
}

/// `names` says each symbol by name; `repeat_threshold`, when above 0, says a run of that
/// many identical symbols or more as a count and one name.
pub fn symbols_spoken(text: &str, use_names: bool, repeat_threshold: usize) -> String {
    if !use_names && repeat_threshold == 0 {
        return text.to_string();
    }
    let c = chars(text);
    let mut out = String::new();
    let mut index = 0;
    while index < c.len() {
        let ch = c[index];
        let mut end = index;
        while end + 1 < c.len() && c[end + 1] == ch {
            end += 1;
        }
        let run = end - index + 1;
        let is_symbol = !(ch.is_alphanumeric() || ch.is_whitespace());
        if is_symbol && repeat_threshold > 0 && run >= repeat_threshold {
            let name = if use_names { symbol_name(ch).map(str::to_string).unwrap_or(ch.to_string()) } else { ch.to_string() };
            out.push_str(&format!(" {run} {name} "));
        } else {
            for _ in 0..run {
                match symbol_name(ch) {
                    Some(name) if use_names && ch != '\t' => {
                        out.push(' ');
                        out.push_str(name);
                        out.push(' ');
                    }
                    _ => out.push(ch),
                }
            }
        }
        index = end + 1;
    }
    // Runs of blanks collapse to one, and the ends are trimmed.
    let mut collapsed = String::with_capacity(out.len());
    let mut spaces = 0;
    for ch in out.chars() {
        if ch == ' ' {
            spaces += 1;
            continue;
        }
        if spaces > 0 {
            collapsed.push(' ');
        }
        spaces = 0;
        collapsed.push(ch);
    }
    if spaces == 1 {
        collapsed.push(' ');
    }
    trim_ws(&collapsed).to_string()
}

/// UTF-16 position in the rich edit control. Cursor-only moves need no
/// allocation or copy of the screen.
pub fn screen_cursor(rows: &[String], cursor_row: usize, cursor_col: usize) -> usize {
    let Some(row) = rows.get(cursor_row) else { return 0 };
    let before: usize = rows[..cursor_row].iter().map(|r| r.encode_utf16().count() + 1).sum();
    before + row.chars().take(cursor_col).map(char::len_utf16).sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: [&str; 4] = ["alpha beta gamma", "", "second line here", "third"];

    fn frame_with(rows: Option<Vec<&str>>, row: usize, col: usize, last: &str, visible: bool) -> ScreenFrame {
        let mut r: Vec<String> = rows.unwrap_or(TEXT.to_vec()).into_iter().map(String::from).collect();
        while r.len() < 5 {
            r.push("~".into());
        }
        r.push(last.into());
        let mut f = ScreenFrame::new(r, row, col);
        f.cursor_visible = visible;
        f
    }

    fn frame(row: usize, col: usize) -> ScreenFrame {
        frame_with(None, row, col, "", true)
    }

    fn narrate(frames: &[ScreenFrame]) -> Vec<Option<Vec<String>>> {
        let mut n = ScreenNarrator::default();
        frames.iter().map(|f| n.narrate(f)).collect()
    }

    fn s(v: &[&str]) -> Option<Vec<String>> {
        Some(v.iter().map(|x| x.to_string()).collect())
    }

    #[test]
    fn first_frame_is_silent() {
        assert_eq!(narrate(&[frame(0, 0)])[0], s(&[]));
    }

    #[test]
    fn character_word_line_moves() {
        assert_eq!(narrate(&[frame(0, 0), frame(0, 1)])[1], s(&["l"]));
        assert_eq!(narrate(&[frame(0, 0), frame(0, 6)])[1], s(&["beta"]));
        let out = narrate(&[frame(0, 0), frame(1, 0), frame(2, 0)]);
        assert_eq!(out[1], s(&["blank"]));
        assert_eq!(out[2], s(&["second line here"]));
        assert_eq!(narrate(&[frame(0, 3), frame(3, 0)])[1], s(&["third"]));
    }

    #[test]
    fn windows_edit_skips_position_gutter_and_scrollbar() {
        let edit = |row: usize, col: usize| {
            let rows = vec![
                format!("{:31}█", "  1 │ alpha"),
                format!("{:31}█", "  2 │     beta"),
                format!(" [LF]  [UTF-8]  [Espacios:4]  {}:{}", row + 1, col + 1),
            ];
            ScreenFrame::new(rows, row, col + 6).with_cols(32)
        };
        let out = narrate(&[edit(0, 0), edit(1, 0), edit(1, 4), edit(1, 5)]);
        assert_eq!(out[1], s(&["indent 4, beta"]));
        assert_eq!(out[2], s(&["beta"]));
        assert_eq!(out[3], s(&["e"]));
        assert_eq!(ScreenNarrator::default().reading(&edit(1, 4)).character, "b");
    }

    #[test]
    fn scrolling_less_speaks_the_revealed_line_and_page_jumps_speak_the_top() {
        let page = |top: usize, prompt: &str| {
            let mut rows: Vec<_> = (top..top + 5).map(|i| format!("Line {i}")).collect();
            rows.push(prompt.into());
            ScreenFrame::new(rows, 5, prompt.len())
        };
        let out = narrate(&[page(1, "sample.txt"), page(2, ":"), page(3, ":"), page(2, ":"), page(7, ":")]);
        assert_eq!(out[1], s(&["Line 6"]));
        assert_eq!(out[2], s(&["Line 7"]));
        assert_eq!(out[3], s(&["Line 2"]));
        assert_eq!(out[4], s(&["Line 7"]));
    }

    #[test]
    fn vim_leaving_insert_mode_with_the_ruler_still_visible() {
        let ruler = " ".repeat(140) + "3,6       Top";
        let frames = [
            frame(0, 0),
            frame_with(None, 0, 0, "-- INSERT --", true),
            frame_with(None, 0, 0, &ruler, true),
        ];
        assert_eq!(narrate(&frames)[2], s(&["Normal mode"]));
    }

    #[test]
    fn scroll_with_cursor_row_unchanged_reads_line() {
        let scrolled = vec!["other text", "more", "stuff here", "tail"];
        let out = narrate(&[frame(0, 0), frame_with(Some(scrolled), 0, 0, "", true)]);
        assert_eq!(out[1], s(&["other text"]));
    }

    #[test]
    fn typing_in_insert_mode_is_silent_and_mode_announced() {
        let mut typed = vec!["alphaX beta gamma"];
        typed.extend(&TEXT[1..]);
        let out = narrate(&[
            frame(0, 5),
            frame_with(None, 0, 5, "-- INSERT --", true),
            frame_with(Some(typed.clone()), 0, 6, "-- INSERT --", true),
            frame_with(Some(typed), 0, 5, "", true),
        ]);
        assert_eq!(out[1], s(&["Insert mode"]));
        assert_eq!(out[2], s(&[]));
        assert_eq!(out[3].as_ref().unwrap()[0], "Normal mode");
    }

    #[test]
    fn deletes() {
        let mut after = vec!["lpha beta gamma"];
        after.extend(&TEXT[1..]);
        assert_eq!(narrate(&[frame(0, 0), frame_with(Some(after), 0, 0, "", true)])[1], s(&["l"]));
        let after = vec!["", "second line here", "third"];
        assert_eq!(narrate(&[frame(0, 0), frame_with(Some(after), 0, 0, "", true)])[1], s(&["blank"]));
    }

    #[test]
    fn command_line_and_messages() {
        let out = narrate(&[frame(0, 0), frame_with(None, 5, 3, ":12", true), frame(2, 0)]);
        assert_eq!(out[1], s(&["Command"]));
        assert_eq!(out[2], s(&["second line here"]));
        let out = narrate(&[frame(0, 0), frame_with(None, 0, 0, "E486: Pattern not found: zzz", true)]);
        assert_eq!(out[1], s(&["E486 colon Pattern not found colon zzz"]));
        let a = frame_with(None, 0, 0, &(" ".repeat(140) + "1,1   All"), true);
        let b = frame_with(None, 0, 1, &(" ".repeat(140) + "1,2   All"), true);
        assert_eq!(narrate(&[a, b])[1], s(&["l"]));
    }

    #[test]
    fn fallbacks_to_row_diff() {
        let out = narrate(&[
            frame_with(None, 0, 0, "", false),
            frame_with(None, 0, 0, "", false),
            frame_with(None, 0, 0, "", false),
        ]);
        assert_eq!(out[2], None);
        let a = frame_with(Some(vec!["a", "b", "c", "d"]), 5, 1, ":", true);
        let b = frame_with(Some(vec!["e", "f", "g", "h"]), 5, 1, ":", true);
        assert_eq!(narrate(&[a, b])[1], None);
    }

    #[test]
    fn gutter_wrap_word_motion_wide() {
        let rows = vec!["  1 alpha", "  2 beta", "  3 gamma", "  4 delta", "  5 eps"];
        let out = narrate(&[frame_with(Some(rows.clone()), 0, 4, "", true), frame_with(Some(rows), 1, 4, "", true)]);
        assert_eq!(out[1], s(&["beta"]));

        let mut wide = ScreenFrame::new(
            ["abcdef ", "ghi", "next", "", "~", ""].iter().map(|x| x.to_string()).collect(),
            2,
            0,
        )
        .with_cols(7);
        wide.wrapped = vec![false, true, false, false, false, false];
        let mut n = ScreenNarrator::default();
        n.narrate(&wide);
        wide.cursor_row = 0;
        assert_eq!(n.narrate(&wide), s(&["abcdef ghi"]));

        let rows = vec!["open Xcode.app now"];
        let mut n = ScreenNarrator::default();
        n.narrate(&frame_with(Some(rows.clone()), 0, 10, "", true));
        n.word_motion = true;
        assert_eq!(n.narrate(&frame_with(Some(rows.clone()), 0, 11, "", true)), s(&["app"]));
        assert_eq!(n.narrate(&frame_with(Some(rows), 0, 12, "", true)), s(&["p"]));

        let rows = vec!["\u{1F600} alpha beta"];
        let out = narrate(&[frame_with(Some(rows.clone()), 0, 2, "", true), frame_with(Some(rows), 0, 8, "", true)]);
        assert_eq!(out[1], s(&["beta"]));
    }

    #[test]
    fn page_jump_is_not_output() {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let before = v(&["func a() {", "  one", "}", "func b() {", "  two", "}", "x = 1", ""]);
        let after = v(&["}", "let c = 3", "var d = 4", "print(c)", "while d > 0 {", "  d -= 1", "y = 2", ""]);
        let mut n = ScreenNarrator::default();
        n.narrate(&ScreenFrame::new(before, 6, 0).with_cols(80));
        assert_eq!(n.narrate(&ScreenFrame::new(after, 6, 0).with_cols(80)), s(&["y equals 2"]));
    }

    #[test]
    fn symbols() {
        for b in 33u8..=126 {
            let c = b as char;
            if c.is_alphanumeric() {
                assert!(symbol_name(c).is_none());
            } else {
                assert!(symbol_name(c).is_some(), "no name for {c}");
            }
        }
        assert_eq!(ScreenNarrator::character(0, &chars(":12")), "colon");
        assert_eq!(symbols_spoken_all("def f(x):"), "def f open paren x close paren colon");
        assert_eq!(symbols_spoken_all("    a.b"), "a dot b");
        let hashes = "#".repeat(50);
        assert_eq!(symbols_spoken(&hashes, true, 4), "50 hash");
        assert_eq!(symbols_spoken("a ### b", true, 4), "a hash hash hash b");
        assert_eq!(symbols_spoken("a #### b", true, 4), "a 4 hash b");
        assert_eq!(symbols_spoken(&hashes, false, 4), "50 #");
        assert_eq!(symbols_spoken("aaaaaa", true, 4), "aaaaaa");
    }

    #[test]
    fn screen_text_counts_utf16() {
        let rows = vec!["ab".to_string(), "\u{1F600}cd".to_string()];
        assert_eq!(screen_cursor(&rows, 1, 2), 3 + 3);
        let rows = vec!["ab".to_string(), "cd".to_string()];
        assert_eq!(screen_cursor(&rows, 0, 40), 2);
    }

    fn body_frame(last: &str, row: usize, col: usize) -> ScreenFrame {
        let mut rows: Vec<String> = ["alpha", "    beta", "        gamma", "delta", "", "~"].iter().map(|x| x.to_string()).collect();
        rows.push(last.to_string());
        ScreenFrame::new(rows, row, col)
    }

    #[test]
    fn command_line_indent_repeat() {
        let start = || {
            let mut n = ScreenNarrator::default();
            n.narrate(&body_frame("", 0, 0));
            n
        };
        assert_eq!(start().narrate(&body_frame(":", 6, 1)), s(&["Command"]));
        assert_eq!(start().narrate(&body_frame("/", 6, 1)), s(&["Search forward"]));
        let mut n = start();
        n.narrate(&body_frame(":", 6, 1));
        assert_eq!(n.narrate(&body_frame(":set", 6, 4)), s(&[]));
        assert_eq!(n.narrate(&body_frame(":set", 6, 3)), s(&["t"]));
        assert_eq!(n.narrate(&body_frame(":set", 6, 1)), s(&["set"]));
        let mut n = start();
        n.narrate(&body_frame(":", 6, 1));
        n.narrate(&body_frame(":set", 6, 4));
        assert_eq!(n.narrate(&body_frame(":se", 6, 3)), s(&["t"]));
        assert_eq!(n.narrate(&body_frame(":write", 6, 6)), s(&["write"]));
        let mut n = start();
        n.narrate(&body_frame(":", 6, 1));
        assert_eq!(n.narrate(&body_frame(":", 1, 4)), s(&["indent 4, beta"]));

        let mut n = start();
        assert_eq!(n.narrate(&body_frame("", 1, 4)), s(&["indent 4, beta"]));
        assert_eq!(n.narrate(&body_frame("", 2, 8)), s(&["indent 8, gamma"]));
        assert_eq!(n.narrate(&body_frame("", 3, 0)), s(&["no indent, delta"]));
        assert_eq!(n.narrate(&body_frame("", 4, 0)), s(&["blank"]));
        assert_eq!(n.narrate(&body_frame("", 0, 0)), s(&["alpha"]));

        let mut tones = start();
        tones.indentation = Indentation::Tones;
        assert_eq!(tones.narrate(&body_frame("", 1, 4)), s(&["beta"]));
        assert_eq!(tones.last_tone, Some(4));
        tones.narrate(&body_frame("", 3, 0));
        assert_eq!(tones.last_tone, None);

        let r = ScreenNarrator::default().reading(&body_frame("", 1, 4));
        assert_eq!((r.line.as_str(), r.word.as_str(), r.character.as_str()), ("indent 4, beta", "beta", "b"));
    }

    #[test]
    fn tmux_style_scrolling() {
        let v = |x: &[&str]| x.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut n = ScreenNarrator::default();
        n.narrate(&ScreenFrame::new(v(&["% a", "1", "% b", "2", "% ls x", ""]), 4, 6).with_cols(80));
        let spoken = n.narrate(&ScreenFrame::new(v(&["% b", "2", "% ls x", "out1", "out2", "% "]), 5, 2).with_cols(80));
        assert_eq!(spoken, s(&["out1", "out2", "percent"]));

        let mut n = ScreenNarrator::default();
        n.narrate(&ScreenFrame::new(v(&["a", "b", "c", "d", "e", "f", ""]), 5, 0).with_cols(80));
        assert_eq!(n.narrate(&ScreenFrame::new(v(&["b", "c", "d", "e", "f", "g", ""]), 5, 0).with_cols(80)), s(&["g"]));

        let mut n = ScreenNarrator::default();
        let frame = |t: &str, col| {
            let mut rows = vec![String::new(); 6];
            rows[2] = t.to_string();
            ScreenFrame::new(rows, 2, col).with_cols(80)
        };
        n.narrate(&frame("% ", 2));
        assert_eq!(n.narrate(&frame("% l  s -la", 3)), s(&[]));
        assert_eq!(n.narrate(&frame("% ls -la", 4)), s(&[]));
    }
}
