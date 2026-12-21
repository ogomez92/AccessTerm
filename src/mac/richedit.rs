//! The transcript's text control: a Mac text view that text is added to and rewritten in,
//! anywhere, without the reader losing their place. The counterpart of src/richedit.rs.
//!
//! In a text view that is not editable, the arrow keys do not move the caret, and VoiceOver has
//! no caret to follow. So this one is editable as far as the system knows, and its delegate
//! refuses every change the user could make to it; the transcript changes the text underneath,
//! which the delegate is not asked about. What is typed never gets that far: it goes to the
//! command line (see Tab::transcript_char).

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Imp, Sel};
use objc2::{AllocAnyThread, MainThreadMarker, msg_send, sel};
use objc2_app_kit::{
    NSColor, NSFont, NSFontAttributeName, NSForegroundColorAttributeName, NSScrollView, NSTextView,
    NSUserInterfaceItemIdentification, NSView,
};
use objc2_foundation::{NSAttributedString, NSDictionary, NSPoint, NSRange, NSString};

use crate::transcript::utf16_len;

/// Marks the text views that refuse the user's edits.
const TRANSCRIPT: &str = "AccessTermTranscript";

pub struct RichText {
    view: Retained<NSTextView>,
    scroll: Option<Retained<NSScrollView>>,
    font: Option<Retained<NSFont>>,
    /// Characters in the control, as the transcript counts them (one per line break).
    length: usize,
}

/// Where a selection point ends up when `len` characters at `start` become `new_len`: after
/// the change it moves with the text; inside it, it stays within what replaced it.
fn shift(point: usize, start: usize, len: usize, new_len: usize) -> usize {
    if point >= start + len {
        point + new_len - len
    } else if point > start {
        start + new_len.min(point - start)
    } else {
        point
    }
}

/// textView:shouldChangeTextInRange:replacementString:, asked before each change the user
/// makes, by whatever means: a key, a paste, dictation, a drag, a service.
unsafe extern "C-unwind" fn should_change(_: *mut AnyObject, _: Sel, view: *mut NSTextView, _: NSRange, _: *mut AnyObject) -> Bool {
    let transcript = unsafe { view.as_ref() }.and_then(|v| v.identifier()).is_some_and(|id| id.to_string() == TRANSCRIPT);
    Bool::new(!transcript)
}

/// wxWidgets makes each of its text views its own delegate, so the refusal is a method added to
/// their class. (A subclass would not do: wxWidgets' key handling calls "the superclass's"
/// method by looking one class up from the object, and would find itself.)
fn refuse_edits(view: &NSTextView) {
    let class = view.class() as *const AnyClass as *mut AnyClass;
    let arguments = c"c@:@{_NSRange=QQ}@";
    unsafe {
        let method: unsafe extern "C-unwind" fn(*mut AnyObject, Sel, *mut NSTextView, NSRange, *mut AnyObject) -> Bool = should_change;
        // Adds it once; it is already there for every view after the first.
        objc2::ffi::class_addMethod(
            class,
            sel!(textView:shouldChangeTextInRange:replacementString:),
            std::mem::transmute::<_, Imp>(method),
            arguments.as_ptr(),
        );
        view.setIdentifier(Some(&NSString::from_str(TRANSCRIPT)));
        // What a delegate answers to is looked up when it is set.
        let delegate: Option<Retained<AnyObject>> = msg_send![view, delegate];
        let _: () = msg_send![view, setDelegate: None::<&AnyObject>];
        let _: () = msg_send![view, setDelegate: delegate.as_deref()];
    }
}

/// The text view of a multi-line text control: inside a scroll view, as wxWidgets makes it.
fn text_view(handle: *mut std::ffi::c_void) -> Option<(Retained<NSTextView>, Option<Retained<NSScrollView>>)> {
    let view = unsafe { Retained::retain(handle.cast::<NSView>()) }?;
    match view.downcast::<NSScrollView>() {
        Ok(scroll) => {
            let text = scroll.documentView()?.downcast::<NSTextView>().ok()?;
            Some((text, Some(scroll)))
        }
        Err(view) => Some((view.downcast::<NSTextView>().ok()?, None)),
    }
}

impl RichText {
    /// Takes over the control with this handle. Its font is the one it has now.
    pub fn new(handle: *mut std::ffi::c_void) -> RichText {
        let main = MainThreadMarker::new().expect("windows belong to the main thread");
        let (view, scroll) = text_view(handle).unwrap_or_else(|| (NSTextView::new(main), None));
        // Asking for the layout manager keeps the view on the older text system, which lays
        // out all of the text: VoiceOver can then tell the line at any point in it.
        let _ = unsafe { view.layoutManager() };
        refuse_edits(&view);
        view.setEditable(true);
        view.setSelectable(true);
        view.setAllowsUndo(false);
        view.setContinuousSpellCheckingEnabled(false);
        view.setGrammarCheckingEnabled(false);
        let font = view.font();
        RichText { view, scroll, font, length: 0 }
    }

    pub fn len(&self) -> usize {
        self.length
    }

    pub fn selection(&self) -> (usize, usize) {
        let range = self.view.selectedRange();
        (range.location, range.location + range.length)
    }

    fn select_quietly(&self, start: usize, end: usize) {
        let (start, end) = (start.min(self.length), end.min(self.length));
        if self.selection() != (start, end) {
            self.view.setSelectedRange(NSRange::new(start, end.saturating_sub(start)));
        }
    }

    /// Puts the caret (or a selection) somewhere and scrolls it into view.
    pub fn set_selection(&self, start: usize, end: usize) {
        self.select_quietly(start, end);
        self.view.scrollRangeToVisible(self.view.selectedRange());
    }

    /// Scrolls to the last line without moving the caret.
    pub fn scroll_to_end(&self) {
        self.view.scrollRangeToVisible(NSRange::new(self.length, 0));
    }

    /// The character at the top left of what is showing, and how far down the view it is.
    fn top(&self) -> Option<(usize, f64)> {
        let visible = self.scroll.as_ref()?.documentVisibleRect();
        let index = self.view.characterIndexForInsertionAtPoint(visible.origin);
        Some((index, visible.origin.y - self.line_top(index)?))
    }

    /// How far down the view the line with this character starts.
    fn line_top(&self, index: usize) -> Option<f64> {
        unsafe {
            let layout = self.view.layoutManager()?;
            let glyphs = layout.numberOfGlyphs();
            if glyphs == 0 {
                return Some(0.0);
            }
            let glyph = layout.glyphIndexForCharacterAtIndex(index).min(glyphs - 1);
            Some(layout.lineFragmentRectForGlyphAtIndex_effectiveRange(glyph, std::ptr::null_mut()).origin.y)
        }
    }

    fn scroll_back(&self, index: usize, offset: f64) {
        let (Some(scroll), Some(line)) = (&self.scroll, self.line_top(index)) else { return };
        let visible = scroll.documentVisibleRect();
        let y = (line + offset).max(0.0);
        if (visible.origin.y - y).abs() > 0.5 {
            self.view.scrollPoint(NSPoint::new(visible.origin.x, y));
        }
    }

    /// Text in the control's own font and the system's text colour, light or dark.
    fn styled(&self, text: &str) -> Retained<NSAttributedString> {
        let text = NSString::from_str(text);
        let color = NSColor::textColor();
        unsafe {
            let attributes = match &self.font {
                Some(font) => NSDictionary::<NSString, AnyObject>::from_slices(
                    &[NSForegroundColorAttributeName, NSFontAttributeName],
                    &[&*color as &AnyObject, &**font as &AnyObject],
                ),
                None => NSDictionary::<NSString, AnyObject>::from_slices(&[NSForegroundColorAttributeName], &[&*color as &AnyObject]),
            };
            NSAttributedString::initWithString_attributes(NSAttributedString::alloc(), &text, Some(&attributes))
        }
    }

    fn change(&mut self, start: usize, len: usize, text: &str) -> usize {
        let new_len = utf16_len(text);
        if let Some(storage) = unsafe { self.view.textStorage() } {
            storage.beginEditing();
            storage.replaceCharactersInRange_withAttributedString(NSRange::new(start, len), &self.styled(text));
            storage.endEditing();
        }
        self.length = self.length + new_len - len;
        new_len
    }

    /// Replaces `len` characters at `start` with `text`, and puts the reader's selection and
    /// scroll position back.
    fn put(&mut self, start: usize, len: usize, text: &str, follow: bool) {
        let (sel_start, sel_end) = self.selection();
        let top = if follow { None } else { self.top() };
        let new_len = self.change(start, len, text);
        self.select_quietly(shift(sel_start, start, len, new_len), shift(sel_end, start, len, new_len));
        match top {
            // Text added at the very end is below what is showing, even when that is empty.
            Some((index, offset)) => self.scroll_back(if index > start { shift(index, start, len, new_len) } else { index }, offset),
            None => self.scroll_to_end(),
        }
    }

    /// Adds lines at the end, each followed by a line break.
    pub fn append_lines(&mut self, lines: &[String], follow: bool) {
        if lines.is_empty() {
            return;
        }
        let mut text = String::new();
        for line in lines {
            text.push_str(line);
            text.push('\n');
        }
        self.put(self.length, 0, &text, follow);
    }

    /// Rewrites `len` characters at `start`, keeping the reader's place.
    pub fn replace(&mut self, start: usize, len: usize, text: &str, follow: bool) {
        if start + len > self.length {
            return;
        }
        self.put(start, len, text, follow);
    }

    /// Replaces everything: for switching between the transcript and a full-screen
    /// program's screen, where the caret has nowhere meaningful to stay.
    pub fn set_all(&mut self, text: &str, length: usize) {
        self.change(0, self.length, text);
        self.length = length;
        self.select_quietly(0, 0);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn selection_shifts_with_the_text() {
        use super::shift;
        assert_eq!(shift(10, 2, 3, 5), 12);
        assert_eq!(shift(1, 2, 3, 5), 1);
        assert_eq!(shift(3, 2, 3, 0), 2);
    }
}
