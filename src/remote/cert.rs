//! The TLS certificate remote access uses: one of your own (from `tailscale cert`, say), or one
//! AccessTerm makes for itself and keeps beside its settings. A browser warns about one it
//! made, since no authority vouches for it; Settings shows its SHA-256 fingerprint, to check
//! against the one the browser shows before going ahead.

use std::path::PathBuf;
use std::sync::Arc;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use sha2::{Digest, Sha256};

/// Apple's limit for a server certificate a device will accept, less a day's margin.
const VALID_DAYS: i64 = 397;
/// A made certificate is made again when it has less than this left.
const RENEW_DAYS: i64 = 30;

pub fn own_cert_path() -> PathBuf {
    crate::settings::app_data_dir().join("remote-cert.pem")
}

pub fn own_key_path() -> PathBuf {
    crate::settings::app_data_dir().join("remote-key.pem")
}

/// The certificate and key files in use: the ones named, or AccessTerm's own, made now if
/// there are none yet or they are about to run out.
fn files(cert_file: &str, key_file: &str, interfaces: &[String]) -> Result<(PathBuf, PathBuf), String> {
    if !cert_file.trim().is_empty() || !key_file.trim().is_empty() {
        if cert_file.trim().is_empty() || key_file.trim().is_empty() {
            return Err("a certificate of your own needs both the certificate file and the key file".into());
        }
        return Ok((PathBuf::from(cert_file.trim()), PathBuf::from(key_file.trim())));
    }
    let (cert, key) = (own_cert_path(), own_key_path());
    let age_days = std::fs::metadata(&cert)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .map(|d| d.as_secs() as i64 / 86_400);
    let fresh = key.exists() && age_days.is_some_and(|days| days < VALID_DAYS - RENEW_DAYS);
    if !fresh {
        make(&cert, &key, &super::net::chosen_addresses(interfaces))?;
    }
    Ok((cert, key))
}

/// Makes a new certificate for the addresses remote access listens on, and localhost. Only
/// those: anyone connecting sees the certificate before signing in, and it need not tell them
/// the computer's name or its other addresses.
pub fn make(cert_path: &std::path::Path, key_path: &std::path::Path, addresses: &[std::net::IpAddr]) -> Result<(), String> {
    let mut names = vec!["localhost".to_string()];
    for address in addresses {
        let name = address.to_string();
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let mut params = rcgen::CertificateParams::new(names).map_err(|e| e.to_string())?;
    params.distinguished_name.push(rcgen::DnType::CommonName, "AccessTerm remote access");
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    let today = days_since_epoch();
    let (y, m, d) = civil_from_days(today - 1);
    params.not_before = rcgen::date_time_ymd(y, m, d);
    let (y, m, d) = civil_from_days(today + VALID_DAYS);
    params.not_after = rcgen::date_time_ymd(y, m, d);
    let key = rcgen::KeyPair::generate().map_err(|e| e.to_string())?;
    let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
    std::fs::write(cert_path, cert.pem()).map_err(|e| format!("cannot write {}: {e}", cert_path.display()))?;
    // The key is written empty, made private, and only then filled.
    std::fs::write(key_path, b"").map_err(|e| format!("cannot write {}: {e}", key_path.display()))?;
    crate::acl::restrict_to_owner(key_path);
    std::fs::write(key_path, key.serialize_pem()).map_err(|e| format!("cannot write {}: {e}", key_path.display()))?;
    Ok(())
}

fn days_since_epoch() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64 / 86_400).unwrap_or(0)
}

/// Days since 1970-01-01 as a date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i32, u8, u8) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as i32;
    (y, m, d)
}

fn load(cert_path: &std::path::Path, key_path: &std::path::Path) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(cert_path)
        .map_err(|e| format!("cannot read the certificate {}: {e}", cert_path.display()))?
        .collect::<Result<_, _>>()
        .map_err(|e| format!("cannot read the certificate {}: {e}", cert_path.display()))?;
    if certs.is_empty() {
        return Err(format!("there is no certificate in {}", cert_path.display()));
    }
    let key = PrivateKeyDer::from_pem_file(key_path).map_err(|e| format!("cannot read the key {}: {e}", key_path.display()))?;
    Ok((certs, key))
}

/// The TLS configuration for the server: TLS 1.2 and 1.3 only, with post-quantum key exchange where the browser has it.
pub fn server_config(cert_file: &str, key_file: &str, interfaces: &[String]) -> Result<Arc<rustls::ServerConfig>, String> {
    let (cert_path, key_path) = files(cert_file, key_file, interfaces)?;
    let (certs, key) = load(&cert_path, &key_path)?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| format!("the certificate and key do not work together: {e}"))?;
    Ok(Arc::new(config))
}

/// The SHA-256 fingerprint of the certificate in use, as browsers show it (AB:CD:...).
pub fn fingerprint(cert_file: &str) -> Option<String> {
    let path = if cert_file.trim().is_empty() { own_cert_path() } else { PathBuf::from(cert_file.trim()) };
    let cert = CertificateDer::pem_file_iter(&path).ok()?.next()?.ok()?;
    let digest = Sha256::digest(cert.as_ref());
    Some(digest.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_819), (2027, 1, 1));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
    }

    #[test]
    fn makes_a_certificate_that_loads() {
        let dir = std::env::temp_dir().join(format!("accessterm-cert-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (cert, key) = (dir.join("c.pem"), dir.join("k.pem"));
        make(&cert, &key, &["100.101.1.2".parse().unwrap()]).unwrap();
        let config = server_config(cert.to_str().unwrap(), key.to_str().unwrap(), &[]);
        assert!(config.is_ok(), "{:?}", config.err());
        assert_eq!(fingerprint(cert.to_str().unwrap()).unwrap().len(), 32 * 3 - 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
