//! Dates, times and timestamps taken out of lines for the output review, ported from the NVDA
//! add-on Termview's timestamps.py. A log opens every line with a date and a time that differ
//! from the lines around it only in the seconds, and read aloud that comes before the message;
//! without it, a long log is quick to review. Only the review page is affected.
//!
//! The patterns stay clear of what merely looks like a time: a bare "1:30" may be a duration,
//! so a clock time alone needs seconds or am/pm; dotted numbers (1.2.34, 192.168.0.10) are
//! never dates; and a date glued to other text (build-2026-09-02.log) is left alone.

use std::sync::OnceLock;

use fancy_regex::Regex;

const YEAR: &str = r"(?:19|20)\d{2}";
const MONTH_NAME: &str = r"(?:Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec)[a-z]*\.?";
const DAY_NAME: &str = r"(?:Mon|Tue|Wed|Thu|Fri|Sat|Sun)[a-z]*\.?";
const DAY: &str = r"(?:[0-2]?\d|3[01])";
const CLOCK: &str = r"[0-2]?\d:[0-5]\d";
const SECONDS: &str = r"(?::[0-5]\d(?:[.,]\d{1,9})?)";
const MERIDIEM: &str = r"(?:[ \t]?[ap]\.?m\.?)";
const ZONE: &str = r"(?:[ \t]?(?:Z|UTC|GMT|[+-]\d{2}:?\d{2}))";
const NUMERIC_DATE: &str = r"\d{1,4}[/-]\d{1,2}[/-]\d{2,4}";
const UPTIME: &str = r"\[[ \t]*\d+\.\d{6}\][ \t]*";
const LEFT_GUARD: &str = r"(?<![\w/.-])";
const RIGHT_GUARD: &str = r"(?![\w/-])(?!\.\w)";

fn time_of_day() -> String {
    format!("{CLOCK}{SECONDS}?{MERIDIEM}?{ZONE}?")
}

fn standalone_time() -> String {
    format!("{CLOCK}(?:{SECONDS}{MERIDIEM}?|{MERIDIEM}){ZONE}?")
}

fn iso_date() -> String {
    format!(r"{YEAR}-\d{{2}}-\d{{2}}")
}

/// The formats, longest first, so that a date keeps the time after it.
fn patterns() -> Vec<String> {
    let tod = time_of_day();
    vec![
        // Wed Sep  2 22:11:03 2026: C's ctime and the Unix date command.
        format!(r"{DAY_NAME}[ \t]+{MONTH_NAME}[ \t]+{DAY}[ \t]+{tod}[ \t]+{YEAR}"),
        // Wed, 02 Sep 2026 22:11:03 GMT: RFC 2822, HTTP headers, Windows event logs.
        format!(r"{DAY_NAME},?[ \t]+{DAY}[ \t]+{MONTH_NAME}[ \t]+{YEAR}(?:,?[ \t]+{tod})?"),
        // 02/Sep/2026:22:11:03 +0200: the common log format of Apache and IIS.
        format!(r"{DAY}/{MONTH_NAME}/{YEAR}:{tod}"),
        // Sep  2 22:11:03: syslog, journalctl, the date column of ls and dir.
        format!(r"{MONTH_NAME}[ \t]+{DAY}[ \t]+{tod}"),
        // Sep 2, 2026 and 2 Sep 2026, with or without a time.
        format!(r"{MONTH_NAME}[ \t]+{DAY},?[ \t]+{YEAR}(?:,?[ \t]+{tod})?"),
        format!(r"{DAY}[ \t]+{MONTH_NAME}[ \t]+{YEAR}(?:,?[ \t]+{tod})?"),
        // 2026-09-02T22:11:03.123Z: ISO 8601, and the Python and Java logging defaults.
        format!(r"{}(?:[T \t]{tod})?", iso_date()),
        // 09/02/2026 10:11:03 PM: Windows, and 2026/09/02 22:11:03 from Go's log package.
        format!(r"{NUMERIC_DATE}(?:,?[ \t]+{tod})?"),
        // 22:11:03,123 on its own.
        standalone_time(),
    ]
}

fn timestamp() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        let core = patterns().join("|");
        // Bracketed forms first, so a wrapped timestamp takes its brackets with it.
        let mut wrapped: Vec<String> =
            [(r"\[", r"\]"), (r"\(", r"\)"), ("<", ">")].iter().map(|(open, close)| format!(r"{open}[ \t]*(?:{core})[ \t]*{close}")).collect();
        wrapped.push(core);
        let alternatives = wrapped.join("|");
        Regex::new(&format!(r"(?i){UPTIME}|[ \t]*{LEFT_GUARD}(?:{alternatives}){RIGHT_GUARD}[ \t]*")).expect("timestamp pattern")
    })
}

/// The punctuation left at the start of a line once its leading timestamp is gone, as in
/// "2026-09-02 22:11:03 - INFO - ready". A longer run (a banner's ---) is kept.
fn leading_separator() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[-–—|:>]{1,2}[ \t]+").unwrap())
}

/// A line without the dates and times in it, its indentation kept. Empty when the line was
/// nothing but a timestamp.
pub fn strip(line: &str) -> String {
    if !line.chars().any(|c| c.is_ascii_digit()) {
        return line.to_string();
    }
    let indent_len = line.len() - line.trim_start().len();
    let (indent, body) = line.split_at(indent_len);
    let re = timestamp();
    let stripped = re.replace_all(body, " ");
    if stripped == body {
        return line.to_string();
    }
    let mut stripped = stripped.into_owned();
    if re.find(body).ok().flatten().is_some_and(|m| m.start() == 0) {
        let rest = stripped.trim_start().to_string();
        stripped = leading_separator().replace(&rest, "").into_owned();
    }
    let body = stripped.trim();
    if body.is_empty() { String::new() } else { format!("{indent}{body}") }
}

#[cfg(test)]
mod tests {
    use super::strip;

    #[test]
    fn logs_lose_their_clocks() {
        assert_eq!(strip("2026-09-02T22:11:03.123Z INFO ready"), "INFO ready");
        assert_eq!(strip("2026-09-02 22:11:03,456 - INFO - ready"), "INFO - ready");
        assert_eq!(strip("Sep  2 22:11:03 host sshd[1]: accepted"), "host sshd[1]: accepted");
        assert_eq!(strip("[22:11:03] build done"), "build done");
        assert_eq!(strip("[ 12.345678] usb 1-1: new device"), "usb 1-1: new device");
        assert_eq!(strip("  09/02/2026 10:11:03 PM started"), "  started");
        assert_eq!(strip("Wed, 02 Sep 2026 22:11:03 GMT"), "");
        assert_eq!(strip("-a---          03/12/2026    11:03            826 hosts"), "-a--- 826 hosts");
    }

    #[test]
    fn what_only_looks_like_a_time_stays() {
        for kept in ["took 1:30", "version 1.2.34", "ping 192.168.0.10", "build-2026-09-02.log", "no digits here"] {
            assert_eq!(strip(kept), kept);
        }
    }
}
