//! The Windows pseudo console (ConPTY): the shell runs attached to it, and its screen comes
//! back as VT output on a pipe -- the Windows counterpart of forkpty on the Mac.
//!
//! Three threads per terminal, so the UI thread never blocks on a pipe:
//! - a reader, draining the output pipe and handing chunks to the sink;
//! - a writer, feeding queued input to the input pipe (a write can block while the console
//!   host is busy, and that must not freeze the window);
//! - a watcher, waiting for the shell to exit. When it does, the pseudo console is closed,
//!   which ends the output pipe; the reader delivers what was left and then the exit, in
//!   that order, so the last lines a shell printed are never lost behind its exit.

use std::ffi::c_void;
use std::io;
use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows_sys::Win32::System::Console::{COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList, STARTF_USESTDHANDLES,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};

/// What the pseudo console says, delivered on the reader thread.
pub enum PtyEvent {
    Data(Vec<u8>),
    /// The shell has exited and everything it printed has been delivered.
    Exited(Option<u32>),
}

/// A handle the threads can share. Raw handles are plain numbers to the kernel.
#[derive(Clone, Copy)]
struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}
unsafe impl Sync for SendHandle {}

#[derive(Clone, Copy)]
struct SendPcon(HPCON);
unsafe impl Send for SendPcon {}
unsafe impl Sync for SendPcon {}

pub struct Pty {
    pcon: Arc<Mutex<Option<SendPcon>>>,
    process: SendHandle,
    input: Sender<Vec<u8>>,
    #[allow(dead_code)]
    pub pid: u32,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The environment block CreateProcessW wants: NAME=value strings, NUL-separated, sorted by
/// name without regard to case, ending in two NULs.
fn environment_block(env: &[(String, String)]) -> Vec<u16> {
    let mut vars: Vec<&(String, String)> = env.iter().collect();
    vars.sort_by(|a, b| {
        a.0.to_uppercase().encode_utf16().cmp(b.0.to_uppercase().encode_utf16())
    });
    let mut block = Vec::new();
    for (name, value) in vars {
        block.extend(format!("{name}={value}").encode_utf16());
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

fn close_pcon(pcon: &Arc<Mutex<Option<SendPcon>>>) {
    let taken = pcon.lock().ok().and_then(|mut slot| slot.take());
    if let Some(SendPcon(handle)) = taken {
        unsafe { ClosePseudoConsole(handle) };
    }
}

impl Pty {
    /// Starts `command_line` attached to a new pseudo console of `cols` by `rows`.
    pub fn spawn(
        command_line: &str,
        env: &[(String, String)],
        cwd: &Path,
        cols: i16,
        rows: i16,
        sink: Box<dyn Fn(PtyEvent) + Send + 'static>,
    ) -> io::Result<Pty> {
        unsafe {
            let mut in_read: HANDLE = std::ptr::null_mut();
            let mut in_write: HANDLE = std::ptr::null_mut();
            let mut out_read: HANDLE = std::ptr::null_mut();
            let mut out_write: HANDLE = std::ptr::null_mut();
            if CreatePipe(&mut in_read, &mut in_write, std::ptr::null(), 0) == 0
                || CreatePipe(&mut out_read, &mut out_write, std::ptr::null(), 0) == 0
            {
                return Err(io::Error::last_os_error());
            }

            let mut pcon: HPCON = 0 as HPCON;
            let hr = CreatePseudoConsole(COORD { X: cols, Y: rows }, in_read, out_write, 0, &mut pcon);
            if hr < 0 {
                return Err(io::Error::other(format!("CreatePseudoConsole failed: 0x{hr:08x}")));
            }

            // The attribute list that attaches the child to the pseudo console.
            let mut size: usize = 0;
            InitializeProcThreadAttributeList(std::ptr::null_mut(), 1, 0, &mut size);
            let mut list_storage = vec![0u8; size];
            let list = list_storage.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
            if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
                return Err(io::Error::last_os_error());
            }
            // The value is the HPCON itself, not a pointer to it.
            if UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                pcon as *const c_void,
                std::mem::size_of::<HPCON>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }

            let mut startup: STARTUPINFOEXW = std::mem::zeroed();
            startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            startup.lpAttributeList = list;
            // Without this a child inherits the parent's own standard handles whenever the
            // parent has any (run from a console, or with redirected output), and writes
            // there instead of to the pseudo console.
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
            startup.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
            startup.StartupInfo.hStdError = INVALID_HANDLE_VALUE;

            let mut info: PROCESS_INFORMATION = std::mem::zeroed();
            let mut command = wide(command_line);
            let env_block = environment_block(env);
            let cwd_wide = wide(&cwd.to_string_lossy());
            let ok = CreateProcessW(
                std::ptr::null(),
                command.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                env_block.as_ptr() as *const c_void,
                cwd_wide.as_ptr(),
                &startup.StartupInfo,
                &mut info,
            );
            DeleteProcThreadAttributeList(list);
            if ok == 0 {
                let error = io::Error::last_os_error();
                ClosePseudoConsole(pcon);
                CloseHandle(in_read);
                CloseHandle(in_write);
                CloseHandle(out_read);
                CloseHandle(out_write);
                return Err(error);
            }
            CloseHandle(info.hThread);
            // The console host holds its own copies of these ends now.
            CloseHandle(in_read);
            CloseHandle(out_write);

            let pcon = Arc::new(Mutex::new(Some(SendPcon(pcon))));
            let exit_code: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));

            // Writer.
            let (input, queue) = channel::<Vec<u8>>();
            let writer = SendHandle(in_write);
            std::thread::Builder::new().name("pty-writer".into()).spawn(move || {
                let writer = writer;
                for bytes in queue {
                    let mut offset = 0;
                    while offset < bytes.len() {
                        let mut written: u32 = 0;
                        let ok = WriteFile(
                            writer.0,
                            bytes[offset..].as_ptr(),
                            (bytes.len() - offset) as u32,
                            &mut written,
                            std::ptr::null_mut(),
                        );
                        if ok == 0 || written == 0 {
                            break;
                        }
                        offset += written as usize;
                    }
                }
                CloseHandle(writer.0);
            })?;

            // Reader.
            let reader = SendHandle(out_read);
            let reader_exit = exit_code.clone();
            std::thread::Builder::new().name("pty-reader".into()).spawn(move || {
                let reader = reader;
                let mut buffer = vec![0u8; 65536];
                loop {
                    let mut read: u32 = 0;
                    let ok = ReadFile(
                        reader.0,
                        buffer.as_mut_ptr(),
                        buffer.len() as u32,
                        &mut read,
                        std::ptr::null_mut(),
                    );
                    if ok == 0 || read == 0 {
                        let _ = GetLastError();
                        break;
                    }
                    sink(PtyEvent::Data(buffer[..read as usize].to_vec()));
                }
                CloseHandle(reader.0);
                let code = reader_exit.lock().ok().and_then(|c| *c);
                sink(PtyEvent::Exited(code));
            })?;

            // Watcher.
            let process = SendHandle(info.hProcess);
            let watcher_pcon = pcon.clone();
            let watcher_exit = exit_code.clone();
            std::thread::Builder::new().name("pty-watcher".into()).spawn(move || {
                let process = process;
                if WaitForSingleObject(process.0, INFINITE) == WAIT_OBJECT_0 {
                    let mut code: u32 = 0;
                    if GetExitCodeProcess(process.0, &mut code) != 0 {
                        if let Ok(mut slot) = watcher_exit.lock() {
                            *slot = Some(code);
                        }
                    }
                }
                // Ends the output pipe, so the reader drains and reports the exit.
                close_pcon(&watcher_pcon);
            })?;

            Ok(Pty { pcon, process: SendHandle(info.hProcess), input, pid: info.dwProcessId })
        }
    }

    /// Queues bytes for the shell. Never blocks.
    pub fn write(&self, bytes: &[u8]) {
        if !bytes.is_empty() {
            let _ = self.input.send(bytes.to_vec());
        }
    }

    /// Ends the terminal. Closing the pseudo console is the console's hangup: every process
    /// attached to it gets CTRL_CLOSE_EVENT, the way a closing terminal sends SIGHUP. Done
    /// off the UI thread, since closing waits for the console host to finish. The shell is
    /// killed outright if it is still there a few seconds later.
    pub fn terminate(&self) {
        let pcon = self.pcon.clone();
        let process = self.process;
        let _ = std::thread::Builder::new().name("pty-close".into()).spawn(move || {
            let process = process;
            close_pcon(&pcon);
            unsafe {
                if WaitForSingleObject(process.0, 3000) != WAIT_OBJECT_0 {
                    TerminateProcess(process.0, 1);
                }
            }
        });
    }
}
