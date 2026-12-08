//! One AccessTerm per user and Windows session: starting it again -- from a shortcut, the Run
//! dialog, a folder in Explorer -- opens a new tab in the one already running, in the folder
//! and with the command asked for, and brings its window to the front. One copy also means
//! one remote access server, not two fighting over the same port.
//!
//! The running copy listens on a named pipe. Its name has the Windows session in it, and the
//! folder AccessTerm keeps its settings in, so a portable copy elsewhere with settings of its
//! own is a separate AccessTerm. The pipe takes no connections from other computers, and
//! each side checks that the other is run by the same Windows user before trusting it.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::EqualSid;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_IDENTIFICATION,
    SECURITY_SQOS_PRESENT, WriteFile,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId,
    PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, WaitNamedPipeW,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;

/// What a second launch asks of the first: the same as its own command line said.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Request {
    pub dir: Option<String>,
    pub command: Option<String>,
    pub shell: Option<String>,
}

impl Request {
    pub fn from_launch(launch: &crate::launch::Launch) -> Request {
        Request {
            dir: launch.dir.as_ref().map(|d| d.to_string_lossy().into_owned()),
            command: launch.command.clone(),
            shell: launch.shell.clone(),
        }
    }

    pub fn into_launch(self) -> crate::launch::Launch {
        crate::launch::Launch {
            dir: self.dir.map(std::path::PathBuf::from).filter(|d| d.is_dir()),
            command: self.command,
            shell: self.shell,
        }
    }
}

const REQUEST_LIMIT: usize = 64 * 1024;

fn queue() -> &'static Mutex<VecDeque<Request>> {
    static QUEUE: OnceLock<Mutex<VecDeque<Request>>> = OnceLock::new();
    QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// Launches other copies forwarded here, for the windows' timer to open as tabs.
pub fn take_requests() -> Vec<Request> {
    queue().lock().map(|mut q| q.drain(..).collect()).unwrap_or_default()
}

fn pipe_name() -> Vec<u16> {
    let mut session = 0u32;
    unsafe {
        ProcessIdToSessionId(GetCurrentProcessId(), &mut session);
    }
    // A short, stable tag for the settings folder (FNV-1a), so the name stays short.
    let folder = crate::settings::app_data_dir().to_string_lossy().to_lowercase();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in folder.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!(r"\\.\pipe\AccessTerm-{session}-{hash:016x}").encode_utf16().chain(Some(0)).collect()
}

/// Whether process `pid` is run by this user, and with the same rights: a launch as
/// administrator is not handed to a copy running without, or the other way round.
fn same_user(pid: u32) -> bool {
    match (crate::acl::identity(None), crate::acl::identity(Some(pid))) {
        (Some(mine), Some(theirs)) => {
            mine.elevated == theirs.elevated && unsafe { EqualSid(mine.sid.as_ptr() as *mut _, theirs.sid.as_ptr() as *mut _) != 0 }
        }
        _ => false,
    }
}

/// Reads exactly `buffer.len()` bytes: a pipe in byte mode may hand a message over in pieces.
unsafe fn read_exact(pipe: HANDLE, buffer: &mut [u8]) -> bool {
    let mut done = 0;
    while done < buffer.len() {
        let mut read = 0u32;
        let ok = unsafe { ReadFile(pipe, buffer[done..].as_mut_ptr(), (buffer.len() - done) as u32, &mut read, std::ptr::null_mut()) } != 0;
        if !ok || read == 0 {
            return false;
        }
        done += read as usize;
    }
    true
}

unsafe fn write_all(pipe: HANDLE, bytes: &[u8]) -> bool {
    let mut written = 0u32;
    unsafe { WriteFile(pipe, bytes.as_ptr(), bytes.len() as u32, &mut written, std::ptr::null_mut()) != 0 && written as usize == bytes.len() }
}

/// What this launch should do.
pub enum Role {
    /// Another copy took the launch; this one should exit.
    Forwarded,
    /// This is the copy that runs.
    Primary,
}

/// Hands the launch to a copy already running, or becomes the one that runs.
pub fn claim(launch: &crate::launch::Launch) -> Role {
    let name = pipe_name();
    for _ in 0..3 {
        if forward(&name, launch) {
            return Role::Forwarded;
        }
        // Only this user may open it, whatever the default would allow.
        let pipe = crate::acl::with_owner_only(|security| unsafe {
            CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                4096,
                REQUEST_LIMIT as u32,
                0,
                security,
            )
        });
        if pipe != INVALID_HANDLE_VALUE {
            let pipe = pipe as usize;
            let _ = std::thread::Builder::new().name("single-instance".into()).spawn(move || serve(pipe as HANDLE));
            return Role::Primary;
        }
        // Another copy made the pipe between our two looks; it should answer now.
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    // Something holds the name and will not answer (a copy run as administrator, say):
    // run on our own rather than not at all.
    Role::Primary
}

/// Sends the launch to the running copy. False when there is none to send it to.
fn forward(name: &[u16], launch: &crate::launch::Launch) -> bool {
    unsafe {
        let mut pipe = INVALID_HANDLE_VALUE;
        for _ in 0..10 {
            // The pipe's owner may learn who connected, but not act as this user.
            pipe = CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            );
            if pipe != INVALID_HANDLE_VALUE {
                break;
            }
            if GetLastError() != ERROR_PIPE_BUSY {
                return false;
            }
            WaitNamedPipeW(name.as_ptr(), 500);
        }
        if pipe == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut server = 0u32;
        if GetNamedPipeServerProcessId(pipe, &mut server) == 0 || !same_user(server) {
            CloseHandle(pipe);
            return false;
        }
        // The running copy may bring its window to the front: it is doing what this launch,
        // which the user just started, asked.
        windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(server);
        // The request, after its length.
        let body = serde_json::to_vec(&Request::from_launch(launch)).unwrap_or_default();
        let sent = body.len() <= REQUEST_LIMIT && write_all(pipe, &(body.len() as u32).to_le_bytes()) && write_all(pipe, &body);
        // The reply says it was taken; the pipe closing first means it was not.
        let mut reply = [0u8; 2];
        let answered = sent && read_exact(pipe, &mut reply) && &reply == b"ok";
        CloseHandle(pipe);
        answered
    }
}

fn serve(pipe: HANDLE) {
    loop {
        unsafe {
            let connected = ConnectNamedPipe(pipe, std::ptr::null_mut()) != 0 || GetLastError() == 535; // ERROR_PIPE_CONNECTED
            if connected {
                let mut client = 0u32;
                if GetNamedPipeClientProcessId(pipe, &mut client) != 0 && same_user(client) {
                    let mut length = [0u8; 4];
                    if read_exact(pipe, &mut length) {
                        let length = u32::from_le_bytes(length) as usize;
                        let mut buffer = vec![0u8; length.min(REQUEST_LIMIT)];
                        if length <= REQUEST_LIMIT && read_exact(pipe, &mut buffer) {
                            if let Ok(request) = serde_json::from_slice::<Request>(&buffer) {
                                if let Ok(mut q) = queue().lock() {
                                    q.push_back(request);
                                }
                                write_all(pipe, b"ok");
                            }
                        }
                    }
                }
            }
            DisconnectNamedPipe(pipe);
        }
    }
}
