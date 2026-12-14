//! Per-user places for local inter-process channels: pipe names, socket paths and (Windows) the
//! SID of the current user.
//!
//! The desktop app (server) and its clients (the native-messaging relay, the MCP process) must
//! agree on a name without talking first, so both sides derive it here.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// First 16 hex digits of `sha256(identity)`.
fn short_hash(identity: &str) -> String {
    let digest = Sha256::digest(identity.as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// Windows pipe name of the browser link for a user:
/// `\\.\pipe\ampsync-link-<first 16 hex of sha256(identity)>`. The desktop passes the user's SID
/// string as `user_identity`.
pub fn pipe_name_for(user_identity: &str) -> String {
    format!(r"\\.\pipe\ampsync-link-{}", short_hash(user_identity))
}

/// Windows pipe name of the MCP bridge (D29) for a user:
/// `\\.\pipe\ampsync-mcp-<first 16 hex of sha256(sid)>`.
pub fn mcp_pipe_name_for(sid: &str) -> String {
    format!(r"\\.\pipe\ampsync-mcp-{}", short_hash(sid))
}

/// Linux socket of the MCP bridge, from explicit directories (testable):
/// `<runtime_dir>/ampsync-mcp.sock`, else `<data_dir>/mcp.sock`.
pub fn mcp_socket_path_in(runtime_dir: Option<&Path>, data_dir: &Path) -> PathBuf {
    match runtime_dir {
        Some(d) => d.join("ampsync-mcp.sock"),
        None => data_dir.join("mcp.sock"),
    }
}

/// Linux socket of the MCP bridge for this user: `$XDG_RUNTIME_DIR/ampsync-mcp.sock`, else
/// `<data dir>/mcp.sock` (mirrors the browser link's socket).
pub fn mcp_socket_path() -> PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let data = crate::appdirs::data_dir().unwrap_or_else(std::env::temp_dir);
    mcp_socket_path_in(runtime.as_deref(), &data)
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::io;
    use std::ptr::null_mut;
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, LocalFree};
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows_sys::Win32::Security::{GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// String form (`S-1-5-21-...`) of the user this process runs as. Cached: it cannot change.
    pub fn current_user_sid() -> io::Result<String> {
        static SID: OnceLock<String> = OnceLock::new();
        if let Some(s) = SID.get() {
            return Ok(s.clone());
        }
        let sid = query_sid()?;
        Ok(SID.get_or_init(|| sid).clone())
    }

    fn query_sid() -> io::Result<String> {
        // SAFETY: plain Win32 calls with buffers sized by the API itself; every handle and
        // allocation obtained here is released before returning.
        unsafe {
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                return Err(io::Error::last_os_error());
            }
            let result = sid_of_token(token);
            CloseHandle(token);
            result
        }
    }

    unsafe fn sid_of_token(token: HANDLE) -> io::Result<String> {
        unsafe {
            let mut len = 0u32;
            // The first call only reports the size needed (it fails with ERROR_INSUFFICIENT_BUFFER).
            GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len);
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            // u64 elements: TOKEN_USER holds pointers and needs 8-byte alignment.
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            if GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast::<c_void>(), len, &mut len) == 0 {
                return Err(io::Error::last_os_error());
            }
            let user = &*(buf.as_ptr().cast::<TOKEN_USER>());
            let mut text: *mut u16 = null_mut();
            if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut n = 0usize;
            while *text.add(n) != 0 {
                n += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
            LocalFree(text.cast::<c_void>());
            Ok(s)
        }
    }
}

#[cfg(windows)]
pub use win::current_user_sid;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pipe_names_are_deterministic_and_per_user() {
        let a = mcp_pipe_name_for("S-1-5-21-1-2-3-1001");
        assert_eq!(a, mcp_pipe_name_for("S-1-5-21-1-2-3-1001"));
        assert_ne!(a, mcp_pipe_name_for("S-1-5-21-1-2-3-1002"));
        let hex = a.strip_prefix(r"\\.\pipe\ampsync-mcp-").unwrap();
        assert_eq!(hex.len(), 16);
        assert!(
            hex.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert!(pipe_name_for("x").starts_with(r"\\.\pipe\ampsync-link-"));
    }

    #[test]
    fn mcp_socket_prefers_the_runtime_dir() {
        let data = Path::new("/data");
        assert_eq!(
            mcp_socket_path_in(Some(Path::new("/run/user/1000")), data),
            Path::new("/run/user/1000/ampsync-mcp.sock")
        );
        assert_eq!(mcp_socket_path_in(None, data), Path::new("/data/mcp.sock"));
    }

    #[cfg(windows)]
    #[test]
    fn current_sid_looks_like_a_sid() {
        let sid = current_user_sid().unwrap();
        assert!(sid.starts_with("S-1-"), "{sid}");
        assert_eq!(sid, current_user_sid().unwrap());
    }
}
