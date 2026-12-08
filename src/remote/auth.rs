//! Who may use remote access: the password, as a PBKDF2-SHA256 hash; the sessions signing in
//! starts; and the lockouts that make guessing the password slow.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::time::{Duration, Instant};

use pbkdf2::Pbkdf2;
use pbkdf2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use rand::RngCore;
use sha2::{Digest, Sha256};

/// OWASP's figure for PBKDF2-SHA256 (2023): slow enough that a stolen settings file does not
/// give the password up quickly.
const ROUNDS: u32 = 600_000;

/// The shortest password Settings accepts.
pub const MIN_PASSWORD: usize = 10;

/// A session lasts this long without use, and this long at most.
const IDLE: Duration = Duration::from_secs(12 * 3600);
const LIFETIME: Duration = Duration::from_secs(7 * 24 * 3600);
const MAX_SESSIONS: usize = 32;

/// After this many failures from one address, it waits; each failure after doubles the wait.
const FREE_TRIES: u32 = 3;
const FIRST_LOCKOUT: Duration = Duration::from_secs(30);
const LONGEST_LOCKOUT: Duration = Duration::from_secs(3600);
/// Failures from everywhere together: past this many in the window, nobody may try for a while.
const GLOBAL_FAILURES: usize = 30;
const GLOBAL_WINDOW: Duration = Duration::from_secs(600);
/// An address that signed in within this long is not kept out by everyone else's failures:
/// a stranger guessing cannot lock you out of your own terminals.
const TRUSTED_FOR: Duration = Duration::from_secs(30 * 24 * 3600);
/// Password checks running at once, from everywhere together.
const MAX_CHECKS: u32 = 4;

/// Why a sign-in is not checked now.
#[derive(Debug, PartialEq)]
pub enum Refusal {
    Locked,
    /// A check from the same address is already running.
    Busy,
}

/// The hash to store for a password.
pub fn hash_password(password: &str) -> Result<String, String> {
    let mut salt = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let salt = SaltString::encode_b64(&salt).map_err(|e| e.to_string())?;
    let params = pbkdf2::Params { rounds: ROUNDS, output_length: 32 };
    Pbkdf2
        .hash_password_customized(password.as_bytes(), None, None, params, &salt)
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

/// Whether the user name and password are right. Always takes the time a real check takes,
/// so the time it takes does not say whether the user name was right.
pub fn verify(username: &str, password: &str, expected_user: &str, stored_hash: &str) -> bool {
    let user_ok = constant_time_eq(username.as_bytes(), expected_user.as_bytes());
    let hash = PasswordHash::new(stored_hash);
    let password_ok = match &hash {
        Ok(hash) => Pbkdf2.verify_password(password.as_bytes(), hash).is_ok(),
        Err(_) => false,
    };
    user_ok && password_ok && !expected_user.is_empty()
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    // Compare digests, so the lengths do not show either.
    let (a, b) = (Sha256::digest(a), Sha256::digest(b));
    a.iter().zip(b.iter()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub fn random_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn token_key(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

struct Session {
    created: Instant,
    last_used: Instant,
}

#[derive(Default)]
struct Failures {
    count: u32,
    locked_until: Option<Instant>,
}

#[derive(Default)]
pub struct Auth {
    /// By the SHA-256 of the token: the tokens themselves are not kept.
    sessions: HashMap<[u8; 32], Session>,
    failures: HashMap<IpAddr, Failures>,
    recent_failures: VecDeque<Instant>,
    /// Password checks running, by address.
    checking: HashMap<IpAddr, u32>,
    /// Addresses that signed in, and when.
    trusted: HashMap<IpAddr, Instant>,
}

impl Auth {
    /// How long `address` must wait before it may try to sign in, if it must.
    pub fn locked_for(&mut self, address: IpAddr) -> Option<Duration> {
        let address = super::net::address_key(address);
        let now = Instant::now();
        while self.recent_failures.front().is_some_and(|&t| now.duration_since(t) > GLOBAL_WINDOW) {
            self.recent_failures.pop_front();
        }
        let trusted = self.trusted.get(&address).is_some_and(|&t| now.duration_since(t) < TRUSTED_FOR);
        if self.recent_failures.len() >= GLOBAL_FAILURES && !trusted {
            let oldest = *self.recent_failures.front().unwrap();
            return Some(GLOBAL_WINDOW.saturating_sub(now.duration_since(oldest)).max(Duration::from_secs(1)));
        }
        let until = self.failures.get(&address)?.locked_until?;
        (until > now).then(|| until - now)
    }

    /// Starts a password check for `address`, unless it is locked out or already has one
    /// running. Every Ok must be followed by `end_attempt`.
    pub fn begin_attempt(&mut self, address: IpAddr) -> Result<(), Refusal> {
        if self.locked_for(address).is_some() {
            return Err(Refusal::Locked);
        }
        let key = super::net::address_key(address);
        let running: u32 = self.checking.values().sum();
        if self.checking.get(&key).copied().unwrap_or(0) > 0 || running >= MAX_CHECKS {
            return Err(Refusal::Busy);
        }
        *self.checking.entry(key).or_insert(0) += 1;
        Ok(())
    }

    pub fn end_attempt(&mut self, address: IpAddr) {
        let key = super::net::address_key(address);
        if let Some(count) = self.checking.get_mut(&key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.checking.remove(&key);
            }
        }
    }

    /// A failed sign-in. Returns how long the address is now locked out for, if it is.
    pub fn failed(&mut self, address: IpAddr) -> Option<Duration> {
        let address = super::net::address_key(address);
        let now = Instant::now();
        self.recent_failures.push_back(now);
        if self.failures.len() > 10_000 {
            self.failures.retain(|_, f| f.locked_until.is_some_and(|t| t > now));
        }
        let entry = self.failures.entry(address).or_default();
        entry.count += 1;
        if entry.count <= FREE_TRIES {
            return None;
        }
        let doublings = (entry.count - FREE_TRIES - 1).min(12);
        let wait = (FIRST_LOCKOUT * 2u32.pow(doublings)).min(LONGEST_LOCKOUT);
        entry.locked_until = Some(now + wait);
        Some(wait)
    }

    /// A successful sign-in: the address's failures are forgotten, and a session starts.
    pub fn succeeded(&mut self, address: IpAddr) -> String {
        let address = super::net::address_key(address);
        self.failures.remove(&address);
        let now = Instant::now();
        self.trusted.retain(|_, t| now.duration_since(*t) < TRUSTED_FOR);
        if self.trusted.len() < 1000 {
            self.trusted.insert(address, now);
        }
        self.sessions.retain(|_, s| now.duration_since(s.last_used) < IDLE && now.duration_since(s.created) < LIFETIME);
        if self.sessions.len() >= MAX_SESSIONS {
            // The least recently used goes.
            if let Some(oldest) = self.sessions.iter().min_by_key(|(_, s)| s.last_used).map(|(k, _)| *k) {
                self.sessions.remove(&oldest);
            }
        }
        let token = random_token();
        self.sessions.insert(token_key(&token), Session { created: now, last_used: now });
        token
    }

    /// Whether `token` is a live session, marking it used.
    pub fn check(&mut self, token: &str) -> bool {
        let now = Instant::now();
        let key = token_key(token);
        match self.sessions.get_mut(&key) {
            Some(s) if now.duration_since(s.last_used) < IDLE && now.duration_since(s.created) < LIFETIME => {
                s.last_used = now;
                true
            }
            Some(_) => {
                self.sessions.remove(&key);
                false
            }
            None => false,
        }
    }

    /// Whether `token` is still a live session, without counting this as use.
    pub fn is_live(&self, token: &str) -> bool {
        let now = Instant::now();
        self.sessions
            .get(&token_key(token))
            .is_some_and(|s| now.duration_since(s.last_used) < IDLE && now.duration_since(s.created) < LIFETIME)
    }

    pub fn sign_out(&mut self, token: &str) {
        self.sessions.remove(&token_key(token));
    }

    pub fn revoke_all(&mut self) {
        self.sessions.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_hash_and_verify() {
        let hash = hash_password("correct horse battery").unwrap();
        assert!(hash.starts_with("$pbkdf2-sha256$"));
        assert!(!hash.contains("correct horse"));
        assert!(verify("me", "correct horse battery", "me", &hash));
        assert!(!verify("me", "wrong", "me", &hash));
        assert!(!verify("you", "correct horse battery", "me", &hash));
        assert!(!verify("", "x", "", "garbage"));
    }

    #[test]
    fn lockouts_grow_and_sessions_work() {
        let mut auth = Auth::default();
        let ip: IpAddr = "100.64.0.9".parse().unwrap();
        for _ in 0..FREE_TRIES {
            assert_eq!(auth.failed(ip), None);
        }
        assert_eq!(auth.failed(ip), Some(FIRST_LOCKOUT));
        assert!(auth.locked_for(ip).is_some());
        assert_eq!(auth.failed(ip), Some(FIRST_LOCKOUT * 2));
        let other: IpAddr = "100.64.0.10".parse().unwrap();
        assert!(auth.locked_for(other).is_none());
        let token = auth.succeeded(other);
        assert!(auth.check(&token));
        // One check at a time per address.
        assert_eq!(auth.begin_attempt(other), Ok(()));
        assert_eq!(auth.begin_attempt(other), Err(Refusal::Busy));
        auth.end_attempt(other);
        assert_eq!(auth.begin_attempt(other), Ok(()));
        auth.end_attempt(other);
        assert_eq!(auth.begin_attempt(ip), Err(Refusal::Locked));
        // A flood of failures from elsewhere locks strangers out, not an address that signed in.
        for n in 0..GLOBAL_FAILURES {
            auth.failed(format!("100.64.1.{n}").parse().unwrap());
        }
        assert!(auth.locked_for("100.64.9.9".parse().unwrap()).is_some());
        assert!(auth.locked_for(other).is_none());
        // IPv6 addresses count per /64.
        let a: IpAddr = "2a02:1:2:3::1".parse().unwrap();
        let b: IpAddr = "2a02:1:2:3::2".parse().unwrap();
        let mut auth = Auth::default();
        for _ in 0..FREE_TRIES {
            auth.failed(a);
        }
        assert!(auth.failed(b).is_some());
        assert!(!auth.check("nope"));
        auth.sign_out(&token);
        assert!(!auth.check(&token));
    }
}
