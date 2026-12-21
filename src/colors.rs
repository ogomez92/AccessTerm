//! Colours as words: a program's "error" in red is spoken "(red) error". Only speech gets the
//! words; the transcript stays what the program printed.

use crate::session::{StyleRun, TermColor, TerminalUpdate};
use crate::transcript::utf16_len;

const NORMAL: &str = "normal";

/// Look up each whole line once per batch. Only a fragment of a growing
/// line needs a suffix search. Keep the first match as in a forward scan.
pub fn annotate(lines: &mut [String], update: &TerminalUpdate) {
    if lines.is_empty() || update.new_line_styles.iter().chain(&update.edit_styles).all(Vec::is_empty) {
        return;
    }
    let new = update.new_lines.iter().zip(&update.new_line_styles);
    let edited = update.edits.iter().map(|e| &e.text).zip(&update.edit_styles);
    let mut by_text = std::collections::HashMap::new();
    let mut colored = Vec::new();
    for (text, runs) in new.chain(edited) {
        let text = text.trim_end();
        by_text.entry(text).or_insert(runs);
        if !runs.is_empty() {
            colored.push((text, runs));
        }
    }
    for line in lines {
        let said = line.trim_end();
        if !crate::announcer::has_words(said) {
            continue;
        }
        if let Some(runs) = by_text.get(said) {
            if !runs.is_empty() {
                *line = tag(said, runs, 0);
            }
        } else if let Some((before, runs)) = colored.iter().find_map(|(text, runs)| text.strip_suffix(said).map(|p| (p, *runs))) {
            *line = tag(said, runs, utf16_len(before));
        }
    }
}

/// `text` starts `offset` UTF-16 units into the line the runs are for.
fn tag(text: &str, mut runs: &[StyleRun], offset: usize) -> String {
    let mut out = String::with_capacity(text.len());
    let mut current = NORMAL.to_string();
    let mut name = NORMAL.to_string();
    let mut next_change = 0;
    let mut position = offset;
    for c in text.chars() {
        // Runs are in screen order. Resolve a name once per run, including
        // gaps of ordinary text, instead of searching and naming every letter.
        if position >= next_change {
            while runs.first().is_some_and(|r| r.start + r.len <= position) {
                runs = &runs[1..];
            }
            (name, next_change) = match runs.first() {
                Some(r) if r.start <= position => (describe(r), r.start + r.len),
                Some(r) => (NORMAL.to_string(), r.start),
                None => (NORMAL.to_string(), usize::MAX),
            };
        }
        let drawing = matches!(c, '\u{2500}'..='\u{259f}');
        // Back to normal is said at the next word, not at the colon after "error".
        if !c.is_whitespace() && !drawing && name != current && (name != NORMAL || c.is_alphanumeric()) {
            if out.chars().last().is_some_and(|l| !l.is_whitespace()) {
                out.push(' ');
            }
            out.push('(');
            out.push_str(&name);
            out.push_str(") ");
            current.clone_from(&name);
        }
        out.push(c);
        position += c.len_utf16();
    }
    out
}

/// The colour a line is taken to have as a whole: that of the first coloured text in it.
/// None when it has none.
pub fn of_line(text: &str, runs: &[StyleRun]) -> Option<String> {
    if runs.is_empty() {
        return None;
    }
    let mut position = 0;
    for c in text.chars() {
        if !c.is_whitespace() && !matches!(c, '\u{2500}'..='\u{259f}') {
            let run = runs.iter().find(|r| (r.start..r.start + r.len).contains(&position));
            if let Some(name) = run.map(describe).filter(|name| name != NORMAL) {
                return Some(name);
            }
        }
        position += c.len_utf16();
    }
    None
}

fn describe(run: &StyleRun) -> String {
    match (run.color.map(name), run.background.map(name)) {
        (Some(color), Some(background)) => format!("{color} on {background}"),
        (Some(color), None) => color.to_string(),
        (None, Some(background)) => format!("on {background}"),
        (None, None) => NORMAL.to_string(),
    }
}

/// The plain name of a colour. Bright and dark shades share one: what a colour means does not
/// depend on the shade.
fn name(color: TermColor) -> &'static str {
    const NAMED: [&str; 16] = [
        "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white", "gray", "red", "green", "yellow", "blue", "magenta", "cyan",
        "white",
    ];
    match color {
        TermColor::Ansi(code) if code < 16 => NAMED[code as usize],
        TermColor::Ansi(code) if code < 232 => {
            let index = code - 16;
            let level = |c: u8| if c == 0 { 0 } else { 55 + 40 * c };
            rgb_name(level(index / 36), level((index / 6) % 6), level(index % 6))
        }
        TermColor::Ansi(code) => {
            let gray = 8 + 10 * (code - 232);
            rgb_name(gray, gray, gray)
        }
        TermColor::Rgb(r, g, b) => rgb_name(r, g, b),
    }
}

fn rgb_name(r: u8, g: u8, b: u8) -> &'static str {
    let (r, g, b) = (r as i32, g as i32, b as i32);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let spread = max - min;
    if max < 50 {
        return "black";
    }
    // Too little colour in it to have one.
    if spread * 100 < max * 15 {
        return if max < 200 { "gray" } else { "white" };
    }
    let hue = if max == r {
        (60 * (g - b) / spread + 360) % 360
    } else if max == g {
        120 + 60 * (b - r) / spread
    } else {
        240 + 60 * (r - g) / spread
    };
    match hue {
        15..40 if max < 160 => "brown",
        15..40 => "orange",
        40..70 => "yellow",
        70..165 => "green",
        165..200 => "cyan",
        200..255 => "blue",
        255..290 => "purple",
        290..345 => "magenta",
        _ if max > 200 && spread * 100 < max * 45 => "pink",
        _ => "red",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{Session, SessionEvent};

    fn heard(bytes: &str, line: &str) -> String {
        let mut s = Session::new(80, 10);
        s.data_received(bytes.as_bytes());
        s.update_due = None;
        s.publish_update(false);
        let update = s.events.iter().find_map(|e| match e {
            SessionEvent::Update(u) if !u.new_lines.is_empty() => Some(u.clone()),
            _ => None,
        });
        let mut lines = [line.to_string()];
        annotate(&mut lines, &update.unwrap());
        lines.into_iter().next().unwrap()
    }

    #[test]
    fn changes_are_named_where_they_happen() {
        assert_eq!(heard("\x1b[31merror[E1]\x1b[0m: no file\r\n", "error[E1]: no file"), "(red) error[E1]: (normal) no file");
        assert_eq!(heard("\x1b[33mwarning \x1b[91mbad\x1b[31mder\x1b[0m\r\n", "warning badder"), "(yellow) warning (red) badder");
        assert_eq!(heard("ok \x1b[37;41mFAIL\x1b[0m\r\n", "ok FAIL"), "ok (white on red) FAIL");
        assert_eq!(heard("plain\r\n", "plain"), "plain");
        // What a line that grew added.
        assert_eq!(heard("ni\u{f1}o \x1b[32mpass\x1b[0m\r\n", "pass"), "(green) pass");
        // Colour alone does not make a rule across the screen worth saying.
        assert_eq!(heard("\x1b[32m\u{2500}\u{2500}\x1b[0m\r\n", "\u{2500}\u{2500}"), "\u{2500}\u{2500}");
    }

    #[test]
    fn colours_have_plain_names() {
        assert_eq!(name(TermColor::Ansi(196)), "red");
        assert_eq!(name(TermColor::Ansi(244)), "gray");
        assert_eq!(name(TermColor::Rgb(215, 119, 87)), "orange");
        assert_eq!(name(TermColor::Rgb(78, 186, 101)), "green");
        assert_eq!(name(TermColor::Rgb(177, 185, 249)), "blue");
        assert_eq!(name(TermColor::Rgb(255, 255, 255)), "white");
        assert_eq!(name(TermColor::Rgb(0, 0, 0)), "black");
    }
}
