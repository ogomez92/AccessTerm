//! Files only this user can open: the remote access key, settings with a password hash in
//! them, scripts made from pastes. The Mac's counterpart of src/acl.rs.

use std::os::unix::fs::PermissionsExt;

/// Lets only this user open a file or folder. False where the file system will not say so.
pub fn restrict_to_owner(path: &std::path::Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else { return false };
    let mode = if meta.is_dir() { 0o700 } else { 0o600 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricts_a_file_to_its_owner() {
        let path = std::env::temp_dir().join(format!("accessterm-acl-{}", std::process::id()));
        std::fs::write(&path, b"secret").unwrap();
        assert!(restrict_to_owner(&path));
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&path).unwrap(), b"secret");
        let _ = std::fs::remove_file(&path);
    }
}
