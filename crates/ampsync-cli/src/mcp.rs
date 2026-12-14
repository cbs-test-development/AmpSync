//! `ampsync mcp`: the MCP server on stdin and stdout (D28). stdout carries only protocol
//! messages, so everything else goes to stderr.
//!
//! With the AmpSync desktop app running and its AI bridge on (D29) the server forwards to the app,
//! so downloads show in its queue. Otherwise (or with `--standalone`) the engine runs in this
//! process.

use std::sync::Arc;
use std::time::Duration;

use ampsync_mcp::bridge::ConnectError;

use crate::exit;

pub async fn run(standalone: bool) -> u8 {
    let mut opts = ampsync_mcp::McpOptions::default();
    if !standalone {
        // One quick try, no autostart: `ampsync mcp` is for headless use, so it never launches the app.
        match ampsync_mcp::connect_bridge(Duration::ZERO).await {
            Ok(b) => {
                eprintln!("ampsync mcp: connected to the AmpSync app.");
                opts.backend = Some(Arc::new(b));
            }
            Err(e @ (ConnectError::ProtocolMismatch(_) | ConnectError::Handshake(_))) => {
                eprintln!("ampsync mcp: {e}; running standalone.");
            }
            Err(ConnectError::Unreachable(_)) => {}
        }
    }
    match ampsync_mcp::serve_stdio(opts).await {
        Ok(()) => exit::OK,
        Err(e) => {
            eprintln!("ampsync mcp: {e}");
            exit::ERROR
        }
    }
}
