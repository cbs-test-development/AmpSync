//! Command-line entry points for AI assistants (D28, D29).
//!
//! - `ampsync-desktop --mcp`: run the MCP server on stdin and stdout. It talks to the running
//!   app over the bridge; when the app is not running it starts it in the tray (`--tray`) and
//!   waits for the bridge; failing that it runs the engine in this process. This runs before any
//!   window or Tauri builder exists, like the browser-link relay. stdout carries only protocol
//!   messages: every note goes to stderr.
//! - `--tray`: start with the main window hidden (the tray icon is the way in).

use std::ffi::OsString;
use std::time::Duration;

use ampsync_core::settings::Settings;
use ampsync_mcp::bridge::ConnectError;

/// How long `--mcp` waits for a freshly started app to open the bridge.
const AUTOSTART_WAIT: Duration = Duration::from_secs(10);

/// True when the arguments (program name first) ask for the MCP server: `--mcp` is the first
/// argument after the program name.
pub fn is_mcp_mode<I: IntoIterator<Item = OsString>>(args: I) -> bool {
    args.into_iter().nth(1).is_some_and(|a| a == "--mcp")
}

/// True when any argument is `--tray`: the app starts hidden, or (as a second launch) must not
/// bring the running app's window forward.
pub fn is_tray_launch<S: AsRef<str>>(args: &[S]) -> bool {
    args.iter().skip(1).any(|a| a.as_ref() == "--tray")
}

/// Run the MCP server; returns the process exit code.
pub fn run() -> i32 {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("ampsync --mcp: {e}");
            return 1;
        }
    };
    rt.block_on(async {
        let mut opts = ampsync_mcp::McpOptions::default();
        if let Some(bridge) = connect().await {
            opts.backend = Some(std::sync::Arc::new(bridge));
        }
        match ampsync_mcp::serve_stdio(opts).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("ampsync --mcp: {e}");
                1
            }
        }
    })
}

/// The bridge to the running app, starting the app in the tray when needed. `None` falls back to
/// the standalone backend.
async fn connect() -> Option<ampsync_mcp::bridge::BridgeBackend> {
    let enabled = match Settings::load() {
        Ok(s) => s.mcp_enabled,
        Err(e) => {
            eprintln!("ampsync --mcp: {e}; using default settings.");
            false
        }
    };
    if !enabled {
        // The app's bridge only listens when AI tools are switched on in its settings, so there
        // is nothing to wait for.
        eprintln!("ampsync --mcp: AI tools are not enabled in the AmpSync app; running standalone.");
        return None;
    }
    match ampsync_mcp::connect_bridge(Duration::ZERO).await {
        Ok(b) => {
            eprintln!("ampsync --mcp: connected to the AmpSync app.");
            return Some(b);
        }
        Err(e @ (ConnectError::ProtocolMismatch(_) | ConnectError::Handshake(_))) => {
            eprintln!("ampsync --mcp: {e}; running standalone.");
            return None;
        }
        Err(ConnectError::Unreachable(_)) => {}
    }
    if let Err(e) = spawn_tray() {
        eprintln!("ampsync --mcp: could not start the AmpSync app ({e}); running standalone.");
        return None;
    }
    match ampsync_mcp::connect_bridge(AUTOSTART_WAIT).await {
        Ok(b) => {
            eprintln!("ampsync --mcp: started the AmpSync app in the tray and connected.");
            Some(b)
        }
        Err(e) => {
            eprintln!("ampsync --mcp: the AmpSync app did not open its bridge ({e}); running standalone.");
            None
        }
    }
}

/// Start this program again as `--tray`, detached: it must outlive the MCP process and show no
/// console window.
fn spawn_tray() -> std::io::Result<()> {
    // An AppImage's mounted path disappears with the process; `$APPIMAGE` is what to start.
    let exe = std::env::var_os("APPIMAGE")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .map_or_else(std::env::current_exe, Ok)?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--tray")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group: a signal to the MCP process must not take the app with it.
        cmd.process_group(0);
    }
    // Not waited for: the app keeps running after this process ends.
    cmd.spawn().map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn mcp_mode_is_the_first_argument_only() {
        assert!(is_mcp_mode(os(&["ampsync-desktop", "--mcp"])));
        assert!(!is_mcp_mode(os(&["ampsync-desktop"])));
        assert!(!is_mcp_mode(os(&["ampsync-desktop", "--tray", "--mcp"])));
        assert!(!is_mcp_mode(os(&["--mcp"])));
    }

    #[test]
    fn tray_launches_are_recognised_so_the_running_app_stays_put() {
        assert!(is_tray_launch(&["ampsync-desktop", "--tray"]));
        assert!(is_tray_launch(&[
            "ampsync-desktop".to_string(),
            "--tray".to_string()
        ]));
        assert!(!is_tray_launch(&["ampsync-desktop"]));
        assert!(!is_tray_launch(&[
            "ampsync-desktop",
            "https://contoso.sharepoint.com/x"
        ]));
        // The program name itself is not an argument.
        assert!(!is_tray_launch(&["--tray"]));
    }
}
