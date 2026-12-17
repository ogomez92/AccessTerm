//! Remote access: every terminal of this AccessTerm, from a browser on another computer or a
//! phone, read and typed into as if sitting in front of it.
//!
//! Off by default, and dangerous when on -- whoever signs in has a shell -- so it is guarded:
//! - It listens only on the network adapters chosen in Settings (VPNs such as Tailscale by
//!   default), never on every interface.
//! - Everything goes over TLS, with a certificate AccessTerm makes for itself (its
//!   fingerprint is in Settings, to check against what the browser shows) or one of your own.
//! - A user name and password, stored only as a PBKDF2 hash; repeated failures lock the
//!   address out, for longer each time. Each sign-in and each failure is spoken here.
//! - Sessions are a random token in a Secure, HttpOnly, SameSite=Strict cookie; the page and
//!   its socket refuse other origins, and the page runs no inline script.
//!
//! The parts:
//! - `server`: the HTTPS and WebSocket server, on threads of its own.
//! - `auth`: passwords, sessions and lockouts.
//! - `net`: the network adapters.
//! - `cert`: the certificate.
//! - this module: the hub between the UI thread, which owns the terminals, and the
//!   connections. `sync`, called from the windows' timer, mirrors each watched terminal's
//!   transcript to the browsers as line changes, passes on what would be spoken, and hands
//!   the terminals what the browsers typed.

pub mod auth;
pub mod cert;
pub mod net;
pub mod server;

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::tab::Tab;

/// A key a browser sent: a name ("Up", "Enter", "F5", or a single character) and modifiers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RemoteKey {
    pub key: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

/// What a browser asks a terminal to do.
#[derive(Debug)]
pub enum Action {
    /// A command line, sent with Enter, as if typed on the command line.
    Line(String),
    /// Characters straight to the program, without Enter.
    Text(String),
    /// A paste straight to the program.
    Paste(String),
    Key(RemoteKey),
    /// The command line typed in the browser and its caret (in characters), to complete as
    /// Tab completes on the command line here.
    Complete { text: String, cursor: usize },
}

#[derive(Debug)]
pub enum Inbound {
    Tab { tab: u64, action: Action },
    NewTab,
}

/// Messages a browser may fall behind by before it is let go: a phone gone to sleep does not
/// make AccessTerm keep everything for it.
pub const CLIENT_QUEUE: usize = 2048;
/// What browsers may have waiting for the terminals, in all.
const INBOX_BYTES: usize = 8 << 20;

struct Client {
    tx: SyncSender<String>,
    watching: Option<u64>,
    /// Needs the whole of the terminal it watches, not just what changed.
    needs_snapshot: bool,
}

/// What a browser has been sent of one terminal, so only changes go next time.
#[derive(Default)]
struct Mirror {
    epoch: u64,
    generation: u64,
    /// Lines trimmed off the front before `lines[0]`: line numbers sent are absolute.
    base: u64,
    /// The transcript's lines as they were...
    lines: Vec<String>,
    /// ...the heading level each had as a command or turn...
    heads: Vec<Option<u8>>,
    /// ...and each as sent, after the output review (see `shown_line`).
    shown: Vec<serde_json::Value>,
    /// The review settings the lines were shown with: when they change, all is sent again.
    render_key: String,
    sections: Vec<serde_json::Value>,
    /// The lines a separator goes before, where the colour changes: absolute numbers.
    breaks: BTreeSet<u64>,
    screen: Option<Vec<String>>,
    state: String,
    state_checked: Option<Instant>,
}

#[derive(Default)]
pub struct Hub {
    next_client: u64,
    clients: HashMap<u64, Client>,
    mirrors: HashMap<u64, Mirror>,
    tabs_json: String,
    inbox: Vec<Inbound>,
    inbox_bytes: usize,
    /// Said aloud on this computer: sign-ins, failures, problems.
    notices: Vec<String>,
}

impl Hub {
    pub fn add_client(&mut self, tx: SyncSender<String>) -> u64 {
        self.next_client += 1;
        let id = self.next_client;
        if !self.tabs_json.is_empty() {
            let _ = tx.try_send(self.tabs_json.clone());
        }
        self.clients.insert(id, Client { tx, watching: None, needs_snapshot: false });
        id
    }

    pub fn remove_client(&mut self, id: u64) {
        self.clients.remove(&id);
    }

    pub fn watch(&mut self, client: u64, tab: u64) {
        if let Some(c) = self.clients.get_mut(&client) {
            c.watching = Some(tab);
            c.needs_snapshot = true;
        }
    }

    pub fn push(&mut self, inbound: Inbound) {
        // A browser that floods actions is not let pile them up without bound.
        let size = match &inbound {
            Inbound::Tab { action: Action::Line(t) | Action::Text(t) | Action::Paste(t) | Action::Complete { text: t, .. }, .. } => t.len(),
            _ => 64,
        };
        if self.inbox.len() < 1000 && self.inbox_bytes + size <= INBOX_BYTES {
            self.inbox_bytes += size;
            self.inbox.push(inbound);
        }
    }

    pub fn notice(&mut self, text: String) {
        if self.notices.len() < 20 {
            self.notices.push(text);
        }
    }

    pub fn disconnect_all(&mut self) {
        self.clients.clear();
    }

    /// Sends to every client `which` picks; one that has fallen too far behind, or gone, is
    /// let go (its connection sees the channel close, and ends).
    fn deliver(&mut self, which: impl Fn(&Client) -> bool, message: &str) {
        let mut gone = Vec::new();
        for (id, client) in self.clients.iter() {
            if which(client) {
                if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = client.tx.try_send(message.to_string()) {
                    gone.push(*id);
                }
            }
        }
        for id in gone {
            self.clients.remove(&id);
        }
    }

    fn send_to_watchers(&mut self, tab: u64, message: &str, skip_snapshot: bool) {
        self.deliver(|c| c.watching == Some(tab) && !(skip_snapshot && c.needs_snapshot), message);
    }
}

/// Everything the UI thread and the server threads share.
pub struct Shared {
    pub hub: Mutex<Hub>,
    pub auth: Mutex<auth::Auth>,
    /// The running configuration; None while remote access is off.
    pub config: Mutex<Option<Arc<server::Config>>>,
    /// Bumped at every configure, so listeners and connections of an older one stop.
    pub generation: std::sync::atomic::AtomicU64,
    /// Where it is listening, and what went wrong, for Settings and Help.
    pub status: Mutex<Vec<String>>,
}

pub fn shared() -> &'static Arc<Shared> {
    static SHARED: OnceLock<Arc<Shared>> = OnceLock::new();
    SHARED.get_or_init(|| {
        Arc::new(Shared {
            hub: Mutex::new(Hub::default()),
            auth: Mutex::new(auth::Auth::default()),
            config: Mutex::new(None),
            generation: std::sync::atomic::AtomicU64::new(0),
            status: Mutex::new(Vec::new()),
        })
    })
}

/// Starts, restarts or stops remote access to match the settings. Called at start and
/// whenever Settings is closed with OK. Returns a problem to report, if any.
pub fn configure() -> Option<String> {
    let s = crate::settings::get().remote;
    let shared = shared();
    let generation = shared.generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    if !s.enabled {
        *shared.config.lock().unwrap() = None;
        shared.hub.lock().unwrap().disconnect_all();
        shared.auth.lock().unwrap().revoke_all();
        shared.status.lock().unwrap().clear();
        return None;
    }
    let problem = if s.username.trim().is_empty() || s.password_hash.is_empty() {
        Some("Remote access is on but has no user name and password. Set them in File > Settings > Remote.".to_string())
    } else if s.interfaces.is_empty() {
        Some("Remote access is on but no network adapter is chosen to listen on. Choose one in File > Settings > Remote.".to_string())
    } else {
        None
    };
    if let Some(problem) = problem {
        *shared.config.lock().unwrap() = None;
        *shared.status.lock().unwrap() = vec![problem.clone()];
        return Some(problem);
    }
    let tls = match cert::server_config(&s.cert_file, &s.key_file, &s.interfaces) {
        Ok(tls) => tls,
        Err(e) => {
            let problem = format!("Remote access could not start: {e}");
            *shared.config.lock().unwrap() = None;
            *shared.status.lock().unwrap() = vec![problem.clone()];
            return Some(problem);
        }
    };
    let config = Arc::new(server::Config {
        username: s.username.trim().to_string(),
        password_hash: s.password_hash.clone(),
        port: s.port,
        interfaces: s.interfaces.clone(),
        tls,
        generation,
    });
    // A change of who may sign in ends every session.
    let previous = shared.config.lock().unwrap().replace(config.clone());
    let credentials_changed = previous.map(|p| p.username != config.username || p.password_hash != config.password_hash).unwrap_or(true);
    if credentials_changed {
        shared.auth.lock().unwrap().revoke_all();
        shared.hub.lock().unwrap().disconnect_all();
    }
    server::ensure_supervisor();
    None
}

/// The addresses a browser can open, and any problems, as Settings and Help list them.
pub fn status_lines() -> Vec<String> {
    shared().status.lock().map(|s| s.clone()).unwrap_or_default()
}

/// One terminal as `sync` sees it: where it is, and the terminal itself.
pub struct TabRef {
    pub window: usize,
    pub index: usize,
    pub selected: bool,
    pub tab: Rc<RefCell<Tab>>,
}

/// The output review's settings, for showing lines on the remote page as the review does:
/// the same lines left out, drawing and timestamps taken out, and the same headings.
struct Render {
    key: String,
    options: crate::review::Options,
    matcher: crate::review::Matcher,
    settings: crate::settings::Settings,
}

thread_local! {
    static RENDER: RefCell<Option<Rc<Render>>> = const { RefCell::new(None) };
}

/// The review's settings as they are now; the keywords are compiled again only when they
/// changed.
fn render_settings() -> Rc<Render> {
    let settings = crate::settings::get();
    let key = json!({
        "keywords": settings.keywords,
        "drawing": settings.review_strip_drawing,
        "timestamps": settings.review_strip_timestamps,
        "blank": settings.review_keep_blank_lines,
        "command": settings.review_command_level,
        "turn": settings.review_turn_level,
        "colors": settings.review_separate_colors,
    })
    .to_string();
    RENDER.with(|r| {
        let mut r = r.borrow_mut();
        if let Some(current) = r.as_ref().filter(|c| c.key == key) {
            return current.clone();
        }
        let render = Rc::new(Render {
            options: crate::review::Options::from_settings(&settings),
            matcher: crate::review::Matcher::new(&settings.keywords),
            key,
            settings,
        });
        *r = Some(render.clone());
        render
    })
}

/// A line as the page gets it: null when the review leaves it out, its text, or its text
/// and heading level as [text, level]. As on the review page, a blank line right after
/// another (or at the very start) is left out: a run of them says no more than one.
/// `blank_before` says whether the last line shown before this one was blank, and is
/// brought up to date.
fn shown_line(raw: &str, head: Option<u8>, render: &Render, blank_before: &mut bool) -> serde_json::Value {
    let shown = match crate::review::remote_line(raw, head, &render.matcher, &render.options) {
        None => return serde_json::Value::Null,
        Some((text, None)) => json!(text),
        Some((text, Some(level))) => json!([text, level]),
    };
    let blank = shown.as_str().is_some_and(|text| text.trim().is_empty());
    if blank && *blank_before {
        return serde_json::Value::Null;
    }
    *blank_before = blank;
    shown
}

/// Whether the last line shown before line `index` is blank, or there is none.
fn blank_before(shown: &[serde_json::Value], index: usize) -> bool {
    shown[..index.min(shown.len())].iter().rev().find(|v| !v.is_null()).is_none_or(|v| v.as_str().is_some_and(|t| t.trim().is_empty()))
}

/// How often the input mode of a watched terminal is looked at (see console_mode.rs).
const STATE_INTERVAL: Duration = Duration::from_millis(250);

/// The UI thread's side of the hub, called from the windows' timer: what the browsers sent is
/// done, and what changed in the terminals they watch is sent to them. Returns the number of
/// new tabs asked for, and the notices to speak.
pub fn sync(tabs: &[TabRef]) -> (usize, Vec<String>) {
    let shared = shared();
    let Ok(mut hub) = shared.hub.lock() else { return (0, vec![]) };
    let notices = std::mem::take(&mut hub.notices);
    if hub.clients.is_empty() && hub.inbox.is_empty() {
        hub.mirrors.clear();
        for t in tabs {
            if let Ok(mut tab) = t.tab.try_borrow_mut() {
                tab.remote_watched = false;
                tab.remote_speech.clear();
            }
        }
        return (0, notices);
    }

    // The list of terminals, sent whenever it changes.
    let list: Vec<serde_json::Value> = tabs
        .iter()
        .filter_map(|t| {
            let tab = t.tab.try_borrow().ok()?;
            Some(json!({
                "id": tab.id,
                "title": tab.title,
                "window": t.window + 1,
                "index": t.index + 1,
                "selected": t.selected,
                "busy": tab.is_busy(),
                "exited": tab.exited,
            }))
        })
        .collect();
    let tabs_json = json!({ "t": "tabs", "tabs": list }).to_string();
    if tabs_json != hub.tabs_json {
        hub.deliver(|_| true, &tabs_json);
        hub.tabs_json = tabs_json;
    }

    // What the browsers asked for.
    let inbox = std::mem::take(&mut hub.inbox);
    hub.inbox_bytes = 0;
    let mut new_tabs = 0;
    for inbound in inbox {
        match inbound {
            Inbound::NewTab => new_tabs += 1,
            Inbound::Tab { tab, action } => {
                if let Some(t) = tabs.iter().find(|t| t.tab.try_borrow().map(|x| x.id == tab).unwrap_or(false)) {
                    if let Ok(mut t) = t.tab.try_borrow_mut() {
                        t.remote_action(action);
                    }
                }
            }
        }
    }

    // What changed in the watched terminals.
    let render = render_settings();
    let watched: std::collections::HashSet<u64> = hub.clients.values().filter_map(|c| c.watching).collect();
    hub.mirrors.retain(|id, _| watched.contains(id));
    let now = Instant::now();
    for t in tabs {
        let Ok(mut tab) = t.tab.try_borrow_mut() else { continue };
        tab.remote_watched = watched.contains(&tab.id);
        if !tab.remote_watched {
            tab.remote_speech.clear();
            continue;
        }
        let id = tab.id;
        let needs_snapshot = hub.clients.values().any(|c| c.watching == Some(id) && c.needs_snapshot);
        let mirror_missing = !hub.mirrors.contains_key(&id);
        let epoch_changed = hub.mirrors.get(&id).is_some_and(|m| m.epoch != tab.transcript_epoch || m.render_key != render.key);
        if mirror_missing || epoch_changed {
            hub.mirrors.insert(id, snapshot_mirror(&tab, &render));
            let message = snapshot_message(&tab, &hub.mirrors[&id]);
            hub.send_to_watchers(id, &message, false);
            for client in hub.clients.values_mut() {
                if client.watching == Some(id) {
                    client.needs_snapshot = false;
                }
            }
        } else {
            let messages = {
                let mirror = hub.mirrors.get_mut(&id).unwrap();
                diff(&tab, mirror, &render)
            };
            for message in messages {
                hub.send_to_watchers(id, &message, true);
            }
            if needs_snapshot {
                let message = snapshot_message(&tab, &hub.mirrors[&id]);
                hub.deliver(|c| c.watching == Some(id) && c.needs_snapshot, &message);
                for client in hub.clients.values_mut() {
                    if client.watching == Some(id) {
                        client.needs_snapshot = false;
                    }
                }
            }
        }

        // A browser that just got the whole terminal gets its state too, now.
        if mirror_missing || epoch_changed || needs_snapshot {
            if let Some(mirror) = hub.mirrors.get_mut(&id) {
                mirror.state.clear();
                mirror.state_checked = None;
            }
        }

        // Whether it is reading keys or lines, and whether a program is running.
        let due = hub.mirrors[&id].state_checked.is_none_or(|at| now.duration_since(at) >= STATE_INTERVAL);
        if due {
            let state = json!({
                "t": "state",
                "tab": id,
                "running": tab.program_running(),
                "keys": tab.wants_keys(),
                "full_screen": tab.screen().is_some(),
                "exited": tab.exited,
            })
            .to_string();
            let mirror = hub.mirrors.get_mut(&id).unwrap();
            mirror.state_checked = Some(now);
            if mirror.state != state {
                mirror.state = state.clone();
                hub.send_to_watchers(id, &state, false);
            }
        }

        // A completion asked for from a browser, answered.
        if let Some(completed) = tab.remote_completed.take() {
            let mut message = completed;
            message["t"] = json!("completed");
            message["tab"] = json!(id);
            hub.send_to_watchers(id, &message.to_string(), false);
        }

        let speech = std::mem::take(&mut tab.remote_speech);
        if !speech.is_empty() {
            let message = json!({ "t": "speak", "tab": id, "lines": speech }).to_string();
            hub.send_to_watchers(id, &message, false);
        }
    }
    (new_tabs, notices)
}

/// Each command, and each turn inside one, as the page makes it a region: its name, its
/// first line and, once it is over, the line after its last and what is said there. Line
/// numbers are absolute, as the lines' are. A section still going has no end, so it is not
/// sent again with every line of output.
fn sections(tab: &Tab) -> Vec<serde_json::Value> {
    let sections = tab.sections();
    let numbers = crate::review::section_numbers(&sections);
    let at = |line: usize| line as u64 + tab.lines_trimmed;
    sections
        .iter()
        .zip(numbers)
        .map(|(section, number)| {
            let kind = match section.kind {
                crate::review::SectionKind::Command => "command",
                crate::review::SectionKind::Turn => "turn",
            };
            let over = section.is_finished;
            json!({
                "kind": kind,
                "start": at(section.lines.start),
                "end": over.then(|| at(section.lines.end)),
                "name": crate::review::name_of(section, number),
                "end_text": over.then(|| crate::review::end_of(section, number)),
            })
        })
        .collect()
}

/// The lines that get a separator before them, as in the output review: where the colour
/// changes, if the review's settings ask for it. Lines the page leaves out do not count.
fn color_breaks(shown: &[serde_json::Value], heads: &[Option<u8>], colors: &[Option<String>], base: u64, options: &crate::review::Options) -> BTreeSet<u64> {
    let mut breaks = BTreeSet::new();
    if !options.separate_colors {
        return breaks;
    }
    let mut changes = crate::review::ColorChanges::default();
    for (i, value) in shown.iter().enumerate() {
        let text = value.as_str().or_else(|| value.get(0).and_then(|t| t.as_str())).unwrap_or("");
        let is_command = heads.get(i).is_some_and(Option::is_some);
        if changes.at(text, is_command, colors.get(i).and_then(Option::as_ref)) {
            breaks.insert(base + i as u64);
        }
    }
    breaks
}

fn snapshot_mirror(tab: &Tab, render: &Render) -> Mirror {
    let lines = tab.session.transcript.lines.clone();
    let headings = tab.review_headings(&render.settings);
    let heads: Vec<Option<u8>> = (0..lines.len()).map(|i| headings.get(&i).copied()).collect();
    let mut blank = true;
    let shown: Vec<serde_json::Value> = lines.iter().zip(&heads).map(|(line, head)| shown_line(line, *head, render, &mut blank)).collect();
    let breaks = color_breaks(&shown, &heads, &tab.session.transcript.colors, tab.lines_trimmed, &render.options);
    Mirror {
        epoch: tab.transcript_epoch,
        generation: tab.remote_generation,
        base: tab.lines_trimmed,
        lines,
        heads,
        shown,
        render_key: render.key.clone(),
        sections: sections(tab),
        breaks,
        screen: tab.screen().cloned(),
        state: String::new(),
        state_checked: None,
    }
}

fn snapshot_message(tab: &Tab, mirror: &Mirror) -> String {
    json!({
        "t": "reset",
        "tab": tab.id,
        "title": tab.title,
        "base": mirror.base,
        "lines": mirror.shown,
        "sections": mirror.sections,
        "breaks": mirror.breaks,
        "screen": mirror.screen,
    })
    .to_string()
}

/// The messages that bring a browser's copy of the terminal up to date with it.
fn diff(tab: &Tab, mirror: &mut Mirror, render: &Render) -> Vec<String> {
    let mut out = Vec::new();
    if mirror.generation == tab.remote_generation {
        return out;
    }
    mirror.generation = tab.remote_generation;
    let id = tab.id;
    let current = &tab.session.transcript.lines;

    let trimmed = tab.lines_trimmed;
    if trimmed > mirror.base {
        let drop = ((trimmed - mirror.base) as usize).min(mirror.lines.len());
        mirror.lines.drain(..drop);
        mirror.heads.drain(..drop);
        mirror.shown.drain(..drop);
        mirror.base = trimmed;
        out.push(json!({ "t": "trim", "tab": id, "base": trimmed }).to_string());
    }
    if current.len() < mirror.lines.len() {
        // Blank lines went from the end (a clear changes the epoch instead, and is sent whole).
        let keep = current.len();
        mirror.lines.truncate(keep);
        mirror.heads.truncate(keep);
        mirror.shown.truncate(keep);
        out.push(json!({ "t": "cut", "tab": id, "at": mirror.base + keep as u64 }).to_string());
    }
    // A line is shown again when it changed, or became a command or stopped being one; and
    // so is a blank line after it, which shows or not by what is above it.
    let headings = tab.review_headings(&render.settings);
    let from = mirror.lines.len();
    // The lines that changed or are new: an empty range when none did.
    let mut changed = if current.len() > from { from..current.len() } else { usize::MAX..0 };
    for (i, new) in current.iter().enumerate().take(from) {
        let head = headings.get(&i).copied();
        if mirror.lines[i] != *new || mirror.heads[i] != head {
            mirror.lines[i] = new.clone();
            mirror.heads[i] = head;
            changed.start = changed.start.min(i);
            changed.end = changed.end.max(i + 1);
        }
    }
    for (k, line) in current[from..].iter().enumerate() {
        mirror.lines.push(line.clone());
        mirror.heads.push(headings.get(&(from + k)).copied());
    }
    let mut set = Vec::new();
    let mut appended = Vec::new();
    if changed.start < changed.end {
        let mut blank = blank_before(&mirror.shown, changed.start);
        for i in changed.start..mirror.lines.len() {
            let shown = shown_line(&mirror.lines[i], mirror.heads[i], render, &mut blank);
            if i >= from {
                appended.push(shown);
                continue;
            }
            let same = shown == mirror.shown[i];
            if !same {
                set.push(json!([mirror.base + i as u64, shown.clone()]));
            }
            // Past the lines that changed, a line with text showing as before: what comes after
            // it shows as it did.
            let text = !shown.is_null() && !shown.as_str().is_some_and(|t| t.trim().is_empty());
            mirror.shown[i] = shown;
            if same && text && i >= changed.end {
                break;
            }
        }
    }
    if !set.is_empty() || !appended.is_empty() {
        let at = mirror.base + from as u64;
        out.push(json!({ "t": "lines", "tab": id, "set": set, "at": at, "append": appended }).to_string());
        mirror.shown.extend(appended);
    }
    let sections = sections(tab);
    if sections != mirror.sections {
        out.push(json!({ "t": "sections", "tab": id, "sections": sections }).to_string());
        mirror.sections = sections;
    }
    let breaks = color_breaks(&mirror.shown, &mirror.heads, &tab.session.transcript.colors, mirror.base, &render.options);
    if breaks != mirror.breaks {
        let add: Vec<&u64> = breaks.difference(&mirror.breaks).collect();
        let remove: Vec<&u64> = mirror.breaks.difference(&breaks).collect();
        out.push(json!({ "t": "breaks", "tab": id, "add": add, "remove": remove }).to_string());
        mirror.breaks = breaks;
    }

    let screen = tab.screen().cloned();
    if screen != mirror.screen {
        out.push(json!({ "t": "screen", "tab": id, "screen": screen }).to_string());
        mirror.screen = screen;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_changes_break_as_in_the_review() {
        let shown = [json!(["PS> make", 1]), json!("start"), json!(["bad", 2]), json!(null), json!("worse"), json!("done")];
        let heads = [Some(1), None, None, None, None, None];
        let red = || Some("red".to_string());
        let colors = [Some("yellow".to_string()), None, red(), Some("blue".to_string()), red(), None];
        let on = crate::review::Options { separate_colors: true, ..Default::default() };
        assert_eq!(color_breaks(&shown, &heads, &colors, 10, &on).into_iter().collect::<Vec<_>>(), [12, 15]);
        assert!(color_breaks(&shown, &heads, &colors, 10, &Default::default()).is_empty());
    }
}
