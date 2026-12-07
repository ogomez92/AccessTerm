//! Where announcements go. On the Mac this was one call, an accessibility announcement that
//! VoiceOver speaks. Windows has no single equivalent every screen reader honours, so this
//! talks to whichever one is running, in its own terms:
//!
//! - NVDA, through its controller client (`nvdaControllerClient.dll`, shipped next to the
//!   executable): spoken, and flashed on a braille display.
//! - JAWS, through its COM API (`FreedomSci.JawsApi`, `SayString`).
//! - Anything else -- Narrator above all -- through a UI Automation notification event raised
//!   on the window, which is the platform's own announcement mechanism.
//!
//! Which one is asked is decided again every few seconds, so starting a screen reader after
//! AccessTerm, or switching from one to another, just works.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CLSCTX_ALL, CLSIDFromProgID, CoCreateInstance, DISPATCH_METHOD, DISPPARAMS, IDispatch};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::{
    NotificationKind_Other, NotificationProcessing_ImportantAll, NotificationProcessing_ImportantMostRecent,
    UiaClientsAreListening, UiaHostProviderFromHwnd, UiaRaiseNotificationEvent,
};
use windows::core::{BSTR, GUID, PCWSTR, w};

type NvdaVoid = unsafe extern "system" fn() -> u32;
type NvdaText = unsafe extern "system" fn(*const u16) -> u32;

struct Nvda {
    test_if_running: NvdaVoid,
    speak_text: NvdaText,
    cancel_speech: NvdaVoid,
    braille_message: Option<NvdaText>,
}

impl Nvda {
    fn load() -> Option<Nvda> {
        use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
        let path = dir.join("nvdaControllerClient.dll");
        let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain(Some(0)).collect();
        unsafe {
            let module = LoadLibraryW(wide.as_ptr());
            if module.is_null() {
                return None;
            }
            let get = |name: &[u8]| GetProcAddress(module, name.as_ptr());
            let test = get(b"nvdaController_testIfRunning\0")?;
            let speak = get(b"nvdaController_speakText\0")?;
            let cancel = get(b"nvdaController_cancelSpeech\0")?;
            let braille = get(b"nvdaController_brailleMessage\0");
            Some(Nvda {
                test_if_running: std::mem::transmute::<_, NvdaVoid>(test),
                speak_text: std::mem::transmute::<_, NvdaText>(speak),
                cancel_speech: std::mem::transmute::<_, NvdaVoid>(cancel),
                braille_message: braille.map(|b| std::mem::transmute::<_, NvdaText>(b)),
            })
        }
    }

    fn running(&self) -> bool {
        unsafe { (self.test_if_running)() == 0 }
    }

    fn speak(&self, text: &str, interrupt: bool) {
        let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
        unsafe {
            if interrupt {
                (self.cancel_speech)();
            }
            (self.speak_text)(wide.as_ptr());
            if let Some(braille) = self.braille_message {
                braille(wide.as_ptr());
            }
        }
    }
}

struct Jaws {
    dispatch: IDispatch,
    say_string: i32,
}

impl Jaws {
    fn running() -> bool {
        use windows_sys::Win32::UI::WindowsAndMessaging::FindWindowW;
        let class: Vec<u16> = "JFWUI2\0".encode_utf16().collect();
        unsafe { !FindWindowW(class.as_ptr(), std::ptr::null()).is_null() }
    }

    fn connect() -> Option<Jaws> {
        unsafe {
            let clsid: GUID = CLSIDFromProgID(w!("FreedomSci.JawsApi")).ok()?;
            let dispatch: IDispatch = CoCreateInstance(&clsid, None, CLSCTX_ALL).ok()?;
            let name = w!("SayString");
            let names = [PCWSTR(name.as_ptr())];
            let mut id = 0i32;
            dispatch.GetIDsOfNames(&GUID::zeroed(), names.as_ptr(), 1, 0, &mut id).ok()?;
            Some(Jaws { dispatch, say_string: id })
        }
    }

    fn speak(&self, text: &str, interrupt: bool) -> bool {
        // Arguments go in reverse order: flush, then the text.
        let mut args = [VARIANT::from(interrupt), VARIANT::from(BSTR::from(text))];
        let params = DISPPARAMS {
            rgvarg: args.as_mut_ptr(),
            rgdispidNamedArgs: std::ptr::null_mut(),
            cArgs: 2,
            cNamedArgs: 0,
        };
        unsafe {
            self.dispatch
                .Invoke(self.say_string, &GUID::zeroed(), 0, DISPATCH_METHOD, &params, None, None, None)
                .is_ok()
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Backend {
    Nvda,
    Jaws,
    Uia,
}

struct Speech {
    nvda: Option<Nvda>,
    nvda_tried: bool,
    jaws: Option<Jaws>,
    backend: Backend,
    checked: Option<Instant>,
    window: isize,
    /// Collects announcements instead of speaking them, for tests and replays.
    sink: Option<Box<dyn FnMut(&str)>>,
}

thread_local! {
    static SPEECH: RefCell<Speech> = RefCell::new(Speech {
        nvda: None,
        nvda_tried: false,
        jaws: None,
        backend: Backend::Uia,
        checked: None,
        window: 0,
        sink: None,
    });
}

impl Speech {
    fn choose(&mut self) {
        if self.checked.is_some_and(|at| at.elapsed() < Duration::from_secs(3)) {
            return;
        }
        self.checked = Some(Instant::now());
        if !self.nvda_tried {
            self.nvda_tried = true;
            self.nvda = Nvda::load();
        }
        if self.nvda.as_ref().is_some_and(Nvda::running) {
            self.backend = Backend::Nvda;
            return;
        }
        if Jaws::running() {
            if self.jaws.is_none() {
                self.jaws = Jaws::connect();
            }
            if self.jaws.is_some() {
                self.backend = Backend::Jaws;
                return;
            }
        } else {
            self.jaws = None;
        }
        self.backend = Backend::Uia;
    }

    fn uia(&self, text: &str, interrupt: bool) {
        if self.window == 0 {
            return;
        }
        unsafe {
            if !UiaClientsAreListening().as_bool() {
                return;
            }
            let Ok(provider) = UiaHostProviderFromHwnd(HWND(self.window as *mut _)) else { return };
            let processing = if interrupt { NotificationProcessing_ImportantMostRecent } else { NotificationProcessing_ImportantAll };
            let _ = UiaRaiseNotificationEvent(
                &provider,
                NotificationKind_Other,
                processing,
                &BSTR::from(text),
                &BSTR::from("AccessTerm"),
            );
        }
    }

    fn speak(&mut self, text: &str, interrupt: bool) {
        if let Some(sink) = self.sink.as_mut() {
            sink(text);
            return;
        }
        // Diagnostic: ACCESSTERM_SPEECH_LOG sends every announcement to a file instead of a
        // screen reader, marked ! when it interrupts, for checking what would be said.
        if let Some(path) = std::env::var_os("ACCESSTERM_SPEECH_LOG") {
            use std::io::Write;
            if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(file, "{}{}", if interrupt { "! " } else { "  " }, text.replace('\n', " / "));
            }
            return;
        }
        self.choose();
        match self.backend {
            Backend::Nvda => {
                if let Some(nvda) = &self.nvda {
                    nvda.speak(text, interrupt);
                }
            }
            Backend::Jaws => {
                let ok = self.jaws.as_ref().is_some_and(|j| j.speak(text, interrupt));
                if !ok {
                    self.jaws = None;
                    self.checked = None;
                    self.uia(text, interrupt);
                }
            }
            Backend::Uia => self.uia(text, interrupt),
        }
    }
}

/// Speaks `text`. `interrupt` cuts off whatever is being said first; otherwise it queues.
pub fn speak(text: &str, interrupt: bool) {
    if text.trim().is_empty() {
        return;
    }
    SPEECH.with(|s| s.borrow_mut().speak(text, interrupt));
}

/// The window UI Automation notifications are raised on: the active terminal window.
pub fn set_window(hwnd: isize) {
    SPEECH.with(|s| s.borrow_mut().window = hwnd);
}

/// Sends announcements to `sink` instead of a screen reader.
#[allow(dead_code)]
pub fn set_sink(sink: Option<Box<dyn FnMut(&str)>>) {
    SPEECH.with(|s| s.borrow_mut().sink = sink);
}

/// The name of the screen reader announcements are going to, for the About box.
pub fn backend_name() -> &'static str {
    SPEECH.with(|s| {
        let mut s = s.borrow_mut();
        s.checked = None;
        s.choose();
        match s.backend {
            Backend::Nvda => "NVDA",
            Backend::Jaws => "JAWS",
            Backend::Uia => "UI Automation notifications (Narrator and others)",
        }
    })
}
