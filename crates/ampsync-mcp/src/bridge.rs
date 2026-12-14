//! The desktop bridge (D29): the MCP process talks to the running AmpSync app over a per-user
//! named pipe (Windows) or Unix socket (Linux), so AI-started downloads land in the app's queue.
//!
//! This module holds protocol v1 and both ends of it, because the request and result structs live
//! in [`crate::backend`] and the app already depends on this crate:
//!
//! - [`ToApp`] / [`FromApp`]: the messages. NDJSON (one JSON object per line), the same framing
//!   idea as the browser link. The frame cap is [`MAX_FRAME`] (8 MiB, unlike the browser link's
//!   256 KiB) because a `list_folder` result can be large; a longer line closes the connection.
//! - [`serve_connection`]: the app's end. It dispatches each call to a [`Backend`] and runs calls
//!   concurrently, one task each.
//! - [`BridgeBackend`]: the MCP process's end. It is a [`Backend`] that forwards every call, with
//!   concurrent calls multiplexed by id. If the connection drops it fails the calls in flight
//!   with a clear message and reconnects on the next call.
//!
//! The client sends `hello` first. A different `protocol` is refused with code
//! `protocol_mismatch`, and the caller falls back to the in-process backend.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use crate::backend::*;

/// Protocol version spoken by this build.
pub const PROTOCOL: u32 = 1;

/// Longest accepted line (8 MiB).
pub const MAX_FRAME: usize = 8 * 1024 * 1024;

/// How long the handshake may take before the app counts as unresponsive.
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// What the AI sees when the app goes away mid-call.
pub const APP_CLOSED: &str = "AmpSync was closed; reopen it or retry.";

// ----- messages -----

/// One request. `id` is chosen by the client and echoed in the reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToApp {
    pub id: String,
    pub call: Call,
}

/// A [`Backend`] method with its arguments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Call {
    Hello {
        protocol: u32,
        client_version: String,
    },
    /// Sent once after `hello`: the assistant on the MCP side (a display name such as "Claude
    /// Code"), shown in the app's approval prompt and queue. Additive: an app that does not know
    /// the op answers an error, which the sender ignores.
    SetClient {
        name: String,
    },
    GetConfig,
    ListSessions,
    CheckSession {
        url_or_host: String,
    },
    ListFolder(ListFolderRequest),
    PlanDownload(DownloadRequest),
    StartDownload(DownloadRequest),
    JobStatus {
        job_id: String,
    },
    ListJobs,
    PauseJob {
        job_id: String,
    },
    ResumeJob {
        job_id: String,
    },
    CancelJob {
        job_id: String,
    },
    SignIn {
        url: String,
    },
    WaitForJob {
        job_id: String,
        timeout_ms: u64,
    },
}

/// A failed call: the [`ToolError`] fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeError {
    pub code: String,
    pub message: String,
}

impl From<ToolError> for BridgeError {
    fn from(e: ToolError) -> Self {
        BridgeError {
            code: e.code.into_owned(),
            message: e.message,
        }
    }
}

impl From<BridgeError> for ToolError {
    fn from(e: BridgeError) -> Self {
        ToolError::with_code(e.code, e.message)
    }
}

/// The result of a call: `{"ok": <value>}` or `{"err": {code, message}}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok(Value),
    Err(BridgeError),
}

/// What the app sends back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum FromApp {
    /// The answer to the request with this id.
    Reply { id: String, result: Outcome },
    /// Unsolicited while a `wait_for_job` with this id waits.
    Progress { id: String, snapshot: Box<JobSnapshot> },
}

/// The `Ok` value of the `hello` call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloOk {
    pub protocol: u32,
    pub app_version: String,
}

// ----- framing -----

/// One NDJSON line. Errors when it would exceed [`MAX_FRAME`].
pub fn encode_frame<T: Serialize>(msg: &T) -> io::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(msg).map_err(io::Error::other)?;
    bytes.push(b'\n');
    if bytes.len() > MAX_FRAME {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
    }
    Ok(bytes)
}

/// The next line without its newline; `None` at end of stream. A line over [`MAX_FRAME`] or a
/// stream that ends mid-line is an error: the caller hangs up.
pub async fn read_frame<R: AsyncBufReadExt + Unpin>(rd: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    let n = rd.take(MAX_FRAME as u64 + 1).read_until(b'\n', &mut buf).await?;
    if n == 0 {
        return Ok(None);
    }
    if buf.pop() != Some(b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "message too large or cut off",
        ));
    }
    Ok(Some(buf))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

// ----- the app's end -----

fn outcome<T: Serialize>(r: ToolResult<T>) -> Outcome {
    match r {
        Ok(v) => match serde_json::to_value(v) {
            Ok(v) => Outcome::Ok(v),
            Err(e) => Outcome::Err(BridgeError {
                code: "internal_error".into(),
                message: format!("Internal error: {e}"),
            }),
        },
        Err(e) => Outcome::Err(e.into()),
    }
}

/// Run one call against the backend.
async fn dispatch(
    backend: &dyn Backend,
    id: &str,
    call: Call,
    out: &mpsc::UnboundedSender<FromApp>,
) -> Outcome {
    match call {
        // Only valid as the first message; handled by the connection loop.
        Call::Hello { .. } => Outcome::Err(BridgeError {
            code: "protocol_error".into(),
            message: "hello was already exchanged".into(),
        }),
        Call::SetClient { .. } => outcome(Ok(serde_json::json!({}))),
        Call::GetConfig => outcome(backend.get_config().await),
        Call::ListSessions => outcome(backend.list_sessions().await),
        Call::CheckSession { url_or_host } => outcome(backend.check_session(&url_or_host).await),
        Call::ListFolder(r) => outcome(backend.list_folder(r).await),
        Call::PlanDownload(r) => outcome(backend.plan_download(r).await),
        Call::StartDownload(r) => outcome(backend.start_download(r).await),
        Call::JobStatus { job_id } => outcome(backend.job_status(&job_id).await),
        Call::ListJobs => outcome(backend.list_jobs().await),
        Call::PauseJob { job_id } => outcome(backend.pause_job(&job_id).await),
        Call::ResumeJob { job_id } => outcome(backend.resume_job(&job_id).await),
        Call::CancelJob { job_id } => outcome(backend.cancel_job(&job_id).await),
        Call::SignIn { url } => outcome(backend.sign_in(&url).await),
        Call::WaitForJob { job_id, timeout_ms } => {
            let progress = |snap: &JobSnapshot| {
                let _ = out.send(FromApp::Progress {
                    id: id.to_string(),
                    snapshot: Box::new(snap.clone()),
                });
            };
            outcome(
                backend
                    .wait_for_job(&job_id, Duration::from_millis(timeout_ms), &progress)
                    .await,
            )
        }
    }
}

fn reply(id: &str, result: Outcome) -> FromApp {
    FromApp::Reply {
        id: id.to_string(),
        result,
    }
}

/// Serve one client until it hangs up. `app_version` is reported in the handshake.
///
/// The first message must be `hello` with this build's [`PROTOCOL`]; anything else is answered
/// with an error and the connection ends. Calls run concurrently; when the client goes away,
/// the calls still running are dropped.
pub async fn serve_connection<R, W>(
    reader: R,
    writer: W,
    backend: Arc<dyn Backend>,
    app_version: &str,
) -> io::Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out, mut out_rx) = mpsc::unbounded_channel::<FromApp>();
    let writer_task = tokio::spawn(async move {
        let mut writer = writer;
        while let Some(msg) = out_rx.recv().await {
            let line = match encode_frame(&msg) {
                Ok(l) => l,
                // A result too large for one frame becomes an error the AI can act on.
                Err(_) => match &msg {
                    FromApp::Reply { id, .. } => {
                        let too_big = reply(
                            id,
                            Outcome::Err(BridgeError {
                                code: "result_too_large".into(),
                                message: "The result was too large to pass on. Ask for less (a smaller depth or max_entries).".into(),
                            }),
                        );
                        match encode_frame(&too_big) {
                            Ok(l) => l,
                            Err(_) => continue,
                        }
                    }
                    FromApp::Progress { .. } => continue,
                },
            };
            if writer.write_all(&line).await.is_err() || writer.flush().await.is_err() {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });

    let mut rd = BufReader::new(reader);
    let mut tasks: JoinSet<()> = JoinSet::new();
    let mut said_hello = false;
    // The backend for this connection: `SetClient` may swap it for one that knows the assistant.
    let mut backend = backend;
    let result = loop {
        let frame = match read_frame(&mut rd).await {
            Ok(Some(f)) => f,
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        };
        if frame.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        while tasks.try_join_next().is_some() {}
        let req: ToApp = match serde_json::from_slice(&frame) {
            Ok(r) => r,
            Err(e) => {
                let _ = out.send(reply(
                    "",
                    Outcome::Err(BridgeError {
                        code: "protocol_error".into(),
                        message: format!("unreadable request: {e}"),
                    }),
                ));
                if said_hello {
                    continue;
                }
                break Ok(());
            }
        };
        if !said_hello {
            let Call::Hello { protocol, .. } = req.call else {
                let _ = out.send(reply(
                    &req.id,
                    Outcome::Err(BridgeError {
                        code: "hello_required".into(),
                        message: "the first message must be hello".into(),
                    }),
                ));
                break Ok(());
            };
            if protocol != PROTOCOL {
                let _ = out.send(reply(
                    &req.id,
                    Outcome::Err(BridgeError {
                        code: "protocol_mismatch".into(),
                        message: format!("this AmpSync speaks bridge protocol {PROTOCOL}, not {protocol}"),
                    }),
                ));
                break Ok(());
            }
            said_hello = true;
            let hello = HelloOk {
                protocol: PROTOCOL,
                app_version: app_version.to_string(),
            };
            let _ = out.send(reply(&req.id, outcome::<HelloOk>(Ok(hello))));
            continue;
        }
        if let Call::SetClient { name } = &req.call {
            if let Some(b) = backend.with_client(name) {
                backend = b;
            }
            let _ = out.send(reply(&req.id, Outcome::Ok(serde_json::json!({}))));
            continue;
        }
        let (backend, out) = (backend.clone(), out.clone());
        tasks.spawn(async move {
            let result = dispatch(backend.as_ref(), &req.id, req.call, &out).await;
            let _ = out.send(reply(&req.id, result));
        });
    };
    // Calls that are still running belong to a client that has gone.
    tasks.abort_all();
    drop(out);
    // Let a final error reply (hello refused) reach the client before the stream closes.
    let _ = tokio::time::timeout(Duration::from_secs(2), writer_task).await;
    result
}

// ----- the MCP process's end -----

pub type BoxRead = Box<dyn AsyncRead + Send + Unpin>;
pub type BoxWrite = Box<dyn AsyncWrite + Send + Unpin>;

/// Opens a connection to the app. [`IpcConnector`] uses the per-user pipe or socket; tests use
/// in-memory streams.
#[async_trait]
pub trait Connector: Send + Sync {
    async fn connect(&self) -> io::Result<(BoxRead, BoxWrite)>;
}

/// The per-user named pipe (Windows) or Unix socket (Linux) of the running app.
pub struct IpcConnector;

#[async_trait]
impl Connector for IpcConnector {
    #[cfg(windows)]
    async fn connect(&self) -> io::Result<(BoxRead, BoxWrite)> {
        use tokio::net::windows::named_pipe::ClientOptions;
        const ERROR_PIPE_BUSY: i32 = 231;
        let name = ampsync_core::ipc::mcp_pipe_name_for(&ampsync_core::ipc::current_user_sid()?);
        let mut busy = 0;
        let client = loop {
            match ClientOptions::new().open(&name) {
                Ok(c) => break c,
                // Every instance is serving someone for a moment: try again shortly.
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && busy < 10 => {
                    busy += 1;
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(e) => return Err(e),
            }
        };
        let (r, w) = tokio::io::split(client);
        Ok((Box::new(r), Box::new(w)))
    }

    #[cfg(unix)]
    async fn connect(&self) -> io::Result<(BoxRead, BoxWrite)> {
        let stream = tokio::net::UnixStream::connect(ampsync_core::ipc::mcp_socket_path()).await?;
        let (r, w) = tokio::io::split(stream);
        Ok((Box::new(r), Box::new(w)))
    }
}

/// Why no bridge connection could be made.
#[derive(Debug)]
pub enum ConnectError {
    /// Nothing is listening (the app is not running, or its bridge is off).
    Unreachable(io::Error),
    /// The app speaks another protocol version.
    ProtocolMismatch(String),
    /// Something answered but not as the bridge should.
    Handshake(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConnectError::Unreachable(e) => write!(f, "the AmpSync app is not reachable: {e}"),
            ConnectError::ProtocolMismatch(m) => write!(f, "{m}"),
            ConnectError::Handshake(m) => write!(f, "the AmpSync app did not answer the handshake: {m}"),
        }
    }
}

impl std::error::Error for ConnectError {}

struct Pending {
    reply: oneshot::Sender<Outcome>,
    progress: Option<mpsc::UnboundedSender<JobSnapshot>>,
}

/// One live connection: a writer channel and a reader task that routes replies to waiters.
struct Conn {
    tx: mpsc::UnboundedSender<Vec<u8>>,
    pending: Arc<Mutex<HashMap<String, Pending>>>,
    dead: Arc<AtomicBool>,
    app_version: Mutex<String>,
}

impl Conn {
    fn open(rd: BoxRead, mut wr: BoxWrite) -> Arc<Conn> {
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let pending: Arc<Mutex<HashMap<String, Pending>>> = Arc::default();
        let dead = Arc::new(AtomicBool::new(false));

        let dead_w = dead.clone();
        let pending_w = pending.clone();
        tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                if wr.write_all(&line).await.is_err() || wr.flush().await.is_err() {
                    break;
                }
            }
            dead_w.store(true, Ordering::SeqCst);
            lock(&pending_w).clear();
        });

        let (dead_r, pending_r) = (dead.clone(), pending.clone());
        tokio::spawn(async move {
            let mut rd = BufReader::new(rd);
            while let Ok(Some(frame)) = read_frame(&mut rd).await {
                match serde_json::from_slice::<FromApp>(&frame) {
                    Ok(FromApp::Reply { id, result }) => {
                        if let Some(p) = lock(&pending_r).remove(&id) {
                            let _ = p.reply.send(result);
                        }
                    }
                    Ok(FromApp::Progress { id, snapshot }) => {
                        if let Some(p) = lock(&pending_r).get(&id)
                            && let Some(tx) = &p.progress
                        {
                            let _ = tx.send(*snapshot);
                        }
                    }
                    Err(_) => {}
                }
            }
            // The app went away: waiters see their reply channel close.
            dead_r.store(true, Ordering::SeqCst);
            lock(&pending_r).clear();
        });
        Arc::new(Conn {
            tx,
            pending,
            dead,
            app_version: Mutex::new(String::new()),
        })
    }

    fn is_dead(&self) -> bool {
        self.dead.load(Ordering::SeqCst)
    }

    /// Send a request and wait for its reply (and relay progress to `on_progress`).
    async fn call(&self, id: String, call: Call, on_progress: Option<ProgressFn<'_>>) -> Result<Outcome, ()> {
        let line = encode_frame(&ToApp { id: id.clone(), call }).map_err(|_| ())?;
        let (reply_tx, mut reply_rx) = oneshot::channel();
        let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
        {
            let mut p = lock(&self.pending);
            // Checked under the lock: a connection that has just died cleared the map and must
            // not get a new entry nobody will answer.
            if self.is_dead() {
                return Err(());
            }
            p.insert(
                id.clone(),
                Pending {
                    reply: reply_tx,
                    progress: on_progress.is_some().then_some(progress_tx),
                },
            );
        }
        // Forget the entry if this future is dropped (the AI cancelled the call).
        struct Forget<'a>(&'a Conn, String);
        impl Drop for Forget<'_> {
            fn drop(&mut self) {
                lock(&self.0.pending).remove(&self.1);
            }
        }
        let _forget = Forget(self, id);
        if self.tx.send(line).is_err() {
            return Err(());
        }
        loop {
            tokio::select! {
                r = &mut reply_rx => return r.map_err(|_| ()),
                Some(snap) = progress_rx.recv() => {
                    if let Some(f) = on_progress {
                        f(&snap);
                    }
                }
            }
        }
    }
}

/// A [`Backend`] that forwards every call to the running AmpSync app.
pub struct BridgeBackend {
    connector: Arc<dyn Connector>,
    conn: tokio::sync::Mutex<Option<Arc<Conn>>>,
    next_id: AtomicU64,
    client_version: String,
    /// The assistant's display name, re-sent after every reconnect.
    client_name: Mutex<Option<String>>,
}

impl BridgeBackend {
    /// Connect and complete the handshake, retrying while nothing listens for up to `wait` (the
    /// app may be starting). `Duration::ZERO` tries once. A protocol mismatch ends at once.
    pub async fn connect(
        connector: Arc<dyn Connector>,
        client_version: &str,
        wait: Duration,
    ) -> Result<BridgeBackend, ConnectError> {
        let this = BridgeBackend {
            connector,
            conn: tokio::sync::Mutex::new(None),
            next_id: AtomicU64::new(1),
            client_version: client_version.to_string(),
            client_name: Mutex::new(None),
        };
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            match this.open().await {
                Ok(conn) => {
                    *this.conn.lock().await = Some(conn);
                    return Ok(this);
                }
                Err(ConnectError::Unreachable(e)) => {
                    if tokio::time::Instant::now() >= deadline {
                        return Err(ConnectError::Unreachable(e));
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
                Err(other) => return Err(other),
            }
        }
    }

    /// The app's version, from the handshake of the current connection.
    pub async fn app_version(&self) -> Option<String> {
        self.conn
            .lock()
            .await
            .as_ref()
            .map(|c| lock(&c.app_version).clone())
    }

    fn new_id(&self) -> String {
        self.next_id.fetch_add(1, Ordering::SeqCst).to_string()
    }

    async fn open(&self) -> Result<Arc<Conn>, ConnectError> {
        let (rd, wr) = self
            .connector
            .connect()
            .await
            .map_err(ConnectError::Unreachable)?;
        let conn = Conn::open(rd, wr);
        let hello = Call::Hello {
            protocol: PROTOCOL,
            client_version: self.client_version.clone(),
        };
        let answer = tokio::time::timeout(HELLO_TIMEOUT, conn.call(self.new_id(), hello, None))
            .await
            .map_err(|_| ConnectError::Handshake("timed out".into()))?
            .map_err(|()| ConnectError::Handshake("the connection closed".into()))?;
        match answer {
            Outcome::Ok(v) => {
                let ok: HelloOk =
                    serde_json::from_value(v).map_err(|e| ConnectError::Handshake(e.to_string()))?;
                *lock(&conn.app_version) = ok.app_version;
                let name = lock(&self.client_name).clone();
                if let Some(name) = name {
                    // Best effort: an older app does not know the op.
                    let _ = tokio::time::timeout(
                        HELLO_TIMEOUT,
                        conn.call(self.new_id(), Call::SetClient { name }, None),
                    )
                    .await;
                }
                Ok(conn)
            }
            Outcome::Err(e) if e.code == "protocol_mismatch" => {
                Err(ConnectError::ProtocolMismatch(e.message))
            }
            Outcome::Err(e) => Err(ConnectError::Handshake(e.message)),
        }
    }

    /// The live connection, reconnecting if the last one dropped.
    async fn live(&self) -> ToolResult<Arc<Conn>> {
        let mut guard = self.conn.lock().await;
        if let Some(c) = guard.as_ref()
            && !c.is_dead()
        {
            return Ok(c.clone());
        }
        match self.open().await {
            Ok(c) => {
                *guard = Some(c.clone());
                Ok(c)
            }
            Err(ConnectError::Unreachable(_)) => {
                *guard = None;
                Err(ToolError::new("app_closed", APP_CLOSED))
            }
            Err(e) => {
                *guard = None;
                Err(ToolError::new(
                    "bridge_error",
                    format!("Could not reconnect to the AmpSync app: {e}"),
                ))
            }
        }
    }

    async fn raw(&self, call: Call, on_progress: Option<ProgressFn<'_>>) -> ToolResult<Value> {
        let conn = self.live().await?;
        match conn.call(self.new_id(), call, on_progress).await {
            Ok(Outcome::Ok(v)) => Ok(v),
            Ok(Outcome::Err(e)) => Err(e.into()),
            Err(()) => Err(ToolError::new("app_closed", APP_CLOSED)),
        }
    }

    async fn typed<T: DeserializeOwned>(&self, call: Call) -> ToolResult<T> {
        let v = self.raw(call, None).await?;
        serde_json::from_value(v).map_err(|e| {
            ToolError::new(
                "bridge_error",
                format!("The AmpSync app sent an unexpected answer: {e}"),
            )
        })
    }
}

#[async_trait]
impl Backend for BridgeBackend {
    fn mode(&self) -> &'static str {
        "desktop"
    }

    async fn set_client(&self, name: &str) {
        *lock(&self.client_name) = Some(name.to_string());
        let _ = self
            .raw(
                Call::SetClient {
                    name: name.to_string(),
                },
                None,
            )
            .await;
    }

    async fn get_config(&self) -> ToolResult<ConfigInfo> {
        self.typed(Call::GetConfig).await
    }

    async fn list_sessions(&self) -> ToolResult<SessionList> {
        self.typed(Call::ListSessions).await
    }

    async fn check_session(&self, url_or_host: &str) -> ToolResult<SessionCheck> {
        self.typed(Call::CheckSession {
            url_or_host: url_or_host.to_string(),
        })
        .await
    }

    async fn list_folder(&self, req: ListFolderRequest) -> ToolResult<FolderListing> {
        self.typed(Call::ListFolder(req)).await
    }

    async fn plan_download(&self, req: DownloadRequest) -> ToolResult<PlanInfo> {
        self.typed(Call::PlanDownload(req)).await
    }

    async fn start_download(&self, req: DownloadRequest) -> ToolResult<JobSnapshot> {
        self.typed(Call::StartDownload(req)).await
    }

    async fn job_status(&self, job_id: &str) -> ToolResult<JobSnapshot> {
        self.typed(Call::JobStatus {
            job_id: job_id.to_string(),
        })
        .await
    }

    async fn wait_for_job(
        &self,
        job_id: &str,
        timeout: Duration,
        on_progress: ProgressFn<'_>,
    ) -> ToolResult<JobSnapshot> {
        let call = Call::WaitForJob {
            job_id: job_id.to_string(),
            timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        };
        let v = self.raw(call, Some(on_progress)).await?;
        serde_json::from_value(v).map_err(|e| {
            ToolError::new(
                "bridge_error",
                format!("The AmpSync app sent an unexpected answer: {e}"),
            )
        })
    }

    async fn list_jobs(&self) -> ToolResult<JobList> {
        self.typed(Call::ListJobs).await
    }

    async fn pause_job(&self, job_id: &str) -> ToolResult<JobSnapshot> {
        self.typed(Call::PauseJob {
            job_id: job_id.to_string(),
        })
        .await
    }

    async fn resume_job(&self, job_id: &str) -> ToolResult<JobSnapshot> {
        self.typed(Call::ResumeJob {
            job_id: job_id.to_string(),
        })
        .await
    }

    async fn cancel_job(&self, job_id: &str) -> ToolResult<JobSnapshot> {
        self.typed(Call::CancelJob {
            job_id: job_id.to_string(),
        })
        .await
    }

    async fn sign_in(&self, url: &str) -> ToolResult<SignInInfo> {
        self.typed(Call::SignIn { url: url.to_string() }).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_calls() -> Vec<Call> {
        let dl = DownloadRequest {
            url: "https://contoso.sharepoint.com/sites/T/Docs/P".into(),
            dest: "C:\\Users\\me\\Downloads\\AmpSync\\P".into(),
            include: vec!["*.pdf".into()],
            exclude: vec![],
        };
        vec![
            Call::Hello {
                protocol: PROTOCOL,
                client_version: "1.4.0".into(),
            },
            Call::GetConfig,
            Call::ListSessions,
            Call::CheckSession {
                url_or_host: "contoso.sharepoint.com".into(),
            },
            Call::ListFolder(ListFolderRequest {
                url: dl.url.clone(),
                depth: 2,
                max_entries: 500,
            }),
            Call::PlanDownload(dl.clone()),
            Call::StartDownload(dl),
            Call::JobStatus { job_id: "7".into() },
            Call::ListJobs,
            Call::PauseJob { job_id: "7".into() },
            Call::ResumeJob { job_id: "7".into() },
            Call::CancelJob { job_id: "7".into() },
            Call::SignIn {
                url: "contoso.sharepoint.com".into(),
            },
            Call::WaitForJob {
                job_id: "7".into(),
                timeout_ms: 55_000,
            },
        ]
    }

    #[test]
    fn every_call_round_trips() {
        for call in all_calls() {
            let msg = ToApp {
                id: "42".into(),
                call: call.clone(),
            };
            let line = encode_frame(&msg).unwrap();
            assert_eq!(*line.last().unwrap(), b'\n');
            let back: ToApp = serde_json::from_slice(&line).unwrap();
            assert_eq!(back, msg, "{call:?}");
        }
    }

    #[test]
    fn calls_have_a_stable_wire_shape() {
        let v = serde_json::to_value(ToApp {
            id: "1".into(),
            call: Call::JobStatus { job_id: "9".into() },
        })
        .unwrap();
        assert_eq!(
            v,
            serde_json::json!({"id":"1","call":{"op":"job_status","job_id":"9"}})
        );
        let v = serde_json::to_value(ToApp {
            id: "2".into(),
            call: Call::GetConfig,
        })
        .unwrap();
        assert_eq!(v, serde_json::json!({"id":"2","call":{"op":"get_config"}}));
    }

    #[test]
    fn replies_round_trip() {
        let ok = FromApp::Reply {
            id: "1".into(),
            result: Outcome::Ok(serde_json::json!({"a": 1})),
        };
        let err = FromApp::Reply {
            id: "2".into(),
            result: Outcome::Err(BridgeError {
                code: "not_signed_in".into(),
                message: "sign in".into(),
            }),
        };
        for m in [ok, err] {
            let back: FromApp = serde_json::from_slice(&encode_frame(&m).unwrap()).unwrap();
            assert_eq!(back, m);
        }
        let v = serde_json::to_value(FromApp::Reply {
            id: "1".into(),
            result: Outcome::Ok(Value::Null),
        })
        .unwrap();
        assert_eq!(v["type"], "reply");
        assert!(v["result"].get("ok").is_some());
    }

    #[test]
    fn oversized_frames_are_refused() {
        let big = Value::String("x".repeat(MAX_FRAME));
        assert!(
            encode_frame(&FromApp::Reply {
                id: "1".into(),
                result: Outcome::Ok(big)
            })
            .is_err()
        );
    }

    #[test]
    fn the_new_job_states_use_snake_case() {
        assert_eq!(
            serde_json::to_string(&JobState::PendingApproval).unwrap(),
            "\"pending_approval\""
        );
        assert_eq!(serde_json::to_string(&JobState::Denied).unwrap(), "\"denied\"");
        assert!(JobState::Denied.is_terminal());
        assert!(!JobState::PendingApproval.is_terminal());
    }
}
