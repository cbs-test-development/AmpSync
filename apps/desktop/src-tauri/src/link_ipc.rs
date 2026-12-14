//! Where the browser link's pipe or socket lives, and (Windows) who may open it.
//!
//! Shared by the app (`link.rs`, the server) and the native-messaging relay (`relay.rs`, the
//! client): both must agree on the name without talking to each other first.

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::io;
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;

    /// A security descriptor that grants access to one user and nobody else, with the
    /// `SECURITY_ATTRIBUTES` that carry it into `CreateNamedPipe`.
    pub struct PipeSecurity {
        descriptor: *mut c_void,
        attrs: SECURITY_ATTRIBUTES,
    }

    impl PipeSecurity {
        /// `D:P(A;;GA;;;<sid>)`: a protected DACL (no inherited entries) with one allow entry,
        /// generic-all for the user.
        pub fn only_for(sid: &str) -> io::Result<Self> {
            let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})")
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let mut descriptor: *mut c_void = null_mut();
            // SAFETY: `sddl` is NUL-terminated and outlives the call; the descriptor it returns is
            // freed in `Drop`.
            let ok = unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    sddl.as_ptr(),
                    SDDL_REVISION_1,
                    &mut descriptor,
                    null_mut(),
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(PipeSecurity {
                descriptor,
                attrs: SECURITY_ATTRIBUTES {
                    nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: descriptor,
                    bInheritHandle: 0,
                },
            })
        }

        /// Pointer for `ServerOptions::create_with_security_attributes_raw`; valid while `self` lives.
        pub fn as_ptr(&mut self) -> *mut c_void {
            std::ptr::from_mut(&mut self.attrs).cast::<c_void>()
        }
    }

    impl Drop for PipeSecurity {
        fn drop(&mut self) {
            if !self.descriptor.is_null() {
                // SAFETY: allocated by ConvertStringSecurityDescriptor... with LocalAlloc.
                unsafe {
                    LocalFree(self.descriptor);
                }
            }
        }
    }
}

#[cfg(windows)]
pub use ampsync_core::ipc::current_user_sid;
#[cfg(windows)]
pub use win::PipeSecurity;

/// The pipe name for the current user (`\\.\pipe\ampsync-link-<hash of the SID>`).
#[cfg(windows)]
pub fn pipe_name() -> std::io::Result<String> {
    Ok(ampsync_core::ipc::pipe_name_for(&current_user_sid()?))
}

/// The socket path for the current user (`$XDG_RUNTIME_DIR/ampsync-link.sock`, else in the data
/// directory).
#[cfg(unix)]
pub fn socket_path() -> std::path::PathBuf {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from);
    ampsync_core::browser_link::socket_path(runtime.as_deref(), &crate::link_setup::data_dir())
}

/// Where an endpoint lives: a pipe name on Windows, a socket path elsewhere.
#[cfg(windows)]
pub type Endpoint = String;
#[cfg(unix)]
pub type Endpoint = std::path::PathBuf;

#[cfg(windows)]
fn create_pipe(name: &str, first: bool) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    use tokio::net::windows::named_pipe::ServerOptions;
    let sid = current_user_sid()?;
    // Only this user may open the pipe; remote clients are refused outright.
    let mut security = PipeSecurity::only_for(&sid)?;
    let mut options = ServerOptions::new();
    // The first instance must be ours: if another process already owns the name, creating it fails
    // instead of silently joining a pipe someone else controls.
    options.first_pipe_instance(first).reject_remote_clients(true);
    // SAFETY: the pointer refers to a live SECURITY_ATTRIBUTES with a valid descriptor; the system
    // copies the descriptor during the call.
    unsafe { options.create_with_security_attributes_raw(name, security.as_ptr()) }
}

/// Accept connections on a per-user endpoint forever, handing each to `on_conn`. Used by the
/// browser link and the MCP bridge.
///
/// Windows: a pipe whose ACL allows only the user's SID, remote clients rejected, and the first
/// instance must be ours. Unix: a socket with mode 0600; a live socket owned by another AmpSync
/// means this one stays off, a stale one is replaced. `label` names the feature in log lines.
#[cfg(windows)]
pub async fn listen<F>(label: &str, name: Endpoint, on_conn: F)
where
    F: Fn(tokio::net::windows::named_pipe::NamedPipeServer) + Send + 'static,
{
    use std::time::Duration;
    let mut server = match create_pipe(&name, true) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!("{label} is off: cannot create its pipe: {e}");
            return;
        }
    };
    loop {
        if let Err(e) = server.connect().await {
            tracing::warn!("{label} pipe: {e}");
            tokio::time::sleep(Duration::from_millis(500)).await;
            server = loop {
                match create_pipe(&name, false) {
                    Ok(s) => break s,
                    Err(_) => tokio::time::sleep(Duration::from_secs(1)).await,
                }
            };
            continue;
        }
        let connected = server;
        // The next instance exists before this client is served, so the name never goes away.
        server = loop {
            match create_pipe(&name, false) {
                Ok(s) => break s,
                Err(e) => {
                    tracing::warn!("{label} pipe: {e}");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            }
        };
        on_conn(connected);
    }
}

#[cfg(unix)]
pub async fn listen<F>(label: &str, path: Endpoint, on_conn: F)
where
    F: Fn(tokio::net::UnixStream) + Send + 'static,
{
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;
    use tokio::net::{UnixListener, UnixStream};
    if path.exists() {
        // A socket nobody listens on is left over from a crash; a live one means another AmpSync.
        if UnixStream::connect(&path).await.is_ok() {
            tracing::warn!("{label} is off: another AmpSync owns its socket");
            return;
        }
        let _ = std::fs::remove_file(&path);
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let listener = match UnixListener::bind(&path) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("{label} is off: cannot create its socket: {e}");
            return;
        }
    };
    if let Err(e) = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)) {
        tracing::warn!("{label} is off: cannot restrict its socket: {e}");
        let _ = std::fs::remove_file(&path);
        return;
    }
    loop {
        match listener.accept().await {
            Ok((stream, _)) => on_conn(stream),
            Err(e) => {
                tracing::warn!("{label} socket: {e}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

/// The MCP bridge's endpoint for the current user (D29): `\\.\pipe\ampsync-mcp-<hash of the SID>`
/// on Windows, `$XDG_RUNTIME_DIR/ampsync-mcp.sock` (else in the data directory) elsewhere.
pub fn mcp_endpoint() -> std::io::Result<Endpoint> {
    #[cfg(windows)]
    {
        Ok(ampsync_core::ipc::mcp_pipe_name_for(&current_user_sid()?))
    }
    #[cfg(unix)]
    {
        Ok(ampsync_core::ipc::mcp_socket_path())
    }
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn the_mcp_pipe_is_not_the_browser_link_pipe() {
        let link = super::pipe_name().unwrap();
        let mcp = super::mcp_endpoint().unwrap();
        assert_ne!(link, mcp);
        assert!(link.starts_with(r"\\.\pipe\ampsync-link-"), "{link}");
        assert!(mcp.starts_with(r"\\.\pipe\ampsync-mcp-"), "{mcp}");
    }

    /// The shared listener serves the current user on a pipe with the SID-only ACL, and a second
    /// listener on the same name does not take it over (first-instance semantics).
    #[tokio::test]
    async fn listen_serves_the_current_user_and_keeps_its_name() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::windows::named_pipe::ClientOptions;
        let name = format!(r"\\.\pipe\ampsync-test-{}", std::process::id());
        tokio::spawn(super::listen("test pipe", name.clone(), |stream| {
            tokio::spawn(async move {
                let (rd, mut wr) = tokio::io::split(stream);
                let mut line = String::new();
                if BufReader::new(rd).read_line(&mut line).await.is_ok() {
                    let _ = wr.write_all(format!("echo {line}").as_bytes()).await;
                    let _ = wr.flush().await;
                }
            });
        }));
        let mut client = loop {
            match ClientOptions::new().open(&name) {
                Ok(c) => break c,
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(20)).await,
            }
        };
        client.write_all(b"ping\n").await.unwrap();
        let mut reply = String::new();
        BufReader::new(&mut client).read_line(&mut reply).await.unwrap();
        assert_eq!(reply, "echo ping\n");
        // A second server cannot claim the name: it returns (is off) instead of serving.
        let second = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            super::listen("second test pipe", name, |_| {}),
        )
        .await;
        assert!(second.is_ok(), "the second listener should give up at once");
    }
}
