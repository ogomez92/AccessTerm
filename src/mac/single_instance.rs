//! One AccessTerm at a time: starting it again, from a terminal say, opens a new tab in the one
//! already running. The Mac's counterpart of src/single_instance.rs, on a socket in the folder
//! AccessTerm keeps its settings in, which only this user can open. A lock beside it says
//! whether a copy is running: it goes with the process, however that ends.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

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

const REQUEST_LIMIT: u64 = 64 * 1024;

fn queue() -> &'static Mutex<VecDeque<Request>> {
    static QUEUE: OnceLock<Mutex<VecDeque<Request>>> = OnceLock::new();
    QUEUE.get_or_init(|| Mutex::new(VecDeque::new()))
}

/// Launches other copies forwarded here, for the windows' timer to open as tabs.
pub fn take_requests() -> Vec<Request> {
    queue().lock().map(|mut q| q.drain(..).collect()).unwrap_or_default()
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
    claim_in(&crate::settings::app_data_dir(), launch)
}

fn claim_in(folder: &std::path::Path, launch: &crate::launch::Launch) -> Role {
    let _ = std::fs::create_dir_all(folder);
    crate::acl::restrict_to_owner(folder);
    let socket = folder.join("instance.sock");
    // Without a lock to go by, run on our own rather than not at all.
    let Ok(lock) = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(folder.join("instance.lock")) else {
        return Role::Primary;
    };
    for _ in 0..10 {
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            // Held for as long as this process runs.
            std::mem::forget(lock);
            // Whoever left a socket here is gone: they had no lock.
            let _ = std::fs::remove_file(&socket);
            if let Ok(listener) = UnixListener::bind(&socket) {
                let _ = std::thread::Builder::new().name("single-instance".into()).spawn(move || serve(listener));
            }
            return Role::Primary;
        }
        if forward(&socket, launch).is_some() {
            return Role::Forwarded;
        }
        // The other copy is starting or closing.
        std::thread::sleep(Duration::from_millis(200));
    }
    Role::Primary
}

/// Sends the launch to the running copy. None when it did not take it.
fn forward(socket: &std::path::Path, launch: &crate::launch::Launch) -> Option<()> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(3))).ok()?;
    stream.write_all(&serde_json::to_vec(&Request::from_launch(launch)).ok()?).ok()?;
    stream.shutdown(std::net::Shutdown::Write).ok()?;
    let mut reply = [0u8; 2];
    stream.read_exact(&mut reply).ok()?;
    (&reply == b"ok").then_some(())
}

/// Whether the other end is run by this user.
fn same_user(stream: &UnixStream) -> bool {
    let (mut user, mut group) = (0, 0);
    unsafe { libc::getpeereid(stream.as_raw_fd(), &mut user, &mut group) == 0 && user == libc::geteuid() }
}

fn serve(listener: UnixListener) {
    for mut stream in listener.incoming().flatten() {
        if !same_user(&stream) || stream.set_read_timeout(Some(Duration::from_secs(3))).is_err() {
            continue;
        }
        let mut body = Vec::new();
        if Read::by_ref(&mut stream).take(REQUEST_LIMIT).read_to_end(&mut body).is_err() {
            continue;
        }
        if let Ok(request) = serde_json::from_slice::<Request>(&body) {
            if let Ok(mut q) = queue().lock() {
                q.push_back(request);
            }
            let _ = stream.write_all(b"ok");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_launch_is_handed_to_the_first() {
        // /tmp, since a socket's path has to be short.
        let folder = std::path::PathBuf::from(format!("/tmp/accessterm-instance-{}", std::process::id()));
        let launch = |command: &str| crate::launch::Launch { command: Some(command.into()), ..Default::default() };
        assert!(matches!(claim_in(&folder, &launch("first")), Role::Primary));
        assert!(matches!(claim_in(&folder, &launch("second")), Role::Forwarded));
        let taken = take_requests();
        assert_eq!(taken.iter().map(|r| r.command.as_deref()).collect::<Vec<_>>(), [Some("second")]);
        let _ = std::fs::remove_dir_all(&folder);
    }
}
