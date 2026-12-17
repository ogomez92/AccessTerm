//! Output review: the transcript as a web page read in browse mode, after the NVDA add-on
//! Termview. Commands become level 1 headings, and so does each turn of a conversation inside
//! a command; lines a keyword matches become headings of the keyword's level. So H and 1 to 6
//! jump between commands and the lines that matter (errors, failures, warnings), the elements
//! list (NVDA+F7) lists them all, and Ctrl+F, say all and the rest of browse mode work over the
//! whole output.
//!
//! Each command, and each turn inside one, is also a section of the page: a named region
//! (announced as it is entered and left, and reached with the landmark keys) that ends with a
//! line saying so ("End of turn 2.") and a separator.
//!
//! The page is built from escaped text only: the one kind of markup that comes from the output
//! itself is a link, made from a web or email address in it.

use std::collections::HashMap;

use regex::Regex;
use serde::{Deserialize, Serialize};

pub const MIN_LEVEL: u8 = 1;
pub const MAX_LEVEL: u8 = 6;
/// The level of the heading every command, and every turn inside one, becomes.
pub const COMMAND_LEVEL: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchType {
    /// Anywhere in the line, even inside a longer word.
    Anywhere,
    /// Only as a whole word.
    WholeWord,
    /// `*` for any run of characters, `?` for any one character.
    Wildcard,
    /// A regular expression.
    Regex,
}

impl MatchType {
    pub const ALL: [MatchType; 4] = [MatchType::Anywhere, MatchType::WholeWord, MatchType::Wildcard, MatchType::Regex];

    pub fn label(self) -> &'static str {
        match self {
            MatchType::Anywhere => "Anywhere in the line",
            MatchType::WholeWord => "Whole word only",
            MatchType::Wildcard => "Wildcard (* and ?)",
            MatchType::Regex => "Regular expression",
        }
    }
}

/// One rule: lines it matches become headings of `level`. Always matched ignoring case.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Keyword {
    pub pattern: String,
    pub match_type: MatchType,
    pub level: u8,
    pub enabled: bool,
}

impl Default for Keyword {
    fn default() -> Self {
        Keyword { pattern: String::new(), match_type: MatchType::Anywhere, level: 2, enabled: true }
    }
}

impl Keyword {
    #[allow(dead_code)] // used by the tests
    pub fn new(pattern: &str, match_type: MatchType, level: u8) -> Keyword {
        Keyword { pattern: pattern.to_string(), match_type, level: level.clamp(MIN_LEVEL, MAX_LEVEL), enabled: true }
    }

    /// The keyword as an expression. Expressions are those of Python (looking behind and
    /// ahead, back references), as in Termview, so its keywords work here unchanged.
    pub fn compile(&self) -> Result<fancy_regex::Regex, fancy_regex::Error> {
        let source = match self.match_type {
            MatchType::Regex => self.pattern.clone(),
            MatchType::Wildcard => wildcard_source(&self.pattern),
            MatchType::WholeWord => format!(r"\b{}\b", regex::escape(&self.pattern)),
            MatchType::Anywhere => regex::escape(&self.pattern),
        };
        fancy_regex::RegexBuilder::new(&format!("(?i){source}")).backtrack_limit(100_000).build()
    }

    /// How the keyword reads in a list: "error, anywhere in the line, heading 2".
    pub fn describe(&self) -> String {
        let mut text = format!("{}, {}, heading {}", self.pattern, self.match_type.label().to_lowercase(), self.level);
        if !self.enabled {
            text.push_str(", off");
        }
        text
    }
}

/// An unanchored expression for a wildcard pattern, so it is found anywhere in a line.
fn wildcard_source(pattern: &str) -> String {
    let mut out = String::new();
    for c in pattern.chars() {
        match c {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            _ => out.push_str(&regex::escape(&c.to_string())),
        }
    }
    out
}

// -- Importing and exporting ------------------------------------------------------------------
//
// The file format is Termview's own (termview-keywords.json in NVDA's configuration folder): a
// list of {"pattern", "matchType", "level", "enabled"}, the match type a number in the order of
// MatchType. So keywords move between the two either way. A file of AccessTerm's settings
// form, with "match_type" written as a name, is read too.

/// What a keyword file held: the keywords that work, and why any others were left out.
pub struct Imported {
    pub keywords: Vec<Keyword>,
    pub skipped: Vec<String>,
}

fn match_type_from(value: Option<&serde_json::Value>) -> Option<MatchType> {
    match value {
        None => Some(MatchType::Anywhere),
        Some(serde_json::Value::Number(n)) => MatchType::ALL.get(n.as_u64()? as usize).copied(),
        Some(serde_json::Value::String(name)) => {
            let name = name.to_ascii_lowercase().replace(['_', ' ', '-'], "");
            MatchType::ALL.iter().copied().find(|m| format!("{m:?}").to_ascii_lowercase() == name)
        }
        Some(_) => None,
    }
}

pub fn parse_keywords(json: &str) -> Result<Imported, String> {
    let value: serde_json::Value = serde_json::from_str(json.trim_start_matches('\u{feff}')).map_err(|e| format!("This is not a keyword file: {e}"))?;
    let entries = match &value {
        serde_json::Value::Array(entries) => entries.clone(),
        // A whole AccessTerm settings file: its keywords.
        serde_json::Value::Object(map) => match map.get("keywords") {
            Some(serde_json::Value::Array(entries)) => entries.clone(),
            _ => return Err("This file has no list of keywords in it.".into()),
        },
        _ => return Err("This file has no list of keywords in it.".into()),
    };
    let mut imported = Imported { keywords: Vec::new(), skipped: Vec::new() };
    for entry in entries {
        let Some(object) = entry.as_object() else { continue };
        let pattern = object.get("pattern").and_then(|p| p.as_str()).unwrap_or("").to_string();
        if pattern.is_empty() {
            continue;
        }
        let Some(match_type) = match_type_from(object.get("matchType").or_else(|| object.get("match_type"))) else {
            imported.skipped.push(format!("{pattern}: unknown match type"));
            continue;
        };
        let level = object.get("level").and_then(|l| l.as_u64()).unwrap_or(2).clamp(MIN_LEVEL as u64, MAX_LEVEL as u64) as u8;
        let enabled = object.get("enabled").and_then(|e| e.as_bool()).unwrap_or(true);
        let keyword = Keyword { pattern, match_type, level, enabled };
        match keyword.compile() {
            Ok(_) => imported.keywords.push(keyword),
            Err(e) => imported.skipped.push(format!("{}: {}", keyword.pattern, e.to_string().lines().last().unwrap_or("does not work"))),
        }
    }
    Ok(imported)
}

/// The keywords in Termview's format, which AccessTerm reads back too.
pub fn export_keywords(keywords: &[Keyword]) -> String {
    let list: Vec<serde_json::Value> = keywords
        .iter()
        .map(|k| {
            serde_json::json!({
                "pattern": k.pattern,
                "matchType": MatchType::ALL.iter().position(|&m| m == k.match_type).unwrap_or(0),
                "level": k.level,
                "enabled": k.enabled,
            })
        })
        .collect();
    serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".into())
}

/// Adds imported keywords to a list. One that is already there (the same text, matched the
/// same way) takes the imported level and on or off. Returns how many were added and changed.
pub fn merge_keywords(list: &mut Vec<Keyword>, imported: &[Keyword]) -> (usize, usize) {
    let (mut added, mut changed) = (0, 0);
    for keyword in imported {
        let same = list.iter_mut().find(|k| k.match_type == keyword.match_type && k.pattern.eq_ignore_ascii_case(&keyword.pattern));
        match same {
            Some(existing) => {
                if existing.level != keyword.level || existing.enabled != keyword.enabled {
                    existing.level = keyword.level;
                    existing.enabled = keyword.enabled;
                    changed += 1;
                }
            }
            None => {
                list.push(keyword.clone());
                added += 1;
            }
        }
    }
    (added, changed)
}

/// The keywords, compiled. A pattern that does not compile is left out.
pub struct Matcher {
    rules: Vec<(fancy_regex::Regex, u8)>,
}

impl Matcher {
    pub fn new(keywords: &[Keyword]) -> Matcher {
        let rules = keywords
            .iter()
            .filter(|k| k.enabled && !k.pattern.is_empty())
            .filter_map(|k| k.compile().ok().map(|r| (r, k.level.clamp(MIN_LEVEL, MAX_LEVEL))))
            .collect();
        Matcher { rules }
    }

    /// The most prominent level of the keywords the line matches.
    pub fn level(&self, line: &str) -> Option<u8> {
        // An expression that gives up (too much backtracking) does not match.
        self.rules.iter().filter(|(r, _)| r.is_match(line).unwrap_or(false)).map(|(_, level)| *level).min()
    }
}

// -- Drawing ----------------------------------------------------------------------------------

fn is_drawing(c: char) -> bool {
    matches!(c,
        '\u{2500}'..='\u{257f}'   // box drawing: table borders, panels, pip and rich bars
        | '\u{2580}'..='\u{259f}' // block elements: progress bars and shades
        | '\u{25a0}'..='\u{25ff}' // geometric shapes some bars and spinners use
        | '\u{2800}'..='\u{28ff}' // braille patterns: spinners
        | '\u{1fb00}'..='\u{1fbff}') // legacy computing: finer bar segments
}

fn ascii_bar() -> &'static Regex {
    static BAR: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    BAR.get_or_init(|| Regex::new(r"[ \t]*\[[=#>.\- ]{5,}\][ \t]*").unwrap())
}

/// A line without the drawing terminal programs make with characters: box borders, block and
/// braille progress bars and spinners, and bracketed ASCII bars such as `[=====>    ]`. Its
/// indentation stays. Empty when the line was nothing but drawing.
pub fn strip_drawing(line: &str) -> String {
    let indent_len = line.len() - line.trim_start().len();
    let (indent, body) = line.split_at(indent_len);
    let mut out = String::with_capacity(body.len());
    let mut changed = false;
    let mut chars = body.chars().peekable();
    while let Some(c) = chars.next() {
        if is_drawing(c) {
            changed = true;
            while chars.peek().is_some_and(|&n| is_drawing(n) || n == ' ' || n == '\t') {
                chars.next();
            }
            while out.ends_with([' ', '\t']) {
                out.pop();
            }
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    // A bracketed bar must hold at least three bar characters in a row, so that "[ ]" and
    // "[...]" in a message stay.
    let barred = ascii_bar().replace_all(&out, |caps: &regex::Captures| {
        let text = &caps[0];
        let run = text.chars().fold((0, 0), |(best, current), c| {
            let current = if "=#>-".contains(c) { current + 1 } else { 0 };
            (best.max(current), current)
        });
        if run.0 >= 3 { " ".to_string() } else { text.to_string() }
    });
    if barred != out {
        changed = true;
        out = barred.into_owned();
    }
    if !changed {
        return line.to_string();
    }
    let body = out.trim();
    if body.is_empty() { String::new() } else { format!("{indent}{body}") }
}

// -- Links ------------------------------------------------------------------------------------

fn link_pattern() -> &'static Regex {
    static LINK: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    LINK.get_or_init(|| {
        Regex::new(
            r#"(?P<url>\b(?:https?|ftp)://[^\s<>"'`]+)|(?P<www>\bwww\.[^\s<>"'`]+)|(?P<email>\b[\w.%+-]+@[\w-]+(?:\.[\w-]+)*\.[a-zA-Z]{2,}\b)"#,
        )
        .unwrap()
    })
}

/// Takes off what ends a sentence rather than an address: trailing punctuation, and closing
/// brackets the address does not open.
fn trim_address(mut address: &str) -> &str {
    loop {
        let Some(last) = address.chars().last() else { return address };
        let open = match last {
            ')' => Some('('),
            ']' => Some('['),
            '}' => Some('{'),
            _ => None,
        };
        let drop = ".,;:!?*".contains(last) || open.is_some_and(|o| address.matches(last).count() > address.matches(o).count());
        if !drop {
            return address;
        }
        address = &address[..address.len() - last.len_utf8()];
    }
}

pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Escapes text for the page, making web and email addresses in it links. Something shaped
/// like an email address that is really an SSH location (git@github.com:user/repo) is not.
pub fn linkify(text: &str) -> String {
    let mut out = String::new();
    let mut position = 0;
    for caps in link_pattern().captures_iter(text) {
        let whole = caps.get(0).unwrap();
        if whole.start() < position {
            continue;
        }
        let address = trim_address(whole.as_str());
        if address.is_empty() {
            continue;
        }
        let href = if caps.name("email").is_some() {
            let before = text[..whole.start()].chars().last();
            let after = text[whole.start() + address.len()..].chars().next();
            if matches!(before, Some('/' | ':')) || after == Some(':') {
                continue;
            }
            format!("mailto:{address}")
        } else if caps.name("www").is_some() {
            format!("http://{address}")
        } else {
            address.to_string()
        };
        out.push_str(&escape(&text[position..whole.start()]));
        out.push_str(&format!("<a href=\"{}\">{}</a>", escape(&href), escape(address)));
        position = whole.start() + address.len();
    }
    out.push_str(&escape(&text[position..]));
    out
}

// -- The page ---------------------------------------------------------------------------------

/// What to review: the lines, and the lines that are commands.
pub struct Snapshot {
    /// Where it came from: the tab's title.
    pub source: String,
    pub lines: Vec<String>,
    /// The colour of each line, None for the normal one; empty when not known.
    pub colors: Vec<Option<String>>,
    /// Line index to heading level, for commands and turns.
    pub commands: HashMap<usize, u8>,
    /// Where each command, and each turn inside one, starts and ends, oldest first.
    pub sections: Vec<Section>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionKind {
    Command,
    /// A turn of a conversation inside a command: a Claude Code question and its answer.
    Turn,
}

/// A command or a turn, in transcript lines.
#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub kind: SectionKind,
    pub lines: std::ops::Range<usize>,
    /// Over: it finished, or what came after it has begun. Until then its end is not known.
    pub is_finished: bool,
    pub exit_code: Option<i32>,
}


pub struct Rendered {
    pub html: String,
    /// The lines as they appear on the page, for Copy.
    pub text: String,
    #[allow(dead_code)] // read by the tests
    pub headings: usize,
    #[allow(dead_code)] // read by the tests
    pub lines: usize,
}

pub struct Options {
    pub strip_drawing: bool,
    pub strip_timestamps: bool,
    pub keep_blank_lines: bool,
    pub show_line_numbers: bool,
    /// Keep only this many lines, the most recent; 0 for all.
    pub max_lines: usize,
    /// Make each command and turn a region that says where it ends, with a separator after it.
    pub mark_sections: bool,
    /// A separator before each line whose colour is not that of the line before it.
    pub separate_colors: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            strip_drawing: true,
            strip_timestamps: true,
            keep_blank_lines: true,
            show_line_numbers: false,
            max_lines: 0,
            mark_sections: true,
            separate_colors: false,
        }
    }
}

impl Options {
    /// The review's options as Settings has them.
    pub fn from_settings(s: &crate::settings::Settings) -> Options {
        Options {
            strip_drawing: s.review_strip_drawing,
            strip_timestamps: s.review_strip_timestamps,
            keep_blank_lines: s.review_keep_blank_lines,
            show_line_numbers: s.review_show_line_numbers,
            max_lines: s.review_max_lines,
            mark_sections: s.review_mark_sections,
            separate_colors: s.review_separate_colors,
        }
    }
}

/// Each section's number: commands counted from the first, turns from the first of their
/// command.
pub fn section_numbers(sections: &[Section]) -> Vec<usize> {
    let (mut commands, mut turns) = (0, 0);
    sections
        .iter()
        .map(|section| match section.kind {
            SectionKind::Command => {
                commands += 1;
                turns = 0;
                commands
            }
            SectionKind::Turn => {
                turns += 1;
                turns
            }
        })
        .collect()
}

/// What the page says where a section ends.
pub fn end_of(section: &Section, number: usize) -> String {
    match (section.kind, section.is_finished) {
        (SectionKind::Turn, true) => format!("End of turn {number}."),
        (SectionKind::Turn, false) => format!("Turn {number} has not finished."),
        (SectionKind::Command, false) => format!("Command {number} is still running."),
        (SectionKind::Command, true) => match section.exit_code {
            Some(code) if code != 0 => format!("End of command {number}, exit code {code}."),
            _ => format!("End of command {number}."),
        },
    }
}

/// The name of a section's region: "Command 3", "Turn 2".
pub fn name_of(section: &Section, number: usize) -> String {
    match section.kind {
        SectionKind::Command => format!("Command {number}"),
        SectionKind::Turn => format!("Turn {number}"),
    }
}

/// One line as the page shows it: drawing and timestamps out, unless it is a command. None
/// when it was nothing else and goes.
pub fn clean_line(raw: &str, is_command: bool, options: &Options) -> Option<String> {
    let mut line = raw.trim_end().to_string();
    if !is_command {
        if options.strip_drawing {
            line = strip_drawing(&line);
        }
        if options.strip_timestamps {
            line = crate::timestamps::strip(&line);
        }
        if line.trim().is_empty() && !raw.trim().is_empty() {
            return None;
        }
    }
    Some(line)
}

/// Where the colour of the lines changes, which is where a separator goes: told each line in
/// turn. Blank lines have no colour to change. Commands are headings already, and the shell
/// colours them as they are typed, which is not what their output looks like.
#[derive(Default)]
pub struct ColorChanges {
    last: Option<Option<String>>,
}

impl ColorChanges {
    /// Whether the colour changes at this line.
    pub fn at(&mut self, line: &str, is_command: bool, color: Option<&String>) -> bool {
        if line.trim().is_empty() {
            return false;
        }
        let color = color.filter(|_| !is_command);
        let changed = self.last.as_ref().is_some_and(|last| last.as_ref() != color);
        if changed || self.last.is_none() {
            self.last = Some(color.cloned());
        }
        changed
    }
}

/// One line as the remote page shows it, the same as the review: its text and heading
/// level, or None when the review leaves it out.
pub fn remote_line(raw: &str, command: Option<u8>, matcher: &Matcher, options: &Options) -> Option<(String, Option<u8>)> {
    let line = clean_line(raw, command.is_some(), options)?;
    if line.trim().is_empty() {
        return if options.keep_blank_lines { Some((line, None)) } else { None };
    }
    let level = match (command, matcher.level(&line)) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    Some((line, level))
}

/// The lines as the page shows them, after Termview's order: drawing and timestamps out (a
/// line that was nothing else goes), blank lines at either end trimmed, a run of blank lines
/// made one (or all dropped, if not wanted), and the oldest dropped past the limit. Each with
/// its command heading level.
fn clean(snapshot: &Snapshot, options: &Options) -> (Vec<(usize, String, Option<u8>)>, bool) {
    let mut lines: Vec<(usize, String, Option<u8>)> = Vec::with_capacity(snapshot.lines.len());
    for (index, raw) in snapshot.lines.iter().enumerate() {
        let command = snapshot.commands.get(&index).copied();
        if let Some(line) = clean_line(raw, command.is_some(), options) {
            lines.push((index, line, command));
        }
    }
    while lines.first().is_some_and(|(_, l, _)| l.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|(_, l, _)| l.trim().is_empty()) {
        lines.pop();
    }
    if options.keep_blank_lines {
        // A run of blank lines -- the gaps a program's frame leaves -- says no more than one.
        let mut after_blank = false;
        lines.retain(|(_, l, _)| {
            let blank = l.trim().is_empty();
            let keep = !(blank && after_blank);
            after_blank = blank;
            keep
        });
    } else {
        lines.retain(|(_, l, _)| !l.trim().is_empty());
    }
    let truncated = options.max_lines > 0 && lines.len() > options.max_lines;
    if truncated {
        lines.drain(..lines.len() - options.max_lines);
    }
    (lines, truncated)
}

pub fn render(snapshot: &Snapshot, keywords: &[Keyword], options: &Options, taken_at: &str) -> Rendered {
    let matcher = Matcher::new(keywords);
    let (lines, truncated) = clean(snapshot, options);
    let width = lines.len().to_string().len();
    let mut body = String::new();
    let mut text = String::new();
    let mut pending: Vec<String> = Vec::new();
    let mut headings = 0;
    // The last line with anything on it is where the page starts reading: it gets focus.
    let last = lines.iter().rposition(|(_, l, _)| !l.trim().is_empty());

    fn flush(body: &mut String, pending: &mut Vec<String>) {
        if pending.is_empty() {
            return;
        }
        // Two newlines: one after <pre> is dropped by the parser, and a blank first line of
        // the block would go with it.
        body.push_str("<pre>\n\n");
        body.push_str(&pending.join("\n"));
        body.push_str("</pre>\n");
        pending.clear();
    }

    // Each section's number: commands counted from the first, turns from the first of their
    // command.
    let numbers = section_numbers(&snapshot.sections);
    // The sections open at this point of the page, outermost first, by index.
    let mut open: Vec<usize> = Vec::new();
    let mut next_section = 0;
    let mut colors = ColorChanges::default();
    let close = |body: &mut String, index: usize| {
        let section = &snapshot.sections[index];
        body.push_str(&format!("<p class=\"end\">{}</p>\n</section>\n<hr>\n", escape(&end_of(section, numbers[index]))));
    };

    for (number, (index, line, command)) in lines.iter().enumerate() {
        let index = *index;
        if options.mark_sections {
            // Sections this line is past end here; sections it is in that have not begun on
            // the page (their first lines may have been trimmed) begin here.
            let ended = open.iter().position(|&o| snapshot.sections[o].lines.end <= index);
            let begins = snapshot.sections[next_section..].iter().take_while(|s| s.lines.start <= index).count();
            if ended.is_some() || begins > 0 {
                flush(&mut body, &mut pending);
            }
            if let Some(ended) = ended {
                for o in open.split_off(ended).into_iter().rev() {
                    close(&mut body, o);
                }
            }
            for s in next_section..next_section + begins {
                let section = &snapshot.sections[s];
                next_section += 1;
                if section.lines.end <= index {
                    continue;
                }
                // Commands never nest, and turns never nest in each other.
                let keep = match section.kind {
                    SectionKind::Command => 0,
                    SectionKind::Turn => open.iter().position(|&o| snapshot.sections[o].kind == SectionKind::Turn).unwrap_or(open.len()),
                };
                for o in open.split_off(keep).into_iter().rev() {
                    close(&mut body, o);
                }
                let class = match section.kind {
                    SectionKind::Command => "command",
                    SectionKind::Turn => "turn",
                };
                body.push_str(&format!("<section class=\"{class}\" aria-label=\"{}\">\n", escape(&name_of(section, numbers[s]))));
                open.push(s);
            }
        }
        if options.separate_colors && colors.at(line, command.is_some(), snapshot.colors.get(index).and_then(Option::as_ref)) {
            flush(&mut body, &mut pending);
            // One is enough where a section has just ended with its own.
            if !body.ends_with("<hr>\n") {
                body.push_str("<hr>\n");
            }
        }
        let shown = if options.show_line_numbers { format!("{:>width$}  {line}", number + 1) } else { line.clone() };
        text.push_str(&shown);
        text.push('\n');
        let level = match (*command, matcher.level(line)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let is_last = Some(number) == last;
        match level {
            Some(level) if !line.trim().is_empty() => {
                flush(&mut body, &mut pending);
                headings += 1;
                let id = if is_last { r#" id="last" tabindex="-1""# } else { "" };
                body.push_str(&format!("<h{level}{id}>{}</h{level}>\n", linkify(shown.trim())));
            }
            _ if is_last => pending.push(format!(r#"<span id="last" tabindex="-1">{}</span>"#, linkify(&shown))),
            _ => pending.push(linkify(&shown)),
        }
    }
    flush(&mut body, &mut pending);
    for o in open.into_iter().rev() {
        close(&mut body, o);
    }

    let mut summary = vec![
        format!("Output of {}, as of {taken_at}.", snapshot.source),
        format!("{} lines, {headings} headings.", lines.len()),
    ];
    if truncated {
        summary.push("The oldest lines were left out: the review is set to keep fewer lines.".into());
    }
    if headings == 0 {
        summary.push("No line is a command or matched a keyword. Keywords are in File > Settings.".into());
    }
    let summary: String = summary.iter().map(|p| format!("<p>{}</p>\n", escape(p))).collect();
    let title = escape(&format!("Output review: {}", snapshot.source));
    let html = PAGE.replace("{title}", &title).replace("{summary}", &summary).replace("{body}", &body);
    Rendered { html, text, headings, lines: lines.len() }
}

/// The page. The buttons come first, so browse mode reaches them straight away instead of at
/// the end of thousands of lines. Messages go to the app through the "accessterm" script
/// message handler.
const PAGE: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>{title}</title>
<style>
:root { color-scheme: light dark; }
body { font-family: "Segoe UI", sans-serif; margin: 1em; }
pre { font-family: Consolas, monospace; white-space: pre; margin: 0; }
#last:focus { outline: 2px solid; }
h1, h2, h3, h4, h5, h6 { font-family: Consolas, monospace; font-size: 1em; margin: 0.3em 0; white-space: pre-wrap; }
h1 { font-size: 1.15em; }
.end { font-style: italic; margin: 0.3em 0; }
</style>
<script>
function send(message) {
  if (window.accessterm && window.accessterm.postMessage) { window.accessterm.postMessage(message); }
  else if (window.chrome && window.chrome.webview) { window.chrome.webview.postMessage(message); }
}
// The page opens on its last line, where the newest output is, not on the buttons.
function focusLast() {
  var last = document.getElementById('last');
  if (last) { last.focus(); last.scrollIntoView({ block: 'end' }); }
}
// Once more a moment later: a screen reader may put its caret back where it was on the last
// page it saw, and every review page has the same address.
window.addEventListener('load', function () { focusLast(); setTimeout(focusLast, 300); });
document.addEventListener('keydown', function (e) {
  // Tab from the last line goes round to the buttons, not out of the page.
  if (e.key === 'Tab' && !e.shiftKey && document.activeElement && document.activeElement.id === 'last') {
    e.preventDefault();
    document.querySelector('button').focus();
    return;
  }
  if (e.key === 'Escape') { e.preventDefault(); send('close'); }
  else if (e.key === 'F5') { e.preventDefault(); send('refresh'); }
  else if (e.ctrlKey && e.shiftKey && (e.key === 'C' || e.key === 'c')) { e.preventDefault(); send('copy'); }
});
</script>
</head>
<body>
<div>
<button type="button" onclick="send('copy')" aria-keyshortcuts="Control+Shift+C">Copy</button>
<button type="button" onclick="send('refresh')" aria-keyshortcuts="F5">Refresh</button>
<button type="button" onclick="send('close')" aria-keyshortcuts="Escape">Close</button>
</div>
<hr>
<main>
{summary}{body}</main>
</body>
</html>
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_lines_match_the_review() {
        let m = Matcher::new(&[Keyword::new("error", MatchType::Anywhere, 2)]);
        let o = Options::default();
        assert_eq!(remote_line("2026-09-02 22:11:03 - error: oops", None, &m, &o), Some(("error: oops".into(), Some(2))));
        assert_eq!(remote_line("PS> cargo build error", Some(1), &m, &o), Some(("PS> cargo build error".into(), Some(1))));
        assert_eq!(remote_line("\u{2500}\u{2500}\u{2500}", None, &m, &o), None);
        assert_eq!(remote_line("", None, &m, &o), Some((String::new(), None)));
        let no_blanks = Options { keep_blank_lines: false, ..Options::default() };
        assert_eq!(remote_line("  ", None, &m, &no_blanks), None);
        let keep_dates = Options { strip_timestamps: false, ..Options::default() };
        assert_eq!(remote_line("2026-09-02 ready", None, &m, &keep_dates), Some(("2026-09-02 ready".into(), None)));
    }

    #[test]
    fn keywords_match_ignoring_case() {
        let m = Matcher::new(&[
            Keyword::new("error", MatchType::Anywhere, 2),
            Keyword::new("fatal", MatchType::WholeWord, 1),
            Keyword::new("test*failed", MatchType::Wildcard, 3),
            Keyword::new(r"^\s*\d+ passed", MatchType::Regex, 4),
            Keyword::new(r"(?<=tool: )bash", MatchType::Regex, 5),
        ]);
        assert_eq!(m.level("tool: bash"), Some(5));
        assert_eq!(m.level("bash"), None);
        assert_eq!(m.level("ERROR: nope"), Some(2));
        assert_eq!(m.level("terrorist"), Some(2));
        assert_eq!(m.level("fatal error"), Some(1));
        assert_eq!(m.level("nonfatal"), None);
        assert_eq!(m.level("test_login ... FAILED"), Some(3));
        assert_eq!(m.level("  12 passed"), Some(4));
        assert_eq!(m.level("all good"), None);
    }

    #[test]
    fn termview_keywords_import_and_merge() {
        let json = "\u{feff}[\n\t{\"pattern\": \"error\", \"matchType\": 0, \"level\": 2, \"enabled\": true},\n\
            \t{\"pattern\": \"warning\", \"matchType\": 0, \"level\": 2, \"enabled\": true},\n\
            \t{\"pattern\": \"claude:\", \"matchType\": 0, \"level\": 1, \"enabled\": true},\n\
            \t{\"pattern\": \"(unclosed\", \"matchType\": 3, \"level\": 3},\n\
            \t{\"pattern\": \"t*d\", \"matchType\": 2, \"level\": 9, \"enabled\": false}\n]";
        let imported = parse_keywords(json).unwrap();
        assert_eq!(imported.keywords.len(), 4);
        assert_eq!(imported.skipped.len(), 1, "{:?}", imported.skipped);
        assert_eq!(imported.keywords[3], Keyword { pattern: "t*d".into(), match_type: MatchType::Wildcard, level: 6, enabled: false });

        let mut list = sample_keywords();
        let (added, changed) = merge_keywords(&mut list, &imported.keywords);
        assert_eq!((added, changed), (2, 1)); // claude: and t*d added; warning 3 -> 2
        assert_eq!(list.iter().find(|k| k.pattern == "warning").unwrap().level, 2);
        assert_eq!(list.len(), 5);

        // What is exported is read back the same.
        let again = parse_keywords(&export_keywords(&list)).unwrap();
        assert_eq!(again.keywords, list);
        // AccessTerm's own settings file works too.
        let settings = serde_json::json!({ "keywords": list }).to_string();
        assert_eq!(parse_keywords(&settings).unwrap().keywords, list);
        assert!(parse_keywords("nonsense").is_err());
    }

    /// The three keywords AccessTerm used to start with.
    fn sample_keywords() -> Vec<Keyword> {
        vec![
            Keyword::new("error", MatchType::Anywhere, 2),
            Keyword::new("failed", MatchType::Anywhere, 2),
            Keyword::new("warning", MatchType::Anywhere, 3),
        ]
    }

    #[test]
    fn drawing_is_stripped() {
        assert_eq!(strip_drawing("backing up... \u{2588}\u{2588}\u{2591}\u{2591} 4.13 GiB"), "backing up... 4.13 GiB");
        assert_eq!(strip_drawing("\u{256d}\u{2500}\u{2500}\u{2500}\u{256e}"), "");
        assert_eq!(strip_drawing("\u{2502} hello \u{2502}"), "hello");
        assert_eq!(strip_drawing("  [=====>    ] 50%"), "  50%");
        assert_eq!(strip_drawing("done [ ] and [...]"), "done [ ] and [...]");
        assert_eq!(strip_drawing("  plain"), "  plain");
    }

    #[test]
    fn links() {
        assert_eq!(linkify("see https://x.org/a."), "see <a href=\"https://x.org/a\">https://x.org/a</a>.");
        assert_eq!(linkify("(www.x.org)"), "(<a href=\"http://www.x.org\">www.x.org</a>)");
        assert_eq!(linkify("mail a@b.com now"), "mail <a href=\"mailto:a@b.com\">a@b.com</a> now");
        assert_eq!(linkify("git@github.com:me/repo"), "git@github.com:me/repo");
        assert_eq!(linkify("<b>"), "&lt;b&gt;");
    }

    #[test]
    fn page_has_command_and_keyword_headings() {
        let snapshot = Snapshot {
            source: "pwsh".into(),
            lines: vec!["PS> cargo build".into(), "compiling".into(), "error: oops <x>".into(), "\u{2500}\u{2500}\u{2500}".into(), "".into()],
            colors: vec![],
            commands: HashMap::from([(0, 1)]),
            sections: vec![],
        };
        let r = render(&snapshot, &sample_keywords(), &Options::default(), "noon");
        assert!(r.html.contains("<h1>PS&gt; cargo build</h1>"));
        // The last line is where the page opens.
        assert!(r.html.contains("<h2 id=\"last\" tabindex=\"-1\">error: oops &lt;x&gt;</h2>"));
        assert_eq!(r.html.matches("id=\"last\"").count(), 1);
        assert!(r.html.contains("<pre>\n\ncompiling</pre>"));
        let plain = Snapshot { source: "x".into(), lines: vec!["a".into(), "b".into(), "".into()], colors: vec![], commands: HashMap::new(), sections: vec![] };
        let r2 = render(&plain, &[], &Options::default(), "noon");
        assert!(r2.html.contains("<pre>\n\na\n<span id=\"last\" tabindex=\"-1\">b</span></pre>"), "{}", r2.html);
        assert_eq!(r.headings, 2);
        assert_eq!(r.lines, 3); // the blank line at the end is trimmed, as Termview does
        assert!(!r.text.contains('\u{2500}'));
    }

    /// A run of blank lines, and a rule between blank lines, read as one blank line.
    #[test]
    fn a_run_of_blank_lines_is_one() {
        let lines = ["a", "", "", "  ", "b", "", "\u{2500}\u{2500}\u{2500}", "", "c"];
        let snapshot = Snapshot { source: "x".into(), lines: lines.iter().map(|l| l.to_string()).collect(), colors: vec![], commands: HashMap::new(), sections: vec![] };
        let r = render(&snapshot, &[], &Options::default(), "noon");
        assert_eq!(r.text, "a\n\nb\n\nc\n", "{}", r.text);
    }

    #[test]
    fn commands_and_turns_are_sections_with_ends() {
        let turn = |lines, is_finished| Section { kind: SectionKind::Turn, lines, is_finished, exit_code: None };
        let snapshot = Snapshot {
            source: "claude".into(),
            lines: vec![
                "PS> claude".into(),
                "you: hello".into(),
                "claude: Hi there.".into(),
                "you: list files".into(),
                "tool: Bash(ls)".into(),
                "a.txt".into(),
                "claude: One file.".into(),
                "PS> git pul".into(),
                "not a git command".into(),
                "PS> ".into(),
            ],
            colors: vec![],
            commands: HashMap::from([(0, 1), (1, 1), (3, 1), (7, 1)]),
            sections: vec![
                Section { kind: SectionKind::Command, lines: 0..7, is_finished: true, exit_code: Some(0) },
                turn(1..3, true),
                turn(3..7, false),
                Section { kind: SectionKind::Command, lines: 7..9, is_finished: true, exit_code: Some(1) },
            ],
        };
        let r = render(&snapshot, &[], &Options::default(), "noon");
        let html = &r.html;
        let order = [
            r#"<section class="command" aria-label="Command 1">"#,
            "<h1>PS&gt; claude</h1>",
            r#"<section class="turn" aria-label="Turn 1">"#,
            "<h1>you: hello</h1>",
            "claude: Hi there.</pre>",
            "<p class=\"end\">End of turn 1.</p>\n</section>\n<hr>",
            r#"<section class="turn" aria-label="Turn 2">"#,
            "tool: Bash(ls)",
            "<p class=\"end\">Turn 2 has not finished.</p>\n</section>\n<hr>",
            "<p class=\"end\">End of command 1.</p>\n</section>\n<hr>",
            r#"<section class="command" aria-label="Command 2">"#,
            "<p class=\"end\">End of command 2, exit code 1.</p>",
        ];
        let mut at = 0;
        for piece in order {
            let found = html[at..].find(piece).unwrap_or_else(|| panic!("{piece} not after {at} in\n{html}"));
            at += found + piece.len();
        }
        // The prompt after the last command is outside every section.
        assert!(html[at..].contains("PS&gt;</span></pre>"), "{html}");
        assert_eq!(html.matches("<section").count(), html.matches("</section>").count());
        // Only commands and turns are headings: what Claude Code prints inside a turn is text,
        // unless a keyword says otherwise.
        assert_eq!(html.matches("<h1>").count(), 4);
        assert!(!html.contains("<h2>"));
        // Off, there are no sections, and the headings are the same.
        let off = Options { mark_sections: false, ..Options::default() };
        let r = render(&snapshot, &[], &off, "noon");
        assert!(!r.html.contains("<section") && !r.html.contains("End of"));
        assert_eq!(r.html.matches("<h1>").count(), 4);
    }

    #[test]
    fn colour_changes_get_a_separator() {
        let red = || Some("red".to_string());
        let snapshot = Snapshot {
            source: "x".into(),
            lines: ["PS> make", "start", "bad", "", "worse", "done"].map(String::from).to_vec(),
            colors: vec![Some("yellow".into()), None, red(), None, red(), None],
            commands: HashMap::from([(0, 1)]),
            sections: vec![],
        };
        // The page has one of its own, under the summary.
        let off = render(&snapshot, &[], &Options::default(), "now");
        assert_eq!(off.html.matches("<hr>").count(), 1);
        let on = render(&snapshot, &[], &Options { separate_colors: true, ..Options::default() }, "now");
        assert!(on.html.contains("start</pre>\n<hr>\n<pre>\n\nbad\n\nworse</pre>\n<hr>\n<pre>"), "{}", on.html);
        assert_eq!(on.html.matches("<hr>").count(), 3);
        assert_eq!(on.text, off.text);
    }
}
