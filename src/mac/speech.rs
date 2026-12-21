//! Where announcements go: VoiceOver, as accessibility announcements. The Mac's counterpart of
//! src/speech.rs, where each Windows screen reader has to be asked in its own terms.

use std::cell::RefCell;

use objc2::MainThreadMarker;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSAccessibilityAnnouncementKey, NSAccessibilityAnnouncementRequestedNotification, NSAccessibilityPostNotificationWithUserInfo,
    NSAccessibilityPriorityKey, NSAccessibilityPriorityLevel, NSApplication, NSWorkspace,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString};

type Sink = Box<dyn FnMut(&str)>;

thread_local! {
    /// Collects announcements instead of speaking them, for tests and replays.
    static SINK: RefCell<Option<Sink>> = const { RefCell::new(None) };
}

fn announce(text: &str, interrupt: bool) {
    let Some(main) = MainThreadMarker::new() else { return };
    let app = NSApplication::sharedApplication(main);
    // On the window in front: an announcement on one that is not is not spoken.
    let Some(window) = app.keyWindow().or_else(|| app.mainWindow()) else { return };
    let level = if interrupt { NSAccessibilityPriorityLevel::High } else { NSAccessibilityPriorityLevel::Medium };
    let text = NSString::from_str(text);
    let priority = NSNumber::new_isize(level.0);
    unsafe {
        let info = NSDictionary::<NSString, AnyObject>::from_slices(
            &[NSAccessibilityAnnouncementKey, NSAccessibilityPriorityKey],
            &[&*text as &AnyObject, &*priority as &AnyObject],
        );
        NSAccessibilityPostNotificationWithUserInfo(&window, NSAccessibilityAnnouncementRequestedNotification, Some(&info));
    }
}

/// Speaks `text`. `interrupt` cuts off whatever is being said first; otherwise it queues.
pub fn speak(text: &str, interrupt: bool) {
    if text.trim().is_empty() {
        return;
    }
    let taken = SINK.with(|s| s.borrow_mut().as_mut().map(|sink| sink(text)).is_some());
    if taken {
        return;
    }
    // Diagnostic: ACCESSTERM_SPEECH_LOG sends every announcement to a file instead of
    // VoiceOver, marked ! when it interrupts, for checking what would be said.
    if let Some(path) = std::env::var_os("ACCESSTERM_SPEECH_LOG") {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(file, "{}{}", if interrupt { "! " } else { "  " }, text.replace('\n', " / "));
        }
        return;
    }
    announce(text, interrupt);
}

/// Announcements go to whichever window is in front, so there is nothing to remember.
pub fn set_window(_: isize) {}

/// Sends announcements to `sink` instead of VoiceOver.
#[allow(dead_code)]
pub fn set_sink(sink: Option<Sink>) {
    SINK.with(|s| *s.borrow_mut() = sink);
}

/// What announcements are going to, for the About box.
pub fn backend_name() -> &'static str {
    if NSWorkspace::sharedWorkspace().isVoiceOverEnabled() { "VoiceOver" } else { "VoiceOver (not running)" }
}
