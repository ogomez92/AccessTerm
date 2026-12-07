//! Output review: the transcript as a web page read in browse mode, after the NVDA add-on
//! Termview. Commands become level 1 headings, and so does each turn of a conversation inside
//! a command; lines a keyword matches become headings of the keyword's level. So H and 1 to 6
//! jump between commands and the lines that matter (errors, failures, warnings), the elements
//! list (NVDA+F7) lists them all, and Ctrl+F, say all and the rest of browse mode work over the
//! whole output.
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

/// The keywords offered the first time: the words that most often mark a line worth finding.
pub fn default_keywords() -> Vec<Keyword> {
    vec![
        Keyword::new("error", MatchType::Anywhere, 2),
        Keyword::new("failed", MatchType::Anywhere, 2),
        Keyword::new("warning", MatchType::Anywhere, 3),
    ]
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
    /// Line index to heading level, for commands and turns.
    pub commands: HashMap<usize, u8>,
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
}

impl Default for Options {
    fn default() -> Self {
        Options { strip_drawing: true, strip_timestamps: true, keep_blank_lines: true, show_line_numbers: false, max_lines: 0 }
    }
}

/// The lines as the page shows them, after Termview's order: drawing and timestamps out (a
/// line that was nothing else goes), blank lines at either end trimmed, blank lines dropped if
/// not wanted, and the oldest dropped past the limit. Each with its command heading level.
fn clean(snapshot: &Snapshot, options: &Options) -> (Vec<(String, Option<u8>)>, bool) {
    let mut lines: Vec<(String, Option<u8>)> = Vec::with_capacity(snapshot.lines.len());
    for (index, raw) in snapshot.lines.iter().enumerate() {
        let command = snapshot.commands.get(&index).copied();
        let mut line = raw.trim_end().to_string();
        if command.is_none() {
            if options.strip_drawing {
                line = strip_drawing(&line);
            }
            if options.strip_timestamps {
                line = crate::timestamps::strip(&line);
            }
            if line.trim().is_empty() && !raw.trim().is_empty() {
                continue;
            }
        }
        lines.push((line, command));
    }
    while lines.first().is_some_and(|(l, _)| l.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|(l, _)| l.trim().is_empty()) {
        lines.pop();
    }
    if !options.keep_blank_lines {
        lines.retain(|(l, _)| !l.trim().is_empty());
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

    for (number, (line, command)) in lines.iter().enumerate() {
        let shown = if options.show_line_numbers { format!("{:>width$}  {line}", number + 1) } else { line.clone() };
        text.push_str(&shown);
        text.push('\n');
        let level = match (*command, matcher.level(line)) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        match level {
            Some(level) if !line.trim().is_empty() => {
                flush(&mut body, &mut pending);
                headings += 1;
                body.push_str(&format!("<h{level}>{}</h{level}>\n", linkify(shown.trim())));
            }
            _ => pending.push(linkify(&shown)),
        }
    }
    flush(&mut body, &mut pending);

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
h1, h2, h3, h4, h5, h6 { font-family: Consolas, monospace; font-size: 1em; margin: 0.3em 0; white-space: pre-wrap; }
h1 { font-size: 1.15em; border-top: 1px solid; padding-top: 0.3em; }
</style>
<script>
function send(message) {
  if (window.accessterm && window.accessterm.postMessage) { window.accessterm.postMessage(message); }
  else if (window.chrome && window.chrome.webview) { window.chrome.webview.postMessage(message); }
}
document.addEventListener('keydown', function (e) {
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

        let mut list = default_keywords();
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
            commands: HashMap::from([(0, 1)]),
        };
        let r = render(&snapshot, &default_keywords(), &Options::default(), "noon");
        assert!(r.html.contains("<h1>PS&gt; cargo build</h1>"));
        assert!(r.html.contains("<h2>error: oops &lt;x&gt;</h2>"));
        assert!(r.html.contains("<pre>\n\ncompiling</pre>"));
        assert_eq!(r.headings, 2);
        assert_eq!(r.lines, 3); // the blank line at the end is trimmed, as Termview does
        assert!(!r.text.contains('\u{2500}'));
    }
}
