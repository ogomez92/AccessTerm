//! Colours as words: a program's "error" in red is spoken "(red) error". Only speech gets the
//! words; the transcript stays what the program printed.

use crate::session::{StyleRun, TermColor, TerminalUpdate};
use crate::transcript::utf16_len;

const NORMAL: &str = "normal";

/// `line`, as it is about to be spoken, with each change of colour in it named where it
/// happens. The line is looked up in the update it came from: whole, or as the end of a line
/// that grew. Every line starts from the normal colour, so one with no words is normal.
pub fn spoken(line: &str, update: &TerminalUpdate) -> String {
    let said = line.trim_end();
    if !crate::announcer::has_words(said) {
        return line.to_string();
    }
    let new = update.new_lines.iter().zip(&update.new_line_styles);
    let edited = update.edits.iter().map(|e| &e.text).zip(&update.edit_styles);
    let mut partial = None;
    for (text, runs) in new.chain(edited) {
        let text = text.trim_end();
        if text == said {
            return tag(said, runs, 0);
        }
        if partial.is_none() && !runs.is_empty() {
            partial = text.strip_suffix(said).map(|before| (runs, utf16_len(before)));
        }
    }
    match partial {
        Some((runs, offset)) => tag(said, runs, offset),
        None => line.to_string(),
    }
}

/// `text` starts `offset` UTF-16 units into the line the runs are for.
fn tag(text: &str, runs: &[StyleRun], offset: usize) -> String {
    let mut out = String::new();
    let mut current = NORMAL.to_string();
    let mut position = offset;
    for c in text.chars() {
        let drawing = matches!(c, '\u{2500}'..='\u{259f}');
        if !c.is_whitespace() && !drawing {
            let run = runs.iter().find(|r| (r.start..r.start + r.len).contains(&position));
            let name = run.map_or(NORMAL.to_string(), describe);
            // Back to normal is said at the next word, not at the colon after "error".
            if name != current && (name != NORMAL || c.is_alphanumeric()) {
                if out.chars().last().is_some_and(|l| !l.is_whitespace()) {
                    out.push(' ');
                }
                out.push_str(&format!("({name}) "));
                current = name;
            }
        }
        out.push(c);
        position += c.len_utf16();
    }
    out
}

/// The colour a line is taken to have as a whole: that of the first coloured text in it.
/// None when it has none.
pub fn of_line(text: &str, runs: &[StyleRun]) -> Option<String> {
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
        spoken(line, &update.unwrap())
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
