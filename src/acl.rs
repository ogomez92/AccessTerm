//! Who a process runs as, and files only that user can open: the remote access key, settings
//! with a password hash in them, scripts made from pastes.

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetTokenInformation, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SetFileSecurityW,
    TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER, TokenElevation, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};

/// What a process's token says about it.
pub struct Identity {
    /// The user, as a SID's bytes.
    pub sid: Vec<u8>,
    /// Running as administrator (elevated).
    pub elevated: bool,
}

/// Who a process runs as: `None` for this one.
pub fn identity(pid: Option<u32>) -> Option<Identity> {
    unsafe {
        let process = match pid {
            Some(pid) => OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid),
            None => GetCurrentProcess(),
        };
        if process.is_null() {
            return None;
        }
        let mut token: HANDLE = std::ptr::null_mut();
        let opened = OpenProcessToken(process, TOKEN_QUERY, &mut token) != 0;
        if pid.is_some() {
            CloseHandle(process);
        }
        if !opened {
            return None;
        }
        let mut size = 0u32;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut size);
        let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(1)];
        let ok = GetTokenInformation(token, TokenUser, buffer.as_mut_ptr() as *mut _, size, &mut size) != 0;
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut elevation_size = 0u32;
        let elevated = GetTokenInformation(
            token,
            TokenElevation,
            &mut elevation as *mut _ as *mut _,
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut elevation_size,
        ) != 0
            && elevation.TokenIsElevated != 0;
        CloseHandle(token);
        if !ok {
            return None;
        }
        let user = &*(buffer.as_ptr() as *const TOKEN_USER);
        let sid = user.User.Sid;
        // A SID is 8 bytes plus 4 per sub-authority; the count is its second byte.
        let count = *(sid as *const u8).add(1) as usize;
        Some(Identity { sid: std::slice::from_raw_parts(sid as *const u8, 8 + 4 * count).to_vec(), elevated })
    }
}

fn sid_string(sid: &[u8]) -> Option<String> {
    unsafe {
        let mut text: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(sid.as_ptr() as *mut _, &mut text) == 0 || text.is_null() {
            return None;
        }
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let result = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text as _);
        Some(result)
    }
}

/// Lets only this user (and the system) open a file or folder; nothing inherited. Best effort:
/// false where the file system has no permissions to set (a FAT USB stick).
pub fn restrict_to_owner(path: &std::path::Path) -> bool {
    let Some(me) = identity(None) else { return false };
    let Some(sid) = sid_string(&me.sid) else { return false };
    // Full access for the user and SYSTEM, inherited by anything created inside a folder.
    let sddl = format!("D:P(A;OICI;FA;;;{sid})(A;OICI;FA;;;SY)");
    let wide_sddl: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
    let wide_path: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(wide_sddl.as_ptr(), SDDL_REVISION_1, &mut descriptor, std::ptr::null_mut()) == 0 {
            return false;
        }
        let ok = SetFileSecurityW(wide_path.as_ptr(), DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, descriptor) != 0;
        LocalFree(descriptor as _);
        ok
    }
}

/// Runs `f` with security attributes that let only this user (and the system) in, for an
/// object such as a named pipe; with none (the default) if they cannot be made.
pub fn with_owner_only<R>(f: impl FnOnce(*const windows_sys::Win32::Security::SECURITY_ATTRIBUTES) -> R) -> R {
    let sid = identity(None).and_then(|me| sid_string(&me.sid));
    let Some(sid) = sid else { return f(std::ptr::null()) };
    let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)").encode_utf16().chain(Some(0)).collect();
    unsafe {
        let mut descriptor: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut descriptor, std::ptr::null_mut()) == 0 {
            return f(std::ptr::null());
        }
        let attributes = windows_sys::Win32::Security::SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let result = f(&attributes);
        LocalFree(descriptor as _);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restricts_a_file_to_its_owner() {
        let me = identity(None).unwrap();
        assert!(!me.sid.is_empty());
        assert!(sid_string(&me.sid).unwrap().starts_with("S-1-5-"));
        let path = std::env::temp_dir().join(format!("accessterm-acl-{}", std::process::id()));
        std::fs::write(&path, b"secret").unwrap();
        assert!(restrict_to_owner(&path));
        assert_eq!(std::fs::read(&path).unwrap(), b"secret");
        let _ = std::fs::remove_file(&path);
    }
}
