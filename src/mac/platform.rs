//! What the windows ask of macOS itself: the counterpart of src/platform.rs.

use std::cell::RefCell;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Sel};
use objc2::{AllocAnyThread, MainThreadMarker, msg_send, sel};
use objc2_app_kit::{
    NSAccessibility, NSAccessibilityTextAreaRole, NSAlert, NSAlertStyle, NSApplication, NSButton, NSPopUpButton, NSResponder, NSScrollView,
    NSSound, NSStepper, NSTabView, NSTextField, NSTextView, NSView, NSWindow, NSWorkspace,
};
use objc2_foundation::{NSData, NSString, NSURL, NSUserDefaults};
use wxdragon::event::event_data::KeyEventData;

/// The line break text on the clipboard has.
pub const LINE_BREAK: &str = "\n";
/// A fixed-width font every Mac has.
pub const FONT: &str = "Menlo";
pub const SYSTEM_NAME: &str = "Mac";

/// The modifier keys held during a key press.
#[derive(Clone, Copy, Debug, Default)]
pub struct Modifiers {
    pub shift: bool,
    /// Option.
    pub alt: bool,
    /// Control itself. What wxWidgets calls Control is the Command key here.
    pub ctrl: bool,
    /// Command: such a key press is the system's or a menu's, never a program's.
    pub command: bool,
}

pub fn modifiers(key: &KeyEventData) -> Modifiers {
    // NSEventModifierFlags, as the event had them.
    let flags = key.get_raw_key_flags().unwrap_or(0);
    let held = |bit: u32| flags & (1 << bit) != 0;
    Modifiers { shift: held(17), ctrl: held(18), alt: held(19), command: held(20) }
}

fn app() -> Option<Retained<NSApplication>> {
    Some(NSApplication::sharedApplication(MainThreadMarker::new()?))
}

fn view(handle: *mut std::ffi::c_void) -> Option<Retained<NSView>> {
    unsafe { Retained::retain(handle.cast::<NSView>()) }
}

/// The window a frame's handle, its content view, is in.
fn window(handle: isize) -> Option<Retained<NSWindow>> {
    view(handle as *mut _)?.window()
}

/// Whether the window with this handle is the one in front, of an app that is.
pub fn is_foreground(handle: isize) -> bool {
    let Some(key) = app().and_then(|a| a.keyWindow()) else { return false };
    window(handle).is_some_and(|w| Retained::as_ptr(&w) == Retained::as_ptr(&key))
}

pub fn bring_to_front(handle: isize) {
    if let Some(app) = app() {
        #[allow(deprecated)] // The new way asks the app in front to give way, which it may not.
        app.activateIgnoringOtherApps(true);
    }
    if let Some(window) = window(handle) {
        window.makeKeyAndOrderFront(None);
    }
}

/// Runs `f`, then puts focus back where it was.
pub fn keeping_focus(f: impl FnOnce()) {
    let window = app().and_then(|a| a.keyWindow());
    let focused = window.as_ref().and_then(|w| w.firstResponder()).map(|responder| {
        // A text field being typed in lends focus to an editor the window's fields share,
        // whose delegate is the field.
        match responder.downcast::<NSTextView>() {
            Ok(text) if text.isFieldEditor() => {
                let field: Option<Retained<NSResponder>> = unsafe { msg_send![&*text, delegate] };
                field.unwrap_or_else(|| Retained::into_super(Retained::into_super(Retained::into_super(text))))
            }
            Ok(text) => Retained::into_super(Retained::into_super(Retained::into_super(text))),
            Err(other) => other,
        }
    });
    f();
    if let (Some(window), Some(focused)) = (window, focused) {
        window.makeFirstResponder(Some(&focused));
    }
}

/// What has to be settled before there are windows. macOS adds "Emoji & Symbols" to every Edit
/// menu, for the Globe key with E, and wxWidgets offers the menu bar each key pressed in the
/// program input, where a plain E passes for it: without this, there is no typing an E in vim.
/// The Globe key opens it all the same, wherever text is typed.
pub fn prepare_app() {
    let defaults = NSUserDefaults::standardUserDefaults();
    defaults.setBool_forKey(true, &NSString::from_str("NSDisabledCharacterPaletteMenuItem"));
}

/// The Edit menu's commands act on whatever has focus, as they do in any Mac app.
fn send_to_focus(action: Sel) {
    if let Some(app) = app() {
        unsafe { app.sendAction_to_from(action, None, None) };
    }
}

pub fn copy_focused() {
    send_to_focus(sel!(copy:));
}

pub fn select_all_focused() {
    send_to_focus(sel!(selectAll:));
}

pub fn paste_focused() {
    send_to_focus(sel!(paste:));
}

/// Names a control for VoiceOver, which does not take the label before it for its name. An
/// input area is a view of our own that takes keys: it is a text area as VoiceOver sees it, or
/// it would not be somewhere to go at all.
pub fn name_control(handle: *mut std::ffi::c_void, name: &str, is_input_area: bool) {
    let Some(mut view) = view(handle) else { return };
    if let Some(text) = view.downcast_ref::<NSScrollView>().and_then(|scroll| scroll.documentView()) {
        view = text;
    }
    view.setAccessibilityLabel(Some(&NSString::from_str(name)));
    if is_input_area {
        view.setAccessibilityElement(true);
        view.setAccessibilityRole(Some(unsafe { NSAccessibilityTextAreaRole }));
    }
}

/// Names a dialog's controls for VoiceOver by the label before each, as Windows' screen readers
/// do by themselves: the Settings are made label first, control second, everywhere.
pub fn name_controls(dialog: *mut std::ffi::c_void) {
    if let (Some(view), Some(main)) = (view(dialog), MainThreadMarker::new()) {
        name_within(&view, None, main);
    }
}

fn name_within(parent: &NSView, before: Option<String>, main: MainThreadMarker) {
    let mut label = before;
    // The label a field took: the arrows beside a number share it.
    let mut taken: Option<String> = None;
    for child in parent.subviews() {
        if let Some(tabs) = child.downcast_ref::<NSTabView>() {
            for page in tabs.tabViewItems() {
                if let Some(page) = page.view(main) {
                    name_within(&page, None, main);
                }
            }
            label = None;
            continue;
        }
        if let Some(text) = child.downcast_ref::<NSTextField>() {
            if !text.isEditable() && !text.isBezeled() {
                label = Some(text.stringValue().to_string()).filter(|l| !l.trim().is_empty());
                continue;
            }
        }
        let content = child.downcast_ref::<NSScrollView>().and_then(|scroll| scroll.documentView());
        let is_popup = child.downcast_ref::<NSPopUpButton>().is_some();
        let is_field = child.downcast_ref::<NSTextField>().is_some();
        let is_stepper = child.downcast_ref::<NSStepper>().is_some();
        if content.is_some() || is_popup || is_field || is_stepper {
            let name = if is_stepper { label.take().or(taken.take()) } else { label.take() };
            let control = content.unwrap_or(child);
            if let Some(name) = &name {
                if control.accessibilityLabel().is_none_or(|l| l.is_empty()) {
                    control.setAccessibilityLabel(Some(&NSString::from_str(name.trim().trim_end_matches(':'))));
                }
            }
            taken = name;
            continue;
        }
        // Buttons and check boxes say their own name; anything else may hold controls.
        let held = label.take();
        if child.downcast_ref::<NSButton>().is_none() {
            name_within(&child, held, main);
        }
    }
}

/// Leaves what is typed in a field as it was typed: no curly quotes, no dash for two hyphens,
/// no corrections. A command means exactly what it says. The setting is on the editor the
/// window's fields share, so this is asked again whenever the field gets focus.
pub fn type_literally(handle: *mut std::ffi::c_void) {
    let Some(view) = view(handle) else { return };
    let Some(window) = view.window() else { return };
    let editor: Option<Retained<AnyObject>> = unsafe { msg_send![&*window, fieldEditor: true, forObject: &*view] };
    let Some(editor) = editor.and_then(|e| e.downcast::<NSTextView>().ok()) else { return };
    editor.setAutomaticQuoteSubstitutionEnabled(false);
    editor.setAutomaticDashSubstitutionEnabled(false);
    editor.setAutomaticTextReplacementEnabled(false);
    editor.setAutomaticSpellingCorrectionEnabled(false);
    editor.setAutomaticTextCompletionEnabled(false);
    editor.setAutomaticLinkDetectionEnabled(false);
    editor.setAutomaticDataDetectionEnabled(false);
    editor.setContinuousSpellCheckingEnabled(false);
    editor.setGrammarCheckingEnabled(false);
}

pub fn open_external(url: &str) {
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// The date and time here: 2026-12-21 09:30:00.
pub fn local_time() -> String {
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut t: libc::tm = std::mem::zeroed();
        libc::localtime_r(&now, &mut t);
        format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec)
    }
}

thread_local! {
    /// The sounds still playing: letting go of one stops it.
    static PLAYING: RefCell<Vec<Retained<NSSound>>> = const { RefCell::new(Vec::new()) };
}

fn play(sound: Option<Retained<NSSound>>) {
    PLAYING.with(|playing| {
        let mut playing = playing.borrow_mut();
        // One at a time, as on Windows: the newest is the one worth hearing.
        for sound in playing.drain(..) {
            sound.stop();
        }
        if let Some(sound) = sound {
            sound.play();
            playing.push(sound);
        }
    });
}

/// Plays a .wav file, without waiting for it to end.
pub fn play_file(path: &std::path::Path) {
    let path = NSString::from_str(&path.to_string_lossy());
    play(NSSound::initWithContentsOfFile_byReference(NSSound::alloc(), &path, true));
}

/// Plays a .wav held in memory.
pub fn play_wav(data: &'static [u8]) {
    play(NSSound::initWithData(NSSound::alloc(), &NSData::with_bytes(data)));
}

pub fn message_box(text: &str, problem: bool) {
    let Some(main) = MainThreadMarker::new() else { return };
    let _ = NSApplication::sharedApplication(main);
    let alert = NSAlert::new(main);
    alert.setMessageText(&NSString::from_str("AccessTerm"));
    alert.setInformativeText(&NSString::from_str(text));
    alert.setAlertStyle(if problem { NSAlertStyle::Warning } else { NSAlertStyle::Informational });
    alert.runModal();
}

/// Whether what is printed gets anywhere: to a terminal, a pipe or a file. An app started from
/// the Finder has /dev/null for its output.
pub fn attach_console() -> bool {
    unsafe {
        let (mut out, mut null): (libc::stat, libc::stat) = (std::mem::zeroed(), std::mem::zeroed());
        libc::fstat(1, &mut out) == 0 && libc::stat(c"/dev/null".as_ptr(), &mut null) == 0 && out.st_rdev != null.st_rdev
    }
}

/// Control-C must reach the shells: each is started heeding it (see pty.rs).
pub fn heed_control_c() {}
