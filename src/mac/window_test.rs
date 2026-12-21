//! Diagnostic, run when ACCESSTERM_SELFTEST_WINDOW names a script: opens a terminal window nobody
//! sees (transparent, behind all others), sends it the script's key presses as the system would,
//! and writes what came of them to the script's name with ".out" added. Started with open -g, it
//! takes no focus from the app in front.
//!
//! A line of the script is one of:
//!   type <text>       types it
//!   key <keys>        presses a key: return, up, cmd+c, ctrl+shift+tab...
//!   click <title>     presses the button with this title, on whatever tab it is
//!   wait <ms>
//!   menu <id>         chooses a menu item, by its number in app.rs
//!   clip <text>       puts text on the clipboard (\\n for a line break): a private one, not yours
//!   clipboard         writes what is on it
//!   menus             writes every menu item and its shortcut
//!   controls          writes every control of the window in front, and its name for VoiceOver
//!   show [label]      writes which control has focus and what the terminal holds

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use objc2::runtime::{AnyObject, Imp, Sel};
use objc2::{ClassType, MainThreadMarker, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSApplication, NSButton, NSControl, NSEvent, NSEventModifierFlags, NSEventType, NSMenu, NSPasteboard,
    NSPasteboardTypeString, NSScrollView, NSTabView, NSTextField, NSView, NSWindow,
};
use objc2_foundation::{NSPoint, NSString};
use wxdragon::prelude::*;

thread_local! {
    static WINDOW: Cell<*const NSWindow> = const { Cell::new(std::ptr::null()) };
    static OUT: RefCell<Option<std::fs::File>> = const { RefCell::new(None) };
}

fn say(text: &str) {
    OUT.with(|out| {
        if let Some(file) = out.borrow_mut().as_mut() {
            let _ = writeln!(file, "{text}");
        }
    });
}

/// The window keys go to: a dialog, while there is one.
fn front() -> *const NSWindow {
    let dialog = MainThreadMarker::new().and_then(|main| NSApplication::sharedApplication(main).modalWindow());
    match dialog {
        Some(dialog) => {
            dialog.setAlphaValue(0.0);
            objc2::rc::Retained::as_ptr(&dialog)
        }
        None => WINDOW.get(),
    }
}

unsafe extern "C-unwind" fn key_window(_: *mut AnyObject, _: Sel) -> *const NSWindow {
    front()
}

/// An app that is not in front has no key window, which is where wxWidgets looks for focus and
/// AccessTerm for whether to speak: for this run, the window being tested is it. It is on the
/// screen, though not to be seen, because one that is not gives focus to nothing.
fn show_unseen(frame: &Frame) -> bool {
    let handle = frame.get_handle() as *const NSView;
    let Some(window) = (unsafe { handle.as_ref() }).and_then(|view| view.window()) else { return false };
    window.setAlphaValue(0.0);
    window.setIgnoresMouseEvents(true);
    frame.show(true);
    window.orderBack(None);
    WINDOW.set(objc2::rc::Retained::into_raw(window));
    unsafe {
        let method: unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *const NSWindow = key_window;
        let Some(original) = NSApplication::class().instance_method(sel!(keyWindow)) else { return false };
        original.set_implementation(std::mem::transmute::<_, Imp>(method));
    }
    true
}

thread_local! {
    static CLIPBOARD: Cell<*const NSPasteboard> = const { Cell::new(std::ptr::null()) };
}

unsafe extern "C-unwind" fn private_clipboard(_: *mut AnyObject, _: Sel) -> *const NSPasteboard {
    CLIPBOARD.get()
}

unsafe extern "C-unwind" fn private_clipboard_named(_: *mut AnyObject, _: Sel, _: *mut AnyObject) -> *const NSPasteboard {
    CLIPBOARD.get()
}

/// Gives this run a clipboard of its own. Before wxWidgets starts: it holds on to the one it
/// first finds.
pub fn use_private_clipboard() {
    CLIPBOARD.set(objc2::rc::Retained::into_raw(NSPasteboard::pasteboardWithUniqueName()));
    unsafe {
        let method: unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *const NSPasteboard = private_clipboard;
        if let Some(original) = NSPasteboard::class().class_method(sel!(generalPasteboard)) {
            original.set_implementation(std::mem::transmute::<_, Imp>(method));
        }
        // How wxWidgets asks for it.
        let named: unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut AnyObject) -> *const NSPasteboard = private_clipboard_named;
        if let Some(original) = NSPasteboard::class().class_method(sel!(pasteboardWithName:)) {
            original.set_implementation(std::mem::transmute::<_, Imp>(named));
        }
    }
}

/// Whether wxWidgets has the private clipboard too: what is copied by whoever is using this Mac
/// must be neither read, nor run, nor replaced.
fn clipboard_is_private() -> bool {
    let mark = format!("AccessTerm window test {} {:?}", std::process::id(), Instant::now());
    let board = clipboard();
    board.clearContents();
    board.setString_forType(&NSString::from_str(&mark), unsafe { NSPasteboardTypeString });
    Clipboard::get().get_text().is_some_and(|text| text == mark)
}

fn clipboard() -> objc2::rc::Retained<NSPasteboard> {
    NSPasteboard::generalPasteboard()
}

/// A key by name: the character it gives, its hardware code, and flags it always has.
fn key_named(name: &str) -> Option<(String, u16, usize)> {
    const FUNCTION: usize = 1 << 23;
    const KEYPAD: usize = 1 << 21;
    Some(match name {
        "return" => ("\r".into(), 36, 0),
        "tab" => ("\t".into(), 48, 0),
        "space" => (" ".into(), 49, 0),
        "backspace" => ("\u{7f}".into(), 51, 0),
        "escape" => ("\u{1b}".into(), 53, 0),
        "up" => ("\u{f700}".into(), 126, FUNCTION | KEYPAD),
        "down" => ("\u{f701}".into(), 125, FUNCTION | KEYPAD),
        "left" => ("\u{f702}".into(), 123, FUNCTION | KEYPAD),
        "right" => ("\u{f703}".into(), 124, FUNCTION | KEYPAD),
        "home" => ("\u{f729}".into(), 115, FUNCTION),
        "end" => ("\u{f72b}".into(), 119, FUNCTION),
        "f3" => ("\u{f706}".into(), 99, FUNCTION),
        _ if name.chars().count() == 1 => (name.into(), code_of(name.chars().next()?), 0),
        _ => return None,
    })
}

/// The hardware code of a character's key on a US keyboard; 0 (A) for those it has none for.
fn code_of(c: char) -> u16 {
    const CODES: [(char, u16); 47] = [
        ('a', 0), ('s', 1), ('d', 2), ('f', 3), ('h', 4), ('g', 5), ('z', 6), ('x', 7), ('c', 8), ('v', 9), ('b', 11), ('q', 12),
        ('w', 13), ('e', 14), ('r', 15), ('y', 16), ('t', 17), ('1', 18), ('2', 19), ('3', 20), ('4', 21), ('6', 22), ('5', 23),
        ('=', 24), ('9', 25), ('7', 26), ('-', 27), ('8', 28), ('0', 29), (']', 30), ('o', 31), ('u', 32), ('[', 33), ('i', 34),
        ('p', 35), ('l', 37), ('j', 38), ('\'', 39), ('k', 40), (';', 41), ('\\', 42), (',', 43), ('/', 44), ('n', 45), ('m', 46),
        ('.', 47), ('`', 50),
    ];
    let c = c.to_ascii_lowercase();
    CODES.iter().find(|(key, _)| *key == c).map_or(0, |(_, code)| *code)
}

fn press(keys: &str) {
    let mut parts: Vec<&str> = keys.split('+').collect();
    let name = parts.pop().unwrap_or_default();
    let Some((mut characters, code, mut flags)) = key_named(name) else {
        say(&format!("no such key: {keys}"));
        return;
    };
    let mut plain = characters.clone();
    for part in parts {
        match part {
            "shift" => {
                flags |= 1 << 17;
                characters = characters.to_uppercase();
                plain = characters.clone();
            }
            "ctrl" => {
                flags |= 1 << 18;
                if let Some(c @ 'a'..='z') = characters.to_lowercase().chars().next() {
                    characters = char::from(c as u8 & 0x1f).to_string();
                }
            }
            "option" => flags |= 1 << 19,
            "cmd" => flags |= 1 << 20,
            _ => say(&format!("no such modifier: {part}")),
        }
    }
    send(&characters, &plain, code, flags);
}

fn send(characters: &str, plain: &str, code: u16, flags: usize) {
    let (Some(main), Some(window)) = (MainThreadMarker::new(), unsafe { front().as_ref() }) else { return };
    let event = |kind| {
        NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind,
            NSPoint::new(0.0, 0.0),
            NSEventModifierFlags(flags),
            0.0,
            window.windowNumber(),
            None,
            &NSString::from_str(characters),
            &NSString::from_str(plain),
            false,
            code,
        )
    };
    let Some(down) = event(NSEventType::KeyDown) else { return };
    // As the application does: Command and Control keys are the window's and the menu bar's
    // first.
    if flags & (1 << 18 | 1 << 20) != 0 {
        if window.performKeyEquivalent(&down) {
            return;
        }
        if let Some(menu) = NSApplication::sharedApplication(main).mainMenu() {
            if menu.performKeyEquivalent(&down) {
                return;
            }
        }
    }
    window.sendEvent(&down);
    if let Some(up) = event(NSEventType::KeyUp) {
        window.sendEvent(&up);
    }
}

/// Every control in a view, on every tab, with what VoiceOver has to go by.
fn list_controls(parent: &NSView, depth: usize, main: MainThreadMarker) {
    for child in parent.subviews() {
        if let Some(tabs) = child.downcast_ref::<NSTabView>() {
            for page in tabs.tabViewItems() {
                say(&format!("{}tab {:?}", "  ".repeat(depth), page.label().to_string()));
                if let Some(view) = page.view(main) {
                    list_controls(&view, depth + 1, main);
                }
            }
            continue;
        }
        let content = child.downcast_ref::<NSScrollView>().and_then(|scroll| scroll.documentView());
        let is_control = content.is_some() || child.downcast_ref::<NSControl>().is_some();
        let view = content.unwrap_or(child);
        if !is_control {
            list_controls(&view, depth, main);
            continue;
        }
        let text = |s: Option<objc2::rc::Retained<NSString>>| s.map(|s| s.to_string()).unwrap_or_default();
        let title = view.downcast_ref::<NSButton>().map(|b| b.title().to_string());
        let value = view.downcast_ref::<NSControl>().map(|c| c.stringValue().to_string());
        let kind = view.class().name().to_string_lossy().into_owned();
        let name = text(view.accessibilityLabel());
        let is_static = view.downcast_ref::<NSTextField>().is_some_and(|t| !t.isEditable() && !t.isBezeled());
        let unnamed = name.is_empty() && !is_static && title.as_ref().is_none_or(|t| t.is_empty());
        say(&format!(
            "{}{}{kind}: name {name:?} title {:?} value {:?}",
            "  ".repeat(depth),
            if unnamed { "UNNAMED " } else { "" },
            title.unwrap_or_default(),
            value.unwrap_or_default().chars().take(60).collect::<String>()
        ));
    }
}

fn button(parent: &NSView, title: &str, main: MainThreadMarker) -> Option<objc2::rc::Retained<NSButton>> {
    for child in parent.subviews() {
        if let Some(tabs) = child.downcast_ref::<NSTabView>() {
            let found = tabs.tabViewItems().iter().find_map(|page| button(&*page.view(main)?, title, main));
            if found.is_some() {
                return found;
            }
        }
        if child.downcast_ref::<NSButton>().is_some_and(|b| b.title().to_string() == title) {
            return child.downcast::<NSButton>().ok();
        }
        if let Some(found) = button(&child, title, main) {
            return Some(found);
        }
    }
    None
}

fn click(title: &str) {
    let content = unsafe { front().as_ref() }.and_then(|w| w.contentView());
    let (Some(content), Some(main)) = (content, MainThreadMarker::new()) else { return };
    match button(&content, title, main) {
        Some(button) => unsafe { button.performClick(None) },
        None => say(&format!("no such button: {title}")),
    }
}

/// Every menu item, with the keys that choose it.
fn list_menu(menu: &NSMenu, depth: usize) {
    for item in menu.itemArray() {
        let flags = item.keyEquivalentModifierMask().0;
        let mut keys = String::new();
        if !item.keyEquivalent().is_empty() {
            for (bit, name) in [(20, "cmd+"), (18, "ctrl+"), (19, "option+"), (17, "shift+"), (23, "globe+")] {
                if flags & (1 << bit) != 0 {
                    keys.push_str(name);
                }
            }
            keys.push_str(&format!("{:?}", item.keyEquivalent().to_string()));
        }
        let action = item.action().map(|a| a.name().to_string_lossy().into_owned()).unwrap_or_default();
        say(&format!("{}{} [{keys}] {action} {}", "  ".repeat(depth), item.title(), item.tag()));
        if let Some(submenu) = item.submenu() {
            list_menu(&submenu, depth + 1);
        }
    }
}

/// The name VoiceOver has for what has focus, or its class.
fn focus() -> String {
    let Some(responder) = (unsafe { front().as_ref() }).and_then(|w| w.firstResponder()) else { return "nothing".into() };
    let mut object: objc2::rc::Retained<AnyObject> = responder.into();
    unsafe {
        let is_editor: bool = msg_send![&*object, respondsToSelector: sel!(isFieldEditor)];
        if is_editor && msg_send![&*object, isFieldEditor] {
            let field: Option<objc2::rc::Retained<AnyObject>> = msg_send![&*object, delegate];
            object = field.unwrap_or(object);
        }
        let named: bool = msg_send![&*object, respondsToSelector: sel!(accessibilityLabel)];
        let label: Option<objc2::rc::Retained<NSString>> = if named { msg_send![&*object, accessibilityLabel] } else { None };
        label.map(|l| l.to_string()).filter(|l| !l.is_empty()).unwrap_or_else(|| object.class().name().to_string_lossy().into_owned())
    }
}

/// Runs the script in a window `open` makes: it gives the window's handle, and what to call to
/// choose a menu item and to describe the terminal.
pub fn run(script: PathBuf, frame: Frame, choose: impl Fn(i32) + 'static, describe: impl Fn() -> String + 'static) {
    let mut out = script.clone().into_os_string();
    out.push(".out");
    OUT.with(|o| *o.borrow_mut() = std::fs::File::create(out).ok());
    if !clipboard_is_private() {
        say("The clipboard is not the test's own. Nothing was run.");
        std::process::exit(1);
    }
    if !show_unseen(&frame) {
        say("no window");
    }
    let mut steps: VecDeque<String> =
        std::fs::read_to_string(&script).unwrap_or_default().lines().map(str::to_string).filter(|l| !l.trim().is_empty()).collect();
    let resume = Cell::new(Instant::now());
    let steps = RefCell::new(std::mem::take(&mut steps));
    let timer = Box::leak(Box::new(Timer::new(&frame)));
    timer.on_tick(move |_| {
        if Instant::now() < resume.get() {
            return;
        }
        let Some(step) = steps.borrow_mut().pop_front() else {
            say("end");
            // Ends here and now: closing the window would ask about what is still running.
            std::process::exit(0);
        };
        resume.set(Instant::now() + Duration::from_millis(30));
        let (verb, rest) = step.split_once(' ').unwrap_or((&step, ""));
        match verb {
            "type" => {
                for c in rest.chars() {
                    let flags = if c.is_uppercase() { 1 << 17 } else { 0 };
                    send(&c.to_string(), &c.to_string(), code_of(c), flags);
                }
            }
            // From a timer of its own: one that opens a dialog does not return until it closes,
            // and a timer does not fire again before then.
            "key" | "click" => {
                let press = if verb == "key" { press } else { click };
                let keys = rest.to_string();
                let once = Box::leak(Box::new(Timer::new(&frame)));
                once.on_tick(move |_| press(&keys));
                once.start(1, true);
            }
            "wait" => resume.set(Instant::now() + Duration::from_millis(rest.parse().unwrap_or(500))),
            "menu" => choose(rest.parse().unwrap_or(0)),
            "clip" => {
                let board = clipboard();
                board.clearContents();
                board.setString_forType(&NSString::from_str(&rest.replace("\\n", "\n")), unsafe { NSPasteboardTypeString });
            }
            "clipboard" => say(&format!(
                "clipboard: {:?}",
                clipboard().stringForType(unsafe { NSPasteboardTypeString }).map(|s| s.to_string())
            )),
            "controls" => {
                let content = unsafe { front().as_ref() }.and_then(|w| w.contentView());
                if let (Some(content), Some(main)) = (content, MainThreadMarker::new()) {
                    list_controls(&content, 0, main);
                }
            }
            "menus" => {
                if let Some(menu) = MainThreadMarker::new().and_then(|main| NSApplication::sharedApplication(main).mainMenu()) {
                    list_menu(&menu, 0);
                }
            }
            "show" => say(&format!("===== {rest}\nfocus: {}\n{}", focus(), describe())),
            _ => say(&format!("no such step: {step}")),
        }
    });
    timer.start(10, false);
}
