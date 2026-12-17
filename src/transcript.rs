//! The transcript as a document: logical lines, and where each one starts in the assembled
//! text the UI mirrors.
//!
//! Lines are usually appended and never touched again. They cannot be only appended, though:
//! a program that redraws rows it has already printed -- Claude Code's screen reader mode
//! erases and reprints its whole frame several times a second -- keeps rewriting the rows
//! earlier lines were built from. Repeating those rows would fill the transcript with stale
//! copies of every frame, so the line a row produced is rewritten in place instead.
//!
//! Offsets and lengths are in UTF-16 units with one unit per line break, which is how the
//! Windows rich edit control counts characters (it stores a line break as a single CR).

/// One replacement to make in the text a mirror of this transcript holds. Ranges are the
/// ranges to replace at the moment the edit is produced, so a mirror that applies a batch in
/// the order it arrived stays in step; applying them out of order does not work.
#[derive(Clone, Debug, PartialEq)]
pub struct Edit {
    pub line: usize,
    /// Start offset and length of the text being replaced (the line, without its break).
    pub location: usize,
    pub length: usize,
    pub text: String,
    /// What the line said before.
    pub old: String,
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

#[derive(Default)]
pub struct Transcript {
    /// One entry per logical line, in order.
    pub lines: Vec<String>,
    /// Offset of the start of each line in the assembled text.
    pub offsets: Vec<usize>,
    /// The colour of each line (see `colors::of_line`), None for the normal one.
    pub colors: Vec<Option<String>>,
    /// Length of the assembled text, counting the break after every line.
    pub length: usize,
}

impl Transcript {
    pub fn count(&self) -> usize {
        self.lines.len()
    }

    /// Offset of the start of a line, clamped, so callers can turn a line number into
    /// somewhere to put the caret.
    pub fn offset_of_line(&self, line: usize) -> usize {
        if self.offsets.is_empty() {
            return 0;
        }
        self.offsets[line.min(self.offsets.len() - 1)]
    }

    /// The line an offset falls in.
    pub fn line_at(&self, offset: usize) -> usize {
        match self.offsets.binary_search(&offset) {
            Ok(index) => index,
            Err(0) => 0,
            Err(index) => index - 1,
        }
    }

    pub fn append(&mut self, text: &str) -> usize {
        self.offsets.push(self.length);
        self.lines.push(text.to_string());
        self.colors.push(None);
        self.length += utf16_len(text) + 1;
        self.lines.len() - 1
    }

    /// Rewrites one line. None when the text is unchanged, which is the common case: most of
    /// what a redraw rewrites is identical to what was there.
    pub fn revise(&mut self, line: usize, text: &str) -> Option<Edit> {
        if line >= self.lines.len() || self.lines[line] == text {
            return None;
        }
        let old = utf16_len(&self.lines[line]);
        let new = utf16_len(text);
        let edit = Edit { line, location: self.offsets[line], length: old, text: text.to_string(), old: self.lines[line].clone() };
        self.lines[line] = text.to_string();
        if new != old {
            let delta = new as isize - old as isize;
            for offset in &mut self.offsets[line + 1..] {
                *offset = (*offset as isize + delta) as usize;
            }
            self.length = (self.length as isize + delta) as usize;
        }
        Some(edit)
    }

    /// The whole transcript as one string, lines separated by `separator`, each one ended.
    pub fn text(&self, separator: &str) -> String {
        let mut out = String::with_capacity(self.length + self.lines.len());
        for line in &self.lines {
            out.push_str(line);
            out.push_str(separator);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revise_shifts_later_offsets() {
        let mut t = Transcript::default();
        t.append("ab");
        t.append("cd");
        let edit = t.revise(0, "abcd").unwrap();
        assert_eq!((edit.location, edit.length), (0, 2));
        assert_eq!(t.offsets, vec![0, 5]);
        assert_eq!(t.length, 8);
        assert_eq!(t.line_at(5), 1);
        assert_eq!(t.line_at(4), 0);
        assert!(t.revise(0, "abcd").is_none());
    }
}
