//! Windows, tabs and menus. Each window holds a tab control of terminals; File > New Window
//! opens another window and File > New Tab another terminal in this one. Only the terminal in
//! front speaks; a background one records in silence and keeps only its bell.
//!
//! The app's own shortcuts are the key bindings in keymap.rs; File > Settings changes them.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use wxdragon::prelude::*;

use wxdragon::event::{WebViewEventData, WebViewEvents};
use wxdragon::widgets::WebView;

use crate::keymap;
use crate::narrator::Indentation;
use crate::review;
use crate::settings;
use crate::settings_dialog::{self, REPEAT_CHOICES};
use crate::shell;
use crate::speech;
use crate::tab::{CursorUnit, Tab};

pub fn is_dark() -> bool {
    wxdragon::is_system_dark_mode()
}

mod id {
    pub const NEW_WINDOW: i32 = 5001;
    pub const NEW_TAB: i32 = 5002;
    pub const CLOSE_TAB: i32 = 5003;
    pub const CLOSE_WINDOW: i32 = 5004;
    pub const EXIT: i32 = 5005;
    pub const COPY: i32 = 5010;
    pub const PASTE: i32 = 5011;
    pub const SELECT_ALL: i32 = 5012;
    pub const FIND: i32 = 5013;
    pub const FIND_NEXT: i32 = 5014;
    pub const FIND_PREVIOUS: i32 = 5015;
    pub const COPY_ALL: i32 = 5016;
    pub const FOCUS_TRANSCRIPT: i32 = 5020;
    pub const FOCUS_COMMAND: i32 = 5021;
    pub const GO_TO_END: i32 = 5023;
    pub const PREVIOUS_COMMAND: i32 = 5024;
    pub const NEXT_COMMAND: i32 = 5025;
    pub const PREVIOUS_MESSAGE: i32 = 5027;
    pub const NEXT_MESSAGE: i32 = 5022;
    pub const COPY_OUTPUT: i32 = 5026;
    pub const SPEAK_OUTPUT: i32 = 5028;
    pub const VI_MODE: i32 = 5029;
    pub const TRACK_CURSOR: i32 = 5030;
    pub const SPEAK_SYMBOLS: i32 = 5031;
    pub const SPEAK_BELL: i32 = 5032;
    pub const INDENT_OFF: i32 = 5033;
    pub const INDENT_TONES: i32 = 5034;
    pub const INDENT_SPOKEN: i32 = 5035;
    pub const SHOW_COLORS: i32 = 5036;
    pub const READ_WORD: i32 = 5040;
    pub const READ_CHARACTER: i32 = 5041;
    pub const REPEAT_LAST: i32 = 5042;
    pub const READ_CURSOR_LINE: i32 = 5043;
    pub const INTERRUPT: i32 = 5050;
    pub const SEND_ESCAPE: i32 = 5051;
    pub const SEND_SHIFT_TAB: i32 = 5052;
    pub const NEXT_TAB: i32 = 5060;
    pub const PREVIOUS_TAB: i32 = 5061;
    pub const HELP: i32 = 5070;
    pub const ABOUT: i32 = 5071;
    pub const SETTINGS: i32 = 5072;
    pub const CLEAR_TRANSCRIPT: i32 = 5073;
    pub const REVIEW_OUTPUT: i32 = 5074;
    pub const REMOTE_ACCESS: i32 = 5075;
    /// Read Recent Line: RECENT_BASE + n, n from 1 to 10.
    pub const RECENT_BASE: i32 = 5300;
    /// Count Repeated Symbols: REPEAT_BASE + threshold.
    pub const REPEAT_BASE: i32 = 5100;
    /// Shell choices: SHELL_BASE + index into available_shells.
    pub const SHELL_BASE: i32 = 5200;
}

pub struct TermWindow {
    pub frame: Frame,
    notebook: Notebook,
    tabs: RefCell<Vec<Rc<RefCell<Tab>>>>,
    hwnd: isize,
    _timer: Timer<Frame>,
    /// Set when a terminal should get focus once the window is really in front. Windows
    /// activates a new window after we ask for focus, and wxWidgets then hands focus to what
    /// it last remembered -- at first, the tab bar -- so the tick puts it back.
    focus_pending: std::cell::Cell<bool>,
}

thread_local! {
    static WINDOWS: RefCell<Vec<Rc<TermWindow>>> = const { RefCell::new(Vec::new()) };
}

fn windows() -> Vec<Rc<TermWindow>> {
    WINDOWS.with(|w| w.borrow().clone())
}

thread_local! {
    /// What the command line asked for, kept for the next terminal opened: the first of the
    /// first window, or one another launch asked for.
    static FIRST_LAUNCH: RefCell<Option<crate::launch::Launch>> = const { RefCell::new(None) };
    /// The window last activated: where tabs asked for from outside go.
    static LAST_ACTIVE: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    /// When the work shared by all windows last ran (see `global_tick`).
    static LAST_GLOBAL_TICK: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

pub fn start(launch: crate::launch::Launch) {
    if let Some(app) = wxdragon::get_app_instance() {
        app.set_exit_on_frame_delete(false);
    }
    FIRST_LAUNCH.with(|l| *l.borrow_mut() = Some(launch));
    open_window(None);
    if let Some(problem) = crate::remote::configure() {
        speech::speak(&problem, false);
    }
}

/// The window in front, or the one last in front.
fn front_window() -> Option<Rc<TermWindow>> {
    let all = windows();
    let last = LAST_ACTIVE.with(|l| l.get());
    all.iter().find(|w| w.hwnd == last).cloned().or_else(|| all.last().cloned())
}

/// Brings a window to the front, restored if it was minimized.
fn bring_to_front(window: &TermWindow) {
    if window.frame.is_iconized() {
        window.frame.iconize(false);
    }
    window.frame.show(true);
    window.frame.raise();
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(window.hwnd as _);
    }
}

/// Work for all windows together, run from whichever window's timer comes first: launches
/// forwarded from another copy of AccessTerm, and remote access.
fn global_tick() {
    let now = Instant::now();
    let due = LAST_GLOBAL_TICK.with(|t| {
        let due = t.get().is_none_or(|last| now.duration_since(last) >= std::time::Duration::from_millis(30));
        if due {
            t.set(Some(now));
        }
        due
    });
    if !due {
        return;
    }
    for request in crate::single_instance::take_requests() {
        let Some(window) = front_window() else { break };
        FIRST_LAUNCH.with(|l| *l.borrow_mut() = Some(request.into_launch()));
        window.add_tab(None);
        bring_to_front(&window);
        window.focus_pending.set(true);
    }
    let all = windows();
    let mut tabs = Vec::new();
    for (w, window) in all.iter().enumerate() {
        let active = window.active_index();
        for (i, tab) in window.tabs.borrow().iter().enumerate() {
            tabs.push(crate::remote::TabRef { window: w, index: i, selected: Some(i) == active, tab: tab.clone() });
        }
    }
    let (new_tabs, notices) = crate::remote::sync(&tabs);
    drop(tabs);
    if new_tabs > 0 {
        if let Some(window) = front_window() {
            for _ in 0..new_tabs.min(5) {
                // A tab opened from a browser does not take focus from whoever is here.
                let focused = focused_hwnd();
                window.add_tab(None);
                if !focused.is_null() {
                    unsafe {
                        windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus(focused);
                    }
                }
            }
        }
    }
    for notice in notices {
        speech::speak(&notice, false);
    }
}

/// The menu bar. Every shortcut on it comes from the key bindings (File > Settings > Key
/// Bindings), so it is built again whenever they change.
fn build_menu_bar() -> MenuBar {
    let k = keymap::menu_label;
    let file = Menu::builder()
        .append_item(id::NEW_WINDOW, &k("new_window", "New &Window"), "Open another terminal window")
        .append_item(id::NEW_TAB, &k("new_tab", "New &Tab"), "Open another terminal in this window")
        .append_separator()
        .append_item(id::CLOSE_TAB, &k("close_tab", "&Close Tab"), "Close this terminal")
        .append_item(id::CLOSE_WINDOW, &k("close_window", "Close Win&dow"), "Close this window and its terminals")
        .append_separator()
        .append_item(id::SETTINGS, &k("settings", "&Settings..."), "Change how AccessTerm speaks and behaves, and its keys")
        .append_separator()
        .append_item(id::EXIT, "E&xit", "Quit AccessTerm")
        .build();

    let find = Menu::builder()
        .append_item(id::FIND, &k("find", "&Find..."), "Find text in the transcript")
        .append_item(id::FIND_NEXT, "Find &Next (F3 in the transcript)", "")
        .append_item(id::FIND_PREVIOUS, "Find &Previous (Shift+F3 in the transcript)", "")
        .build();
    let edit = Menu::builder()
        .append_item(id::COPY, "&Copy (Ctrl+C)", "Copy the selection")
        .append_item(id::PASTE, &k("paste", "&Paste"), "Paste into the command line, or to the program")
        .append_item(id::SELECT_ALL, "Select &All (Ctrl+A)", "")
        .append_separator()
        .build();
    edit.append_submenu(find, "F&ind", "");
    edit.append_separator();
    edit.append(id::COPY_ALL, &k("copy_all", "Copy &Entire Transcript"), "", ItemKind::Normal);
    edit.append(id::CLEAR_TRANSCRIPT, &k("clear_transcript", "C&lear Transcript"), "Empty the transcript", ItemKind::Normal);

    let indentation = Menu::builder()
        .append_radio_item(id::INDENT_OFF, "&Not Announced", "")
        .append_radio_item(id::INDENT_TONES, "&Tones", "")
        .append_radio_item(id::INDENT_SPOKEN, "&Spoken (indent 4)", "")
        .build();
    let repeats = Menu::builder().build();
    for threshold in REPEAT_CHOICES {
        let label = if threshold == 0 { "&Off".to_string() } else { format!("From &{threshold} in a row") };
        repeats.append(id::REPEAT_BASE + threshold as i32, &label, "", ItemKind::Radio);
    }
    let full_screen = Menu::builder()
        .append_check_item(id::TRACK_CURSOR, &k("track_cursor", "&Track the Cursor"), "Speak full-screen programs by where the cursor is")
        .append_separator()
        .append_check_item(id::SPEAK_SYMBOLS, &k("speak_symbols", "Process &Symbols Inside AccessTerm"), "")
        .append_check_item(id::SPEAK_BELL, &k("speak_bell", "Speak the &Bell"), "")
        .append_separator()
        .build();
    full_screen.append_submenu(indentation, "&Indentation", "");
    full_screen.append_submenu(repeats, "&Count Repeated Symbols", "");

    let shells = Menu::builder().build();
    for (index, (_, label)) in shell::available_shells().iter().enumerate() {
        shells.append(id::SHELL_BASE + index as i32, label, "Used by new tabs and windows", ItemKind::Radio);
    }

    let terminal = Menu::builder()
        .append_check_item(id::REMOTE_ACCESS, &k("remote_access", "Re&mote Access"), "Let a browser on another computer or a phone use these terminals")
        .append_separator()
        .append_item(id::FOCUS_TRANSCRIPT, &k("focus_transcript", "Focus &Transcript"), "")
        .append_item(id::FOCUS_COMMAND, &k("focus_command", "Focus &Command Line"), "")
        .append_item(id::GO_TO_END, &k("go_to_end", "Go to &End of Transcript"), "")
        .append_item(id::REVIEW_OUTPUT, &k("review_output", "Revie&w Output"), "All the output as a web page, commands and keyword lines as headings")
        .append_separator()
        .append_item(id::PREVIOUS_COMMAND, &k("previous_command", "&Previous Command"), "")
        .append_item(id::NEXT_COMMAND, &k("next_command", "&Next Command"), "")
        .append_item(id::PREVIOUS_MESSAGE, &k("previous_message", "Previous Messa&ge"), "In a Claude Code session: the message before, a question, a reply or a tool")
        .append_item(id::NEXT_MESSAGE, &k("next_message", "Next Mess&age"), "In a Claude Code session: the next message, a question, a reply or a tool")
        .append_item(id::COPY_OUTPUT, &k("copy_output", "Copy &Output of This Command"), "")
        .append_separator()
        .append_check_item(id::SPEAK_OUTPUT, &k("speak_output", "&Speak Output"), "")
        .append_check_item(id::VI_MODE, &k("vi_mode", "&Vi-Style Command Line Editing"), "")
        .append_check_item(id::SHOW_COLORS, &k("show_colors", "Show Co&lors"), "Draw the colours programs ask for in new output")
        .append_separator()
        .build();
    terminal.append_submenu(full_screen, "&Full-Screen Programs", "");
    terminal.append_submenu(shells, "S&hell", "");
    terminal.append_separator();
    terminal.append(id::READ_CURSOR_LINE, &k("read_cursor_line", "Read Cursor &Line"), "", ItemKind::Normal);
    terminal.append(id::READ_WORD, &k("read_word", "Read Cursor &Word"), "", ItemKind::Normal);
    terminal.append(id::READ_CHARACTER, &k("read_character", "Read Cursor C&haracter"), "", ItemKind::Normal);
    terminal.append(id::REPEAT_LAST, &k("repeat_last", "Repeat Last &Announcement"), "", ItemKind::Normal);
    let recent = Menu::builder().build();
    for n in 1..=10 {
        let text = if n == 1 { "&Last Line".to_string() } else { format!("Line &{} From the End", n % 10) };
        recent.append(id::RECENT_BASE + n, &k(&format!("recent_{n}"), &text), "Skips blank lines and lines of only symbols", ItemKind::Normal);
    }
    terminal.append_submenu(recent, "Rea&d Recent Lines", "");
    terminal.append_separator();
    terminal.append(id::INTERRUPT, &k("interrupt", "&Interrupt (Send Control-C)"), "Send Control-C to the program", ItemKind::Normal);
    terminal.append(id::SEND_ESCAPE, &k("send_escape", "Send &Escape"), "", ItemKind::Normal);
    terminal.append(id::SEND_SHIFT_TAB, &k("send_shift_tab", "Send Shift+Tab (Claude Code: cycle mode)"), "", ItemKind::Normal);

    let window = Menu::builder()
        .append_item(id::NEXT_TAB, &k("next_tab", "&Next Tab"), "")
        .append_item(id::PREVIOUS_TAB, &k("previous_tab", "&Previous Tab"), "")
        .build();
    let help = Menu::builder()
        .append_item(id::HELP, &k("help", "AccessTerm &Help"), "Keyboard shortcuts and how AccessTerm works")
        .append_item(id::ABOUT, "&About AccessTerm", "")
        .build();

    MenuBar::builder()
        .append(file, "&File")
        .append(edit, "&Edit")
        .append(terminal, "&Terminal")
        .append(window, "&Window")
        .append(help, "&Help")
        .build()
}

fn refresh_checks(window: &TermWindow) {
    let Some(bar) = window.frame.get_menu_bar() else { return };
    let s = settings::get();
    if let Some(tab) = window.active_tab() {
        if let Ok(tab) = tab.try_borrow() {
            bar.check_item(id::SPEAK_OUTPUT, tab.announcer.enabled);
        }
    }
    bar.check_item(id::VI_MODE, s.vi_command_line);
    bar.check_item(id::SHOW_COLORS, s.show_colors);
    bar.check_item(id::TRACK_CURSOR, s.track_cursor);
    bar.check_item(id::SPEAK_SYMBOLS, s.speak_symbols);
    bar.check_item(id::SPEAK_BELL, s.speak_bell_in_full_screen);
    bar.check_item(id::REMOTE_ACCESS, s.remote.enabled);
    let indent = match s.indentation {
        Indentation::Off => id::INDENT_OFF,
        Indentation::Tones => id::INDENT_TONES,
        Indentation::Spoken => id::INDENT_SPOKEN,
    };
    bar.check_item(indent, true);
    let repeat = if REPEAT_CHOICES.contains(&s.repeat_threshold) { s.repeat_threshold } else { 4 };
    bar.check_item(id::REPEAT_BASE + repeat as i32, true);
    let shells = shell::available_shells();
    let current = if s.shell.is_empty() { shells.first().map(|s| s.0).unwrap_or("") } else { s.shell.as_str() };
    if let Some(index) = shells.iter().position(|(value, _)| *value == current) {
        bar.check_item(id::SHELL_BASE + index as i32, true);
    }
}

fn refresh_all_checks() {
    for window in windows() {
        refresh_checks(&window);
    }
}

/// Opens a window. `from` is the folder of the terminal it was opened from, if any.
pub fn open_window(from: Option<std::path::PathBuf>) -> Rc<TermWindow> {
    let count = windows().len();
    let frame = Frame::builder()
        .with_title("AccessTerm")
        .with_size(Size::new(1000, 720))
        .build();
    frame.set_menu_bar(build_menu_bar());
    let notebook = Notebook::builder(&frame).build();
    let hwnd = frame.get_handle() as isize;
    let timer = Timer::new(&frame);
    let window = Rc::new(TermWindow { frame, notebook, tabs: RefCell::new(Vec::new()), hwnd, _timer: timer, focus_pending: std::cell::Cell::new(true) });
    WINDOWS.with(|w| w.borrow_mut().push(window.clone()));

    let weak = Rc::downgrade(&window);
    window._timer.on_tick(move |_| {
        if let Some(window) = weak.upgrade() {
            window.tick();
        }
    });
    window._timer.start(15, false);

    let weak = Rc::downgrade(&window);
    window.frame.on_menu(move |event| {
        if let Some(window) = weak.upgrade() {
            window.menu(event.get_id());
        }
    });

    let weak = Rc::downgrade(&window);
    window.frame.on_close(move |event| {
        let Some(window) = weak.upgrade() else {
            event.skip(true);
            return;
        };
        if !window.confirm_close() {
            if let WindowEventData::General(e) = &event {
                if e.can_veto() {
                    e.veto();
                    return;
                }
            }
        }
        window.shut_down();
        event.skip(true);
    });

    let weak = Rc::downgrade(&window);
    window.frame.on_activate(move |event| {
        if let Some(window) = weak.upgrade() {
            speech::set_window(window.hwnd);
            LAST_ACTIVE.with(|l| l.set(window.hwnd));
            refresh_checks(&window);
        }
        event.skip(true);
    });

    let weak = Rc::downgrade(&window);
    window.notebook.on_page_changed(move |_| {
        if let Some(window) = weak.upgrade() {
            window.selection_changed();
        }
    });

    window.add_tab(from);
    if count == 0 {
        window.frame.centre();
    }
    window.frame.show(true);
    speech::set_window(hwnd);
    refresh_checks(&window);
    if let Some(tab) = window.active_tab() {
        if let Ok(tab) = tab.try_borrow() {
            tab.focus_default();
        }
    }
    window
}

impl TermWindow {
    fn active_index(&self) -> Option<usize> {
        let selection = self.notebook.selection();
        if selection < 0 { None } else { Some(selection as usize) }
    }

    fn active_tab(&self) -> Option<Rc<RefCell<Tab>>> {
        let index = self.active_index()?;
        self.tabs.borrow().get(index).cloned()
    }

    /// The folder the selected terminal is in, for one opened from it.
    fn current_dir(&self) -> Option<std::path::PathBuf> {
        let tab = self.active_tab()?;
        let dir = tab.try_borrow().ok()?.current_dir();
        Some(dir)
    }

    /// Adds a terminal. `from` is the folder of the terminal it was opened from, if any; where
    /// it starts is the setting's choice (File > Settings > General). A folder given on the
    /// command line wins, for the first terminal.
    fn add_tab(&self, from: Option<std::path::PathBuf>) {
        let mut launch = FIRST_LAUNCH.with(|l| l.borrow_mut().take()).unwrap_or_default();
        if launch.dir.is_none() {
            launch.dir = Some(shell::new_terminal_dir(from));
        }
        let tab = Tab::new(&self.notebook, self.hwnd, launch);
        let panel = tab.borrow().panel;
        let title = tab.borrow().title.clone();
        self.tabs.borrow_mut().push(tab.clone());
        self.notebook.add_page(&panel, &title, true, None);
        self.selection_changed();
        if let Ok(t) = tab.try_borrow() {
            t.focus_default();
        }
    }

    fn selection_changed(&self) {
        let active = self.active_index();
        for (index, tab) in self.tabs.borrow().iter().enumerate() {
            if let Ok(mut t) = tab.try_borrow_mut() {
                t.selected = Some(index) == active;
                t.title_changed = true;
            }
        }
        self.update_titles();
        refresh_checks(self);
    }

    fn update_titles(&self) {
        let active = self.active_index();
        for (index, tab) in self.tabs.borrow().iter().enumerate() {
            let Ok(mut t) = tab.try_borrow_mut() else { continue };
            if !t.title_changed {
                continue;
            }
            t.title_changed = false;
            self.notebook.set_page_text(index, &t.title);
            if Some(index) == active {
                let title = if t.title.is_empty() || t.title == "AccessTerm" {
                    "AccessTerm".to_string()
                } else {
                    format!("{} \u{2014} AccessTerm", t.title)
                };
                self.frame.set_title(&title);
            }
        }
    }

    fn tick(&self) {
        global_tick();
        if self.focus_pending.get() {
            let foreground = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() } as isize;
            if foreground == self.hwnd {
                self.focus_pending.set(false);
                self.with_active(|t| t.focus_default());
            }
        }
        let now = Instant::now();
        let tabs = self.tabs.borrow().clone();
        for tab in tabs {
            if let Ok(mut t) = tab.try_borrow_mut() {
                t.tick(now);
            }
        }
        self.update_titles();
    }

    /// Runs `f` on the selected terminal.
    fn with_active(&self, f: impl FnOnce(&mut Tab)) {
        if let Some(tab) = self.active_tab() {
            if let Ok(mut t) = tab.try_borrow_mut() {
                f(&mut t);
            }
        }
    }

    fn announce(&self, text: &str) {
        speech::speak(text, true);
    }

    fn menu(&self, menu_id: i32) {
        match menu_id {
            id::NEW_WINDOW => {
                open_window(self.current_dir());
            }
            id::NEW_TAB => self.add_tab(self.current_dir()),
            id::CLOSE_TAB => self.close_active_tab(),
            id::CLOSE_WINDOW => self.frame.close(false),
            id::EXIT => quit(),
            id::COPY => copy_focused(),
            id::PASTE => self.with_active(|t| t.paste()),
            id::SELECT_ALL => select_all_focused(),
            id::FIND => self.find_dialog(),
            id::FIND_NEXT | id::FIND_PREVIOUS => self.with_active(|t| {
                let text = t.find_text.clone();
                if text.is_empty() {
                    t.announcer.announce_now("Nothing to find yet. Ctrl+Shift+F to find.", crate::announcer::Priority::High);
                } else {
                    t.find(&text, menu_id == id::FIND_NEXT);
                }
            }),
            id::COPY_ALL => self.with_active(|t| t.copy_all()),
            id::FOCUS_TRANSCRIPT => self.with_active(|t| t.focus_transcript()),
            id::FOCUS_COMMAND => self.with_active(|t| t.focus_command_line()),
            id::GO_TO_END => self.with_active(|t| t.go_to_end()),
            id::PREVIOUS_COMMAND => self.with_active(|t| t.step_command(-1)),
            id::NEXT_COMMAND => self.with_active(|t| t.step_command(1)),
            id::PREVIOUS_MESSAGE => self.with_active(|t| t.step_message(-1)),
            id::NEXT_MESSAGE => self.with_active(|t| t.step_message(1)),
            id::COPY_OUTPUT => self.with_active(|t| t.copy_block_output()),
            id::READ_CURSOR_LINE => self.with_active(|t| t.read_cursor(CursorUnit::Line)),
            id::READ_WORD => self.with_active(|t| t.read_cursor(CursorUnit::Word)),
            id::READ_CHARACTER => self.with_active(|t| t.read_cursor(CursorUnit::Character)),
            id::REPEAT_LAST => self.with_active(|t| t.repeat_last()),
            id::SPEAK_OUTPUT => self.with_active(|t| t.toggle_speak_output()),
            id::VI_MODE => {
                settings::update(|s| s.vi_command_line = !s.vi_command_line);
                self.announce(if settings::get().vi_command_line {
                    "Vi-style command line on. Press Escape for normal mode."
                } else {
                    "Vi-style command line off"
                });
            }
            id::SHOW_COLORS => {
                settings::update(|s| s.show_colors = !s.show_colors);
                let on = settings::get().show_colors;
                for window in windows() {
                    for tab in window.tabs.borrow().iter() {
                        if let Ok(mut t) = tab.try_borrow_mut() {
                            t.set_colors(on);
                        }
                    }
                }
                self.announce(if on { "Colors on" } else { "Colors off" });
            }
            id::TRACK_CURSOR => {
                settings::update(|s| s.track_cursor = !s.track_cursor);
                self.with_active(|t| t.reset_narrator());
                self.announce(if settings::get().track_cursor { "Cursor tracking on" } else { "Cursor tracking off" });
            }
            id::SPEAK_SYMBOLS => {
                settings::update(|s| s.speak_symbols = !s.speak_symbols);
                self.announce(if settings::get().speak_symbols { "Processing symbols inside AccessTerm" } else { "Symbols left to the screen reader" });
            }
            id::SPEAK_BELL => {
                settings::update(|s| s.speak_bell_in_full_screen = !s.speak_bell_in_full_screen);
                self.announce(if settings::get().speak_bell_in_full_screen { "Spoken bell on" } else { "Spoken bell off" });
            }
            id::INDENT_OFF | id::INDENT_TONES | id::INDENT_SPOKEN => {
                let (choice, said) = match menu_id {
                    id::INDENT_OFF => (Indentation::Off, "Indentation off"),
                    id::INDENT_TONES => (Indentation::Tones, "Indentation tones"),
                    _ => (Indentation::Spoken, "Indentation spoken"),
                };
                settings::update(|s| s.indentation = choice);
                self.announce(said);
            }
            id::REMOTE_ACCESS => self.toggle_remote(),
            id::INTERRUPT => self.with_active(|t| t.interrupt()),
            id::SEND_ESCAPE => self.with_active(|t| t.send_escape()),
            id::SEND_SHIFT_TAB => self.with_active(|t| t.send_shift_tab()),
            id::NEXT_TAB | id::PREVIOUS_TAB => {
                let count = self.tabs.borrow().len();
                if count > 1 {
                    let current = self.active_index().unwrap_or(0);
                    let next = if menu_id == id::NEXT_TAB { (current + 1) % count } else { (current + count - 1) % count };
                    self.notebook.set_selection(next);
                    self.selection_changed();
                    if let Some(tab) = self.active_tab() {
                        if let Ok(t) = tab.try_borrow() {
                            t.focus_default();
                        }
                    }
                } else {
                    self.announce("Only one tab");
                }
            }
            id::HELP => show_help(&self.frame),
            id::SETTINGS => self.settings_dialog(),
            id::REVIEW_OUTPUT => self.review_output(),
            id::CLEAR_TRANSCRIPT => self.with_active(|t| t.clear_transcript_now()),
            m if (id::RECENT_BASE + 1..=id::RECENT_BASE + 10).contains(&m) => {
                self.with_active(|t| t.read_recent((m - id::RECENT_BASE) as usize));
            }
            id::ABOUT => show_about(&self.frame),
            m if (id::REPEAT_BASE..id::REPEAT_BASE + 100).contains(&m) => {
                let threshold = (m - id::REPEAT_BASE) as usize;
                settings::update(|s| s.repeat_threshold = threshold);
                self.announce(&if threshold == 0 {
                    "Repeated symbols not counted".to_string()
                } else {
                    format!("Count repeated symbols from {threshold}")
                });
            }
            m if (id::SHELL_BASE..id::SHELL_BASE + 50).contains(&m) => {
                let shells = shell::available_shells();
                if let Some((value, label)) = shells.get((m - id::SHELL_BASE) as usize) {
                    settings::update(|s| s.shell = value.to_string());
                    self.announce(&format!("{label} for new tabs and windows"));
                }
            }
            _ => {}
        }
        refresh_all_checks();
    }

    /// Terminal > Remote Access: on or off, as set up in File > Settings > Remote.
    fn toggle_remote(&self) {
        settings::update(|s| s.remote.enabled = !s.remote.enabled);
        let problem = crate::remote::configure();
        let on = settings::get().remote.enabled;
        match problem {
            Some(problem) => self.announce(&problem),
            None if on => {
                // Says where to connect once it is listening.
                self.announce("Remote access on");
            }
            None => self.announce("Remote access off"),
        }
    }

    /// File > Settings, and what changing them means for the windows.
    fn settings_dialog(&self) {
        let remote_before = settings::get().remote;
        if let Some(changes) = settings_dialog::run(&self.frame) {
            let now = settings::get();
            if now.remote != remote_before {
                if let Some(problem) = crate::remote::configure() {
                    self.announce(&problem);
                }
            }
            if changes.colors {
                for window in windows() {
                    for tab in window.tabs.borrow().iter() {
                        if let Ok(mut t) = tab.try_borrow_mut() {
                            t.set_colors(now.show_colors);
                        }
                    }
                }
            }
            if changes.track_cursor {
                self.with_active(|t| t.reset_narrator());
            }
            if changes.keys {
                for window in windows() {
                    window.frame.set_menu_bar(build_menu_bar());
                }
            }
            refresh_all_checks();
        }
        self.with_active(|t| t.focus_default());
    }

    /// Terminal > Review Output: this terminal's output in the review window.
    fn review_output(&self) {
        let Some(tab) = self.active_tab() else { return };
        let Ok(t) = tab.try_borrow() else { return };
        let snapshot = t.review_snapshot();
        drop(t);
        show_review(self.hwnd, &snapshot);
    }

    fn find_dialog(&self) {
        let current = self.active_tab().and_then(|t| t.try_borrow().ok().map(|t| t.find_text.clone())).unwrap_or_default();
        let dialog = TextEntryDialog::builder(&self.frame, "Find in transcript:", "Find")
            .with_default_value(&current)
            .build();
        if dialog.show_modal() == ID_OK {
            if let Some(text) = dialog.get_value() {
                if !text.is_empty() {
                    self.with_active(|t| t.find(&text, true));
                }
            }
        }
    }

    /// Whether closing may go ahead: a terminal with a program still running asks first,
    /// because closing kills it. A shell at its prompt closes without a word.
    fn confirm_close(&self) -> bool {
        let busy = self.tabs.borrow().iter().filter(|t| t.try_borrow().map(|t| t.is_busy()).unwrap_or(false)).count();
        if busy == 0 {
            return true;
        }
        let message = if busy == 1 {
            "A program is still running in this window. Closing the window will end it. Anything it has not saved will be lost.".to_string()
        } else {
            format!("Programs are still running in {busy} tabs of this window. Closing the window will end them. Anything they have not saved will be lost.")
        };
        ask(&self.frame, &message, "Close Anyway")
    }

    fn shut_down(&self) {
        for tab in self.tabs.borrow().iter() {
            if let Ok(mut t) = tab.try_borrow_mut() {
                t.terminate();
            }
        }
        self._timer.stop();
        let hwnd = self.hwnd;
        WINDOWS.with(|w| w.borrow_mut().retain(|x| x.hwnd != hwnd));
        if windows().is_empty() {
            crate::tab::remove_paste_scripts();
            if let Some(app) = wxdragon::get_app_instance() {
                app.exit_main_loop();
            }
        }
    }

    fn close_active_tab(&self) {
        let Some(index) = self.active_index() else { return };
        let Some(tab) = self.tabs.borrow().get(index).cloned() else { return };
        let busy = tab.try_borrow().map(|t| t.is_busy()).unwrap_or(false);
        if busy && !ask(&self.frame, "A program is still running in this tab. Closing it will end it. Anything it has not saved will be lost.", "Close Anyway") {
            return;
        }
        if self.tabs.borrow().len() == 1 {
            // The last tab takes the window with it, without asking twice.
            if let Ok(mut t) = tab.try_borrow_mut() {
                t.terminate();
            }
            self.tabs.borrow_mut().clear();
            self.frame.close(true);
            return;
        }
        if let Ok(mut t) = tab.try_borrow_mut() {
            t.terminate();
        }
        self.tabs.borrow_mut().remove(index);
        let panel = tab.borrow().panel;
        self.notebook.remove_page(index);
        panel.destroy();
        self.selection_changed();
        if let Some(tab) = self.active_tab() {
            if let Ok(t) = tab.try_borrow() {
                t.focus_default();
                let title = t.title.clone();
                drop(t);
                self.announce(&format!("Closed tab. Now in {title}"));
            }
        }
    }
}

/// A standard warning with a go-ahead button and Cancel. The go-ahead button has focus, since
/// asking to close is what led here: Enter closes, Escape cancels.
fn ask(parent: &Frame, message: &str, go_ahead: &str) -> bool {
    let dialog = MessageDialog::builder(parent, message, "AccessTerm")
        .with_style(MessageDialogStyle::OK | MessageDialogStyle::Cancel | MessageDialogStyle::IconWarning)
        .build();
    dialog.set_ok_cancel_labels(go_ahead, "Cancel");
    dialog.show_modal() == ID_OK
}

fn quit() {
    let all = windows();
    let busy: usize = all
        .iter()
        .map(|w| w.tabs.borrow().iter().filter(|t| t.try_borrow().map(|t| t.is_busy()).unwrap_or(false)).count())
        .sum();
    if busy > 0 {
        let message = if busy == 1 {
            "A program is still running. Quitting AccessTerm will end it. Anything it has not saved will be lost.".to_string()
        } else {
            format!("Programs are still running in {busy} tabs. Quitting AccessTerm will end them. Anything they have not saved will be lost.")
        };
        let Some(front) = all.first() else { return };
        if !ask(&front.frame, &message, "Quit Anyway") {
            return;
        }
    }
    for window in all {
        window.tabs.borrow_mut().iter().for_each(|t| {
            if let Ok(mut t) = t.try_borrow_mut() {
                t.terminate();
            }
        });
        window.tabs.borrow_mut().clear();
        window.frame.close(true);
    }
}

/// Edit > Copy and Select All act on whichever text control has focus.
fn focused_hwnd() -> windows_sys::Win32::Foundation::HWND {
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus() }
}

fn copy_focused() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_COPY};
    unsafe {
        SendMessageW(focused_hwnd(), WM_COPY, 0, 0);
    }
}

fn select_all_focused() {
    use windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW;
    const EM_SETSEL: u32 = 0x00B1;
    unsafe {
        SendMessageW(focused_hwnd(), EM_SETSEL, 0, -1);
    }
}

/// The manual, in a read-only text field that reads like the transcript does.
fn show_help(parent: &Frame) {
    let dialog = Dialog::builder(parent, "AccessTerm Help").with_size(800, 600).build();
    let sizer = BoxSizer::builder(Orientation::Vertical).build();
    let label = StaticText::builder(&dialog).with_label("&Help").build();
    let text = TextCtrl::builder(&dialog)
        .with_value(&crate::HELP_TEXT.replace('\n', "\r\n"))
        .with_style(TextCtrlStyle::MultiLine | TextCtrlStyle::ReadOnly | TextCtrlStyle::Rich2)
        .build();
    let close = Button::builder(&dialog).with_id(ID_CANCEL).with_label("&Close").build();
    sizer.add(&label, 0, SizerFlag::All, 6);
    sizer.add(&text, 1, SizerFlag::Expand | SizerFlag::All, 6);
    sizer.add(&close, 0, SizerFlag::AlignRight | SizerFlag::All, 6);
    dialog.set_sizer(sizer, true);
    text.set_insertion_point(0);
    text.set_focus();
    dialog.show_modal();
    dialog.destroy();
}

fn show_about(parent: &Frame) {
    let message = format!(
        "AccessTerm {} for Windows\n\nA terminal built for screen reader users.\nSpeaking through: {}\nShell for new tabs: {}",
        shell::VERSION,
        speech::backend_name(),
        shell::shell_command().display_name,
    );
    let dialog = MessageDialog::builder(parent, &message, "About AccessTerm")
        .with_style(MessageDialogStyle::OK | MessageDialogStyle::IconInformation)
        .build();
    dialog.show_modal();
}

/// Diagnostic, run when ACCESSTERM_SELFTEST_TRANSCRIPT names a file: drives the transcript
/// control in a window that is never shown, and writes what it holds after each step to that
/// file. Checks that text can be added and rewritten in a read-only rich edit control without
/// moving the caret.
pub fn transcript_selftest() {
    use crate::session::{StyleRun, TermColor};
    let step = |what: &str| {
        use std::io::Write;
        if let Some(path) = std::env::var_os("ACCESSTERM_SELFTEST_TRANSCRIPT") {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "step: {what}");
            }
        }
    };
    step("start");
    let frame = Frame::builder().with_title("selftest").build();
    let ctrl = TextCtrl::builder(&frame)
        .with_style(TextCtrlStyle::MultiLine | TextCtrlStyle::ReadOnly | TextCtrlStyle::Rich2 | TextCtrlStyle::DontWrap)
        .build();
    step("controls built");
    let mut rich = crate::richedit::RichText::new(ctrl.get_handle(), false);
    step("rich text ready");
    let show = |label: &str, ctrl: &TextCtrl, rich: &crate::richedit::RichText| {
        use std::io::Write;
        if let Some(path) = std::env::var_os("ACCESSTERM_SELFTEST_TRANSCRIPT") {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{label}: {:?} len={} sel={:?}", ctrl.get_value(), rich.len(), rich.selection());
            }
        }
    };
    rich.append_lines(&["one".into(), "two".into()], &[], false);
    show("append", &ctrl, &rich);
    rich.set_selection(4, 4);
    let red = vec![StyleRun { start: 0, len: 2, color: Some(TermColor::Ansi(1)), background: None, bold: true, underline: false }];
    rich.append_lines(&["three".into()], &[red], false);
    show("append with caret on line 2", &ctrl, &rich);
    rich.replace(0, 3, "ONE!", &[], false);
    show("rewrite line 1", &ctrl, &rich);
    rich.set_all("screen\nrows\n", 12);
    show("set_all", &ctrl, &rich);
    if let Some(app) = wxdragon::get_app_instance() {
        app.exit_main_loop();
    }
    frame.destroy();
}

// -- Output review --------------------------------------------------------------------------
//
// One window, kept once it has been made (a web view is slow to start), that shows the
// output of whichever terminal asked last. Escape, or its Close button, hides it and goes
// back to that terminal; the shortcut brings it back with the output as it is then.

struct Review {
    frame: Frame,
    web: WebView,
    /// The page's lines as text, for Copy.
    text: RefCell<String>,
    /// The terminal window it was opened from.
    owner: std::cell::Cell<isize>,
}

thread_local! {
    static REVIEW: RefCell<Option<Rc<Review>>> = const { RefCell::new(None) };
}

fn current_review() -> Option<Rc<Review>> {
    REVIEW.with(|r| r.borrow().clone())
}

fn review_window() -> Rc<Review> {
    if let Some(review) = current_review() {
        return review;
    }
    let frame = Frame::builder().with_title("Output Review").with_size(Size::new(1000, 720)).build();
    let web = WebView::builder(&frame).build();
    web.add_script_message_handler("accessterm");
    web.on_script_message_received(|event: WebViewEventData| {
        let message = event.get_string().unwrap_or_default();
        if selftest_log(&format!("message: {message}")) {
            if let Some(app) = wxdragon::get_app_instance() {
                app.exit_main_loop();
            }
            return;
        }
        match message.trim().trim_matches('"') {
            "close" => close_review(),
            "copy" => copy_review(),
            "refresh" => refresh_review(),
            _ => {}
        }
    });
    // A link opens in the browser or mail program, not in place of the output.
    web.on_navigating(|event: WebViewEventData| {
        if let Some(url) = event.get_url() {
            if is_external(&url) {
                event.event.event.veto();
                open_external(&url);
            }
        }
    });
    web.on_new_window(|event: WebViewEventData| {
        if let Some(url) = event.get_url() {
            if is_external(&url) {
                open_external(&url);
            }
        }
    });
    // Focus goes to the page once it is there, so browse mode starts on it.
    web.on_loaded(|_| {
        if let Some(review) = current_review() {
            review.web.set_focus();
            review.web.run_script("focusLast()");
            let page = review.web.run_script("document.title + ' | headings ' + document.querySelectorAll('h1,h2,h3,h4,h5,h6').length + ' | links ' + document.links.length + ' | focus ' + (document.activeElement ? document.activeElement.tagName + '#' + document.activeElement.id : 'none')");
            if selftest_log(&format!("loaded: {}", page.unwrap_or_else(|| "script failed".into()))) {
                review.web.run_script("send('copy')");
            }
        }
    });
    frame.on_close(|event| {
        if let WindowEventData::General(e) = &event {
            if e.can_veto() {
                e.veto();
                close_review();
                return;
            }
        }
        event.skip(true);
    });
    let review = Rc::new(Review { frame, web, text: RefCell::new(String::new()), owner: std::cell::Cell::new(0) });
    REVIEW.with(|r| *r.borrow_mut() = Some(review.clone()));
    review
}

fn show_review(owner: isize, snapshot: &review::Snapshot) {
    let s = settings::get();
    let options = review::Options {
        strip_drawing: s.review_strip_drawing,
        strip_timestamps: s.review_strip_timestamps,
        keep_blank_lines: s.review_keep_blank_lines,
        show_line_numbers: s.review_show_line_numbers,
        max_lines: s.review_max_lines,
        mark_sections: s.review_mark_sections,
    };
    let rendered = review::render(snapshot, &s.keywords, &options, &local_time());
    let window = review_window();
    window.owner.set(owner);
    *window.text.borrow_mut() = rendered.text;
    window.frame.set_title(&format!("Output Review: {}", snapshot.source));
    window.web.set_page(&rendered.html, "");
    window.frame.show(true);
    window.frame.raise();
    window.web.set_focus();
}

fn review_owner() -> Option<Rc<TermWindow>> {
    let owner = current_review()?.owner.get();
    windows().into_iter().find(|w| w.hwnd == owner)
}

fn refresh_review() {
    match review_owner() {
        Some(window) => window.review_output(),
        None => speech::speak("The terminal this came from is closed", true),
    }
}

fn close_review() {
    let Some(review) = current_review() else { return };
    review.frame.hide();
    if let Some(window) = review_owner() {
        window.frame.raise();
        window.with_active(|t| t.focus_default());
    }
}

fn copy_review() {
    let Some(review) = current_review() else { return };
    let text = review.text.borrow().clone();
    speech::speak(if Clipboard::get().set_text(&text) { "Copied" } else { "Could not copy" }, true);
}

fn is_external(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    ["http://", "https://", "ftp://", "mailto:"].iter().any(|scheme| lower.starts_with(scheme))
}

fn open_external(url: &str) {
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (verb, target) = (wide("open"), wide(url));
    unsafe {
        ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), target.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
    }
}

fn local_time() -> String {
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut t = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

thread_local! {
    static SELFTEST_FILE: RefCell<Option<std::path::PathBuf>> = const { RefCell::new(None) };
}

/// Writes a line to the self-test file, when the review self-test is running.
fn selftest_log(line: &str) -> bool {
    SELFTEST_FILE.with(|f| {
        let Some(path) = f.borrow().clone() else { return false };
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{line}");
        }
        true
    })
}

/// Diagnostic, run when ACCESSTERM_SELFTEST_REVIEW names a file: opens the output review on
/// sample output and records what the page holds and whether its buttons reach the app.
pub fn review_selftest() {
    let path = std::env::var_os("ACCESSTERM_SELFTEST_REVIEW").map(std::path::PathBuf::from);
    SELFTEST_FILE.with(|f| *f.borrow_mut() = path);
    selftest_log("start");
    let snapshot = review::Snapshot {
        source: "selftest".into(),
        lines: vec![
            "PS> cargo build".into(),
            "   Compiling demo".into(),
            "error[E0425]: cannot find value, see https://doc.rust-lang.org/error_codes/E0425.html".into(),
            "warning: unused".into(),
        ],
        commands: std::collections::HashMap::from([(0, review::COMMAND_LEVEL)]),
        sections: vec![review::Section { kind: review::SectionKind::Command, lines: 0..4, is_finished: true, exit_code: Some(1) }],
    };
    show_review(0, &snapshot);
    let review = review_window();
    let timer = Box::leak(Box::new(Timer::new(&review.frame)));
    timer.on_tick(|_| {
        selftest_log("timeout");
        if let Some(app) = wxdragon::get_app_instance() {
            app.exit_main_loop();
        }
    });
    timer.start(20_000, true);
}

/// Diagnostic, run when ACCESSTERM_SELFTEST_SETTINGS names a file: opens File > Settings,
/// writes every control in it (class and text, the hidden tabs' too) to that file, and
/// closes it with Cancel, so nothing is saved.
pub fn settings_selftest() {
    let path = std::env::var_os("ACCESSTERM_SELFTEST_SETTINGS").map(std::path::PathBuf::from);
    SELFTEST_FILE.with(|f| *f.borrow_mut() = path);
    selftest_log("start");
    let frame = Frame::builder().with_title("selftest").build();
    let timer = Box::leak(Box::new(Timer::new(&frame)));
    timer.on_tick(|_| {
        use windows_sys::Win32::Foundation::{HWND, LPARAM};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            EnumChildWindows, FindWindowW, GetClassNameW, GetWindowTextW, PostMessageW, WM_CLOSE,
        };
        unsafe extern "system" fn each(hwnd: HWND, _: LPARAM) -> i32 {
            let mut class = [0u16; 64];
            let mut text = [0u16; 256];
            let (c, t) = unsafe { (GetClassNameW(hwnd, class.as_mut_ptr(), 64), GetWindowTextW(hwnd, text.as_mut_ptr(), 256)) };
            let class = String::from_utf16_lossy(&class[..c.max(0) as usize]);
            let text = String::from_utf16_lossy(&text[..t.max(0) as usize]);
            let visible = unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) } != 0;
            selftest_log(&format!("{class}: {text}{}", if visible { "" } else { " (hidden)" }));
            1
        }
        let title: Vec<u16> = "Settings".encode_utf16().chain(Some(0)).collect();
        let dialog = unsafe { FindWindowW(std::ptr::null(), title.as_ptr()) };
        if dialog.is_null() {
            selftest_log("no dialog");
        } else {
            unsafe {
                EnumChildWindows(dialog, Some(each), 0);
                PostMessageW(dialog, WM_CLOSE, 0, 0);
            }
        }
    });
    timer.start(1500, true);
    let changed = settings_dialog::run(&frame);
    selftest_log(if changed.is_some() { "closed with OK" } else { "closed with Cancel" });
    if let Some(app) = wxdragon::get_app_instance() {
        app.exit_main_loop();
    }
    frame.destroy();
}
