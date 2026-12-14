//! AmpSync's MCP server (D28): lets AI assistants list and download SharePoint folders.
//!
//! The protocol layer is hand-written JSON-RPC over stdio ([`protocol`], [`server`]); only the
//! tools subset of MCP is implemented. Tools talk to a [`backend::Backend`]: [`standalone`] runs
//! AmpSync's engine in this process, [`bridge`] forwards to the running desktop app (D29).
//!
//! stdout carries only protocol messages; anything else goes to stderr.

pub mod backend;
pub mod bridge;
pub mod jobs;
pub mod protocol;
pub mod safety;
pub mod server;
pub mod standalone;
pub mod tools;

use std::io;
use std::sync::Arc;

pub use backend::Backend;
pub use standalone::{Standalone, StandaloneConfig};

/// How to run [`serve_stdio`].
#[derive(Default)]
pub struct McpOptions {
    /// The backend to use. `None` runs the engine in this process ([`Standalone`]).
    pub backend: Option<Arc<dyn Backend>>,
}

/// Connect to the running AmpSync app's bridge (D29), waiting up to `wait` for it to listen
/// (`Duration::ZERO` tries once). A protocol mismatch is reported at once.
pub async fn connect_bridge(
    wait: std::time::Duration,
) -> Result<bridge::BridgeBackend, bridge::ConnectError> {
    bridge::BridgeBackend::connect(Arc::new(bridge::IpcConnector), env!("CARGO_PKG_VERSION"), wait).await
}

/// Serve MCP on this process's stdin and stdout until the client closes stdin.
pub async fn serve_stdio(opts: McpOptions) -> io::Result<()> {
    let backend: Arc<dyn Backend> = match opts.backend {
        Some(b) => b,
        None => Arc::new(Standalone::from_environment().map_err(|e| io::Error::other(e.to_string()))?),
    };
    server::serve(tokio::io::stdin(), tokio::io::stdout(), backend).await
}
