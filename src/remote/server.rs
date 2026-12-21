//! The remote access server: HTTPS for the page and sign-in, and a WebSocket for the terminals,
//! on threads of their own so the windows never wait on the network.
//!
//! - A supervisor thread keeps one listener per address of the chosen adapters, starting
//!   listeners as addresses appear (Tailscale connecting after AccessTerm started) and
//!   stopping them as they go or when the settings change.
//! - Each connection gets a thread: TLS first, then one HTTP request; the WebSocket stays.
//!   Connections are capped, in all and per address, and a request must arrive within a
//!   few seconds.

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::{Duration, Instant};

use rustls::{ServerConnection, StreamOwned};
use serde_json::Value;
use tungstenite::protocol::{Role, WebSocketConfig};
use tungstenite::{Message, WebSocket};

use super::{Action, Inbound, RemoteKey, shared};

pub struct Config {
    pub username: String,
    pub password_hash: String,
    pub port: u16,
    pub interfaces: Vec<String>,
    pub tls: Arc<rustls::ServerConfig>,
    pub generation: u64,
}

/// Connections that have not yet shown a session: one request each, then gone.
const MAX_REQUESTS: usize = 64;
const MAX_REQUESTS_PER_ADDRESS: usize = 16;
/// Signed-in sockets have a pool of their own, so a flood of strangers cannot keep you out.
const MAX_SOCKETS: usize = 32;
const MAX_SOCKETS_PER_ADDRESS: usize = 16;
const HEADER_LIMIT: usize = 16 * 1024;
const BODY_LIMIT: usize = 8 * 1024;
/// The handshake and the whole request must arrive within this.
const REQUEST_TIME: Duration = Duration::from_secs(5);
/// How long a socket read waits before looking for something to send.
const POLL: Duration = Duration::from_millis(25);
const PING_EVERY: Duration = Duration::from_secs(20);
const SILENT_LIMIT: Duration = Duration::from_secs(70);
/// The most a browser may send in one message: a long paste.
const MESSAGE_LIMIT: usize = 1 << 20;
const COOKIE: &str = "__Host-accessterm";

const APP_HTML: &str = include_str!("web/app.html");
const LOGIN_HTML: &str = include_str!("web/login.html");
const APP_JS: &str = include_str!("web/app.js");
const STYLE_CSS: &str = include_str!("web/style.css");


/// A diagnostic log of connections, written only when ACCESSTERM_REMOTE_LOG names a file.
fn debug_log(text: &str) {
    static PATH: OnceLock<Option<String>> = OnceLock::new();
    let Some(path) = PATH.get_or_init(|| std::env::var("ACCESSTERM_REMOTE_LOG").ok().filter(|p| !p.is_empty())) else { return };
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{text}");
    }
}

/// One pool of connections: how many in all, and from each address (see net::address_key).
struct Pool {
    total: usize,
    per_address: HashMap<IpAddr, usize>,
    max_total: usize,
    max_per_address: usize,
}

fn pool(sockets: bool) -> &'static Mutex<Pool> {
    static REQUESTS: OnceLock<Mutex<Pool>> = OnceLock::new();
    static SOCKETS: OnceLock<Mutex<Pool>> = OnceLock::new();
    let (cell, max_total, max_per_address) =
        if sockets { (&SOCKETS, MAX_SOCKETS, MAX_SOCKETS_PER_ADDRESS) } else { (&REQUESTS, MAX_REQUESTS, MAX_REQUESTS_PER_ADDRESS) };
    cell.get_or_init(|| Mutex::new(Pool { total: 0, per_address: HashMap::new(), max_total, max_per_address }))
}

/// Holds a place in a pool while a connection lives.
struct Slot {
    key: IpAddr,
    sockets: bool,
}

impl Slot {
    fn take(address: IpAddr, sockets: bool) -> Option<Slot> {
        let key = super::net::address_key(address);
        let mut pool = pool(sockets).lock().ok()?;
        let count = pool.per_address.get(&key).copied().unwrap_or(0);
        if count >= pool.max_per_address || pool.total >= pool.max_total {
            return None;
        }
        pool.per_address.insert(key, count + 1);
        pool.total += 1;
        Some(Slot { key, sockets })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Ok(mut pool) = pool(self.sockets).lock() {
            pool.total = pool.total.saturating_sub(1);
            if let Some(count) = pool.per_address.get_mut(&self.key) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    pool.per_address.remove(&self.key);
                }
            }
        }
    }
}

/// A listener that no other program can take the port of while it is open, and that, for
/// IPv6, listens on IPv6 alone.
fn bind_exclusive(address: &SocketAddr) -> std::io::Result<TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::for_address(*address), Type::STREAM, Some(Protocol::TCP))?;
    if address.is_ipv6() {
        socket.set_only_v6(true)?;
    }
    exclusive(&socket)?;
    socket.bind(&(*address).into())?;
    socket.listen(64)?;
    Ok(socket.into())
}

/// Away from Windows a port is exclusive as it is. What needs saying is that connections of a
/// copy just closed, still winding down, are no reason not to listen.
#[cfg(not(windows))]
fn exclusive(socket: &socket2::Socket) -> std::io::Result<()> {
    socket.set_reuse_address(true)
}

#[cfg(windows)]
fn exclusive(socket: &socket2::Socket) -> std::io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    let on: i32 = 1;
    let result = unsafe {
        windows_sys::Win32::Networking::WinSock::setsockopt(
            socket.as_raw_socket() as usize,
            windows_sys::Win32::Networking::WinSock::SOL_SOCKET,
            windows_sys::Win32::Networking::WinSock::SO_EXCLUSIVEADDRUSE,
            &on as *const i32 as *const u8,
            std::mem::size_of::<i32>() as i32,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn current_config() -> Option<Arc<Config>> {
    shared().config.lock().ok()?.clone()
}

fn generation() -> u64 {
    shared().generation.load(Ordering::SeqCst)
}

pub fn url_for(address: &SocketAddr) -> String {
    match address.ip() {
        IpAddr::V4(v4) => format!("https://{v4}:{}/", address.port()),
        IpAddr::V6(v6) => format!("https://[{v6}]:{}/", address.port()),
    }
}

/// Starts the supervisor, once; it runs for the life of the program, idle while remote
/// access is off.
pub fn ensure_supervisor() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("remote-supervisor".into()).spawn(supervise);
    });
}

fn supervise() {
    let mut listeners: HashMap<SocketAddr, Arc<AtomicBool>> = HashMap::new();
    let mut last_generation = 0;
    let mut reported: HashSet<String> = HashSet::new();
    loop {
        let config = current_config();
        let generation_now = generation();
        if generation_now != last_generation {
            for stop in listeners.values() {
                stop.store(true, Ordering::SeqCst);
            }
            listeners.clear();
            reported.clear();
            last_generation = generation_now;
        }
        let mut status = Vec::new();
        if let Some(config) = config.filter(|c| c.generation == generation_now) {
            let wanted: Vec<SocketAddr> =
                super::net::listen_addresses(&config.interfaces).into_iter().map(|ip| SocketAddr::new(ip, config.port)).collect();
            listeners.retain(|address, stop| {
                let keep = wanted.contains(address);
                if !keep {
                    stop.store(true, Ordering::SeqCst);
                }
                keep
            });
            for address in &wanted {
                if listeners.contains_key(address) {
                    continue;
                }
                // A listener of the configuration before may still be letting go of the port.
                let bound = bind_exclusive(address).or_else(|_| {
                    std::thread::sleep(Duration::from_millis(300));
                    bind_exclusive(address)
                });
                match bound {
                    Ok(listener) => {
                        let stop = Arc::new(AtomicBool::new(false));
                        listeners.insert(*address, stop.clone());
                        let local = *address;
                        let _ = std::thread::Builder::new().name("remote-listener".into()).spawn(move || listen(listener, stop, local));
                    }
                    Err(e) => {
                        let problem = format!("Remote access could not listen on {}: {e}", url_for(address));
                        if reported.insert(problem.clone()) {
                            if let Ok(mut hub) = shared().hub.lock() {
                                hub.notice(problem.clone());
                            }
                        }
                        status.push(problem);
                    }
                }
            }
            let mut urls: Vec<String> = listeners.keys().map(url_for).collect();
            urls.sort();
            if urls.is_empty() && status.is_empty() {
                status.push("Remote access is on, but none of the chosen network adapters is connected.".into());
            }
            status.splice(0..0, urls);
        }
        if let Ok(mut s) = shared().status.lock() {
            *s = status;
        }
        // Looks again every few seconds, or at once when the settings change.
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(250));
            if generation() != last_generation {
                break;
            }
        }
    }
}

fn listen(listener: TcpListener, stop: Arc<AtomicBool>, local: SocketAddr) {
    if listener.set_nonblocking(true).is_err() {
        return;
    }
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, peer)) => {
                let Some(slot) = Slot::take(peer.ip(), false) else { continue };
                let _ = std::thread::Builder::new().name("remote-connection".into()).spawn(move || {
                    connection(stream, peer, local, slot);
                });
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

type Tls = StreamOwned<ServerConnection, TcpStream>;

struct Request {
    method: String,
    path: String,
    query: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    /// The Host header, if it is a plain host name or address and port: it goes into headers
    /// and the page, so nothing else is let through.
    fn host(&self) -> Option<&str> {
        let host = self.header("host")?;
        let fine = !host.is_empty()
            && host.len() <= 255
            && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'));
        fine.then_some(host)
    }

    /// Whether the request came from this server's own page. Browsers send Origin with every
    /// POST and WebSocket, and a page elsewhere cannot make it say this server. Where a browser
    /// sends "null" instead (Chromium does for a form under some referrer policies),
    /// Sec-Fetch-Site, which only the browser can set, says whether the page was this site's.
    fn same_origin(&self) -> bool {
        let Some(host) = self.host() else { return false };
        match self.header("origin") {
            Some("null") => self.header("sec-fetch-site").is_some_and(|s| s.eq_ignore_ascii_case("same-origin")),
            Some(origin) => origin.eq_ignore_ascii_case(&format!("https://{host}")),
            None => false,
        }
    }

    fn session_token(&self) -> Option<String> {
        let cookies = self.header("cookie")?;
        cookies.split(';').find_map(|c| {
            let (name, value) = c.trim().split_once('=')?;
            (name == COOKIE && value.len() == 64 && value.chars().all(|c| c.is_ascii_hexdigit())).then(|| value.to_string())
        })
    }
}

fn connection(stream: TcpStream, peer: SocketAddr, local: SocketAddr, slot: Slot) {
    let Some(config) = current_config() else { return };
    // A socket accepted from a non-blocking listener is non-blocking too, on Windows.
    if stream.set_nonblocking(false).is_err() {
        return;
    }
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(REQUEST_TIME));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
    let Ok(conn) = ServerConnection::new(config.tls.clone()) else { return };
    let mut tls = StreamOwned::new(conn, stream);
    let request = match read_request(&mut tls) {
        Ok(Some(request)) => request,
        Ok(None) => return,
        Err(status) => {
            let _ = respond(&mut tls, status, &[], "text/plain; charset=utf-8", status_text(status).as_bytes(), None);
            return;
        }
    };
    // Only the listeners of the configuration now running serve.
    if config.generation != generation() {
        debug_log("connection from an older configuration");
        return;
    }
    let _ = local;
    handle(tls, request, peer.ip(), &config, slot);
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        303 => "See Other",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        _ => "Error",
    }
}

/// One request. Ok(None) when the browser hung up or never finished the handshake (it
/// refused the certificate, say).
fn read_request(tls: &mut Tls) -> Result<Option<Request>, u16> {
    let started = Instant::now();
    let mut buffer = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        if buffer.len() > HEADER_LIMIT {
            return Err(413);
        }
        // One deadline for the handshake and the whole request, however it trickles in.
        let Some(left) = REQUEST_TIME.checked_sub(started.elapsed()).filter(|l| !l.is_zero()) else { return Ok(None) };
        let _ = tls.sock.set_read_timeout(Some(left));
        match tls.read(&mut chunk) {
            Ok(0) => return Ok(None),
            Err(e) => {
                debug_log(&format!("request read failed: {e}"));
                return Ok(None);
            }
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
        }
    };
    let head = std::str::from_utf8(&buffer[..header_end]).map_err(|_| 400u16)?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().ok_or(400u16)?.split(' ');
    let method = first.next().ok_or(400u16)?.to_string();
    let target = first.next().ok_or(400u16)?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(400u16)?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    let mut request = Request { method, path: path.to_string(), query: query.to_string(), headers, body: Vec::new() };
    let length: usize = request.header("content-length").map(|l| l.parse().map_err(|_| 400u16)).transpose()?.unwrap_or(0);
    if length > BODY_LIMIT {
        return Err(413);
    }
    let mut body = buffer[header_end + 4..].to_vec();
    while body.len() < length {
        let Some(left) = REQUEST_TIME.checked_sub(started.elapsed()).filter(|l| !l.is_zero()) else { return Ok(None) };
        let _ = tls.sock.set_read_timeout(Some(left));
        match tls.read(&mut chunk) {
            Ok(0) | Err(_) => return Ok(None),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(length);
    request.body = body;
    Ok(Some(request))
}

/// Headers every response carries: nothing is cached, framed, sniffed or given a referrer,
/// and the page may run only its own script and talk only to this server.
fn security_headers(host: Option<&str>) -> String {
    let connect = match host {
        Some(host) => format!("'self' wss://{host}"),
        None => "'self'".to_string(),
    };
    format!(
        "Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src {connect}; \
         form-action 'self'; frame-ancestors 'none'; base-uri 'none'\r\n\
         X-Content-Type-Options: nosniff\r\n\
         X-Frame-Options: DENY\r\n\
         Referrer-Policy: same-origin\r\n\
         Cross-Origin-Opener-Policy: same-origin\r\n\
         Cross-Origin-Resource-Policy: same-origin\r\n\
         Permissions-Policy: camera=(), microphone=(), geolocation=()\r\n\
         Cache-Control: no-store\r\n"
    )
}

fn respond(tls: &mut Tls, status: u16, extra: &[String], content_type: &str, body: &[u8], host: Option<&str>) -> std::io::Result<()> {
    let mut head = format!("HTTP/1.1 {status} {}\r\n", status_text(status));
    head.push_str(&security_headers(host));
    for header in extra {
        head.push_str(header);
        head.push_str("\r\n");
    }
    head.push_str(&format!("Content-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len()));
    tls.write_all(head.as_bytes())?;
    tls.write_all(body)?;
    tls.flush()?;
    tls.conn.send_close_notify();
    let _ = tls.flush();
    Ok(())
}

fn redirect(tls: &mut Tls, to: &str, extra: &[String], host: Option<&str>) {
    let mut headers = vec![format!("Location: {to}")];
    headers.extend_from_slice(extra);
    let _ = respond(tls, 303, &headers, "text/plain; charset=utf-8", b"", host);
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;")
}

/// The sign-in page, with a message if there is one. The fields are described by it, so it
/// is heard on arriving in them even when the alert itself is not; they are marked invalid
/// only when what was typed was wrong.
fn login_page(message: &str, wrong: bool) -> String {
    let error = if message.is_empty() {
        String::new()
    } else {
        format!(r#"<p id="error" class="error" role="alert">{}</p>"#, escape_html(message))
    };
    let attributes = match (message.is_empty(), wrong) {
        (true, _) => "",
        (false, true) => r#" aria-describedby="error" aria-invalid="true""#,
        (false, false) => r#" aria-describedby="error""#,
    };
    LOGIN_HTML.replace("{error}", &error).replace("{field_attrs}", attributes)
}

fn handle(mut tls: Tls, request: Request, peer: IpAddr, config: &Config, slot: Slot) {
    let host = request.host().map(str::to_string);
    let host = host.as_deref();
    if host.is_none() {
        let _ = respond(&mut tls, 400, &[], "text/plain; charset=utf-8", b"Bad Request", None);
        return;
    }
    let signed_in = request.session_token().is_some_and(|t| shared().auth.lock().map(|mut a| a.check(&t)).unwrap_or(false));
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/") => {
            if signed_in {
                let _ = respond(&mut tls, 200, &[], "text/html; charset=utf-8", APP_HTML.as_bytes(), host);
            } else {
                redirect(&mut tls, "/login", &[], host);
            }
        }
        ("GET", "/login") => {
            if signed_in {
                redirect(&mut tls, "/", &[], host);
                return;
            }
            let message = match request.query.as_str() {
                "failed" => "The user name or password is not right.",
                "locked" => "Too many attempts. Wait a while, then try again.",
                "busy" => "A sign-in from here is already being checked. Try again in a moment.",
                "expired" => "You were signed out. Sign in again.",
                _ => "",
            };
            let wrong = request.query == "failed";
            let _ = respond(&mut tls, 200, &[], "text/html; charset=utf-8", login_page(message, wrong).as_bytes(), host);
        }
        ("POST", "/login") => login(&mut tls, &request, peer, config, host),
        ("POST", "/logout") => {
            if !request.same_origin() {
                let _ = respond(&mut tls, 403, &[], "text/plain; charset=utf-8", b"Forbidden", host);
                return;
            }
            if let Some(token) = request.session_token() {
                if let Ok(mut auth) = shared().auth.lock() {
                    auth.sign_out(&token);
                }
            }
            let clear = format!("Set-Cookie: {COOKIE}=; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=0");
            redirect(&mut tls, "/login", &[clear], host);
        }
        ("GET", "/app.js") => {
            let _ = respond(&mut tls, 200, &[], "text/javascript; charset=utf-8", APP_JS.as_bytes(), host);
        }
        // Browsers ask for an icon on their own; there is none, and saying so is not an error.
        ("GET", "/favicon.ico") => {
            let _ = respond(&mut tls, 204, &[], "image/x-icon", b"", host);
        }
        ("GET", "/style.css") => {
            let _ = respond(&mut tls, 200, &[], "text/css; charset=utf-8", STYLE_CSS.as_bytes(), host);
        }
        ("GET", "/ws") => {
            let token = request.session_token();
            let upgrade = request.header("upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
            let key = request.header("sec-websocket-key").map(str::to_string);
            match (signed_in, request.same_origin(), upgrade, key, token) {
                (true, true, true, Some(key), Some(token)) => {
                    // Signed in: from the pool for strangers to the one for sessions.
                    let Some(socket_slot) = Slot::take(peer, true) else {
                        let _ = respond(&mut tls, 429, &[], "text/plain; charset=utf-8", b"Too Many Requests", host);
                        return;
                    };
                    drop(slot);
                    websocket(tls, &key, token, config.generation, socket_slot)
                }
                (false, ..) => {
                    let _ = respond(&mut tls, 403, &[], "text/plain; charset=utf-8", b"signed out", host);
                }
                _ => {
                    let _ = respond(&mut tls, 400, &[], "text/plain; charset=utf-8", b"Bad Request", host);
                }
            }
        }
        (_, "/" | "/login" | "/logout" | "/ws" | "/app.js" | "/style.css") => {
            let _ = respond(&mut tls, 405, &[], "text/plain; charset=utf-8", b"Method Not Allowed", host);
        }
        _ => {
            let _ = respond(&mut tls, 404, &[], "text/plain; charset=utf-8", b"Not Found", host);
        }
    }
}

fn form_value(body: &str, name: &str) -> String {
    body.split('&')
        .find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (percent_decode(k) == name).then(|| percent_decode(v))
        })
        .unwrap_or_default()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| (b as char).to_digit(16);
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(high), Some(low)) => {
                        out.push((high * 16 + low) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn login(tls: &mut Tls, request: &Request, peer: IpAddr, config: &Config, host: Option<&str>) {
    if !request.same_origin() {
        let _ = respond(tls, 403, &[], "text/plain; charset=utf-8", b"Forbidden", host);
        return;
    }
    // One check at a time per address, and the lockout counted before it, so guesses sent
    // side by side are not each let through before the first failure is counted.
    let begun = shared().auth.lock().map(|mut a| a.begin_attempt(peer));
    match begun {
        Ok(Ok(())) => {}
        Ok(Err(super::auth::Refusal::Locked)) | Err(_) => {
            redirect(tls, "/login?locked", &[], host);
            return;
        }
        Ok(Err(super::auth::Refusal::Busy)) => {
            redirect(tls, "/login?busy", &[], host);
            return;
        }
    }
    let body = String::from_utf8_lossy(&request.body).into_owned();
    let (username, password) = (form_value(&body, "username"), form_value(&body, "password"));
    // Checked outside the lock: a check takes a good part of a second, on purpose.
    let ok = super::auth::verify(username.trim(), &password, &config.username, &config.password_hash);
    let Ok(mut auth) = shared().auth.lock() else { return };
    auth.end_attempt(peer);
    if ok {
        let token = auth.succeeded(peer);
        drop(auth);
        if let Ok(mut hub) = shared().hub.lock() {
            hub.notice(format!("Remote sign-in from {peer}"));
        }
        let cookie = format!("Set-Cookie: {COOKIE}={token}; Path=/; Secure; HttpOnly; SameSite=Strict; Max-Age=604800");
        redirect(tls, "/", &[cookie], host);
    } else {
        let locked = auth.failed(peer);
        drop(auth);
        let notice = match locked {
            Some(wait) => format!("Remote sign-in failed from {peer}; locked out for {} seconds", wait.as_secs()),
            None => format!("Remote sign-in failed from {peer}"),
        };
        if let Ok(mut hub) = shared().hub.lock() {
            hub.notice(notice);
        }
        redirect(tls, if locked.is_some() { "/login?locked" } else { "/login?failed" }, &[], host);
    }
}

fn websocket(mut tls: Tls, key: &str, token: String, config_generation: u64, _slot: Slot) {
    let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
    let head = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
    if tls.write_all(head.as_bytes()).and_then(|_| tls.flush()).is_err() {
        return;
    }
    let _ = tls.sock.set_read_timeout(Some(POLL));
    let config = WebSocketConfig::default().max_message_size(Some(MESSAGE_LIMIT)).max_frame_size(Some(MESSAGE_LIMIT));
    let mut ws = WebSocket::from_raw_socket(tls, Role::Server, Some(config));
    let (tx, rx) = std::sync::mpsc::sync_channel::<String>(super::CLIENT_QUEUE);
    let Some(client) = shared().hub.lock().ok().map(|mut h| h.add_client(tx)) else { return };

    let mut last_heard = Instant::now();
    let mut last_ping = Instant::now();
    let mut last_check = Instant::now();
    loop {
        let mut wrote = false;
        let mut failed = false;
        loop {
            match rx.try_recv() {
                Ok(message) => {
                    if ws.write(Message::text(message)).is_err() {
                        failed = true;
                        break;
                    }
                    wrote = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                // The hub let go of this client: remote access was turned off or changed.
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    failed = true;
                    break;
                }
            }
        }
        if failed || (wrote && ws.flush().is_err()) {
            break;
        }
        match ws.read() {
            Ok(Message::Text(text)) => {
                last_heard = Instant::now();
                incoming(client, text.as_str());
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => last_heard = Instant::now(),
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
        let now = Instant::now();
        if now.duration_since(last_check) > Duration::from_secs(2) {
            last_check = now;
            let live = shared().auth.lock().map(|a| a.is_live(&token)).unwrap_or(false);
            // Signed out, or remote access was turned off or set up again.
            if !live || current_config().map(|c| c.generation) != Some(config_generation) {
                let _ = ws.write(Message::text(r#"{"t":"signed_out"}"#.to_string()));
                let _ = ws.flush();
                break;
            }
        }
        if now.duration_since(last_ping) > PING_EVERY {
            last_ping = now;
            if ws.write(Message::Ping(Vec::new().into())).and_then(|_| ws.flush()).is_err() {
                break;
            }
        }
        if now.duration_since(last_heard) > SILENT_LIMIT {
            break;
        }
    }
    let _ = ws.close(None);
    let _ = ws.flush();
    if let Ok(mut hub) = shared().hub.lock() {
        hub.remove_client(client);
    }
}

/// A message from a browser.
fn incoming(client: u64, text: &str) {
    let Ok(message) = serde_json::from_str::<Value>(text) else { return };
    let kind = message.get("t").and_then(Value::as_str).unwrap_or("");
    let tab = message.get("tab").and_then(Value::as_u64);
    let text_of = |name: &str| message.get(name).and_then(Value::as_str).map(str::to_string);
    let Ok(mut hub) = shared().hub.lock() else { return };
    match (kind, tab) {
        ("watch", Some(tab)) => hub.watch(client, tab),
        ("line", Some(tab)) => {
            if let Some(text) = text_of("text") {
                hub.push(Inbound::Tab { tab, action: Action::Line(text) });
            }
        }
        ("text", Some(tab)) => {
            if let Some(text) = text_of("text").filter(|t| !t.is_empty()) {
                hub.push(Inbound::Tab { tab, action: Action::Text(text) });
            }
        }
        ("paste", Some(tab)) => {
            if let Some(text) = text_of("text").filter(|t| !t.is_empty()) {
                hub.push(Inbound::Tab { tab, action: Action::Paste(text) });
            }
        }
        ("key", Some(tab)) => {
            let key = text_of("key").unwrap_or_default();
            if !key.is_empty() && key.chars().count() <= 16 {
                let flag = |name: &str| message.get(name).and_then(Value::as_bool).unwrap_or(false);
                let key = RemoteKey { key, ctrl: flag("ctrl"), alt: flag("alt"), shift: flag("shift") };
                hub.push(Inbound::Tab { tab, action: Action::Key(key) });
            }
        }
        ("complete", Some(tab)) => {
            if let Some(text) = text_of("text") {
                let cursor = message.get("cursor").and_then(Value::as_u64).unwrap_or(u64::MAX) as usize;
                hub.push(Inbound::Tab { tab, action: Action::Complete { text, cursor } });
            }
        }
        ("newtab", _) => hub.push(Inbound::NewTab),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms_decode() {
        assert_eq!(form_value("username=me&password=a%26b+c%3D", "password"), "a&b c=");
        assert_eq!(form_value("username=me&password=x", "username"), "me");
        assert_eq!(form_value("password=100%", "password"), "100%");
        assert_eq!(form_value("password=%e2%9c%93", "password"), "\u{2713}");
        assert_eq!(form_value("a=1", "password"), "");
    }

    #[test]
    fn html_is_escaped() {
        assert_eq!(escape_html("<a href=\"x\">'&'</a>"), "&lt;a href=&quot;x&quot;&gt;&#39;&amp;&#39;&lt;/a&gt;");
    }
}
