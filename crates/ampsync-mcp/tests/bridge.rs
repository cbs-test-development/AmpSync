//! The bridge (D29): a `BridgeBackend` talking to `serve_connection` over in-memory streams,
//! with a stub backend on the app's side.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ampsync_mcp::backend::*;
use ampsync_mcp::bridge::*;
use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::task::JoinHandle;

fn snap(id: &str, state: JobState, bytes_done: u64) -> JobSnapshot {
    JobSnapshot {
        job_id: id.into(),
        state,
        url: "https://contoso.sharepoint.com/sites/T/Docs/P".into(),
        dest: "/d".into(),
        message: String::new(),
        elapsed_s: 0,
        files_total: 1,
        files_done: 0,
        files_skipped: 0,
        files_failed: 0,
        bytes_total: 100,
        bytes_done,
        rate_bps: 0,
        eta_s: None,
        current_files: vec![],
        failures: vec![],
        summary: None,
        error: None,
        needs_sign_in_host: None,
    }
}

#[derive(Default)]
struct Stub {
    /// The assistant this connection was told about (see `with_client`).
    client: String,
}

fn unsupported<T>() -> ToolResult<T> {
    Err(ToolError::new("unsupported", "not in this stub"))
}

#[async_trait]
impl Backend for Stub {
    fn mode(&self) -> &'static str {
        "desktop"
    }
    fn with_client(&self, name: &str) -> Option<Arc<dyn Backend>> {
        Some(Arc::new(Stub {
            client: name.to_string(),
        }))
    }
    async fn get_config(&self) -> ToolResult<ConfigInfo> {
        Ok(ConfigInfo {
            backend: "desktop".into(),
            version: "9.9.9".into(),
            allowed_roots: vec!["/r".into()],
            allow_anywhere: false,
            confirm_downloads: true,
            confirmation_enforced: true,
            max_running_jobs: 1,
            max_list_entries: 5000,
            jobs_end_with_process: false,
            note: String::new(),
        })
    }
    async fn list_sessions(&self) -> ToolResult<SessionList> {
        unsupported()
    }
    async fn check_session(&self, _: &str) -> ToolResult<SessionCheck> {
        unsupported()
    }
    async fn list_folder(&self, req: ListFolderRequest) -> ToolResult<FolderListing> {
        // A big answer: well past the browser link's 256 KiB frame.
        let entries = (0..8000)
            .map(|i| FolderEntry {
                path: format!("{}/file-{i:05}-{}", req.url, "x".repeat(60)),
                kind: EntryKind::File,
                size: Some(i),
            })
            .collect::<Vec<_>>();
        Ok(FolderListing {
            folder: "P".into(),
            depth: req.depth,
            returned: entries.len() as u64,
            entries,
            truncated: false,
            totals: FolderTotals::default(),
            totals_complete: true,
        })
    }
    async fn plan_download(&self, _: DownloadRequest) -> ToolResult<PlanInfo> {
        unsupported()
    }
    async fn start_download(&self, req: DownloadRequest) -> ToolResult<JobSnapshot> {
        if req.dest.contains("forbidden") {
            return Err(ToolError::new("dest_not_allowed", "not allowed here"));
        }
        Ok(snap("1", JobState::PendingApproval, 0))
    }
    async fn job_status(&self, id: &str) -> ToolResult<JobSnapshot> {
        if id == "slow" {
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
        let mut s = snap(id, JobState::Running, 5);
        if id == "who" {
            s.message = self.client.clone();
        }
        Ok(s)
    }
    async fn wait_for_job(
        &self,
        id: &str,
        _t: Duration,
        on_progress: ProgressFn<'_>,
    ) -> ToolResult<JobSnapshot> {
        for done in [10, 20, 30] {
            on_progress(&snap(id, JobState::Running, done));
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        Ok(snap(id, JobState::Finished, 100))
    }
    async fn list_jobs(&self) -> ToolResult<JobList> {
        unsupported()
    }
    async fn pause_job(&self, _: &str) -> ToolResult<JobSnapshot> {
        unsupported()
    }
    async fn resume_job(&self, _: &str) -> ToolResult<JobSnapshot> {
        unsupported()
    }
    async fn cancel_job(&self, id: &str) -> ToolResult<JobSnapshot> {
        Ok(snap(id, JobState::Cancelled, 0))
    }
    async fn sign_in(&self, url: &str) -> ToolResult<SignInInfo> {
        Ok(SignInInfo {
            host: url.into(),
            status: SignInState::WaitingForUser,
            message: "look at the window".into(),
        })
    }
}

/// Connects each time to a fresh in-memory server; keeps the server tasks so a test can kill them.
struct MemConnector {
    servers: Mutex<Vec<JoinHandle<()>>>,
    refuse: AtomicBool,
    connects: AtomicUsize,
}

impl MemConnector {
    fn new() -> Arc<Self> {
        Arc::new(MemConnector {
            servers: Mutex::default(),
            refuse: AtomicBool::new(false),
            connects: AtomicUsize::new(0),
        })
    }
    fn kill_servers(&self) {
        for h in self.servers.lock().unwrap().drain(..) {
            h.abort();
        }
    }
}

#[async_trait]
impl Connector for MemConnector {
    async fn connect(&self) -> std::io::Result<(BoxRead, BoxWrite)> {
        if self.refuse.load(Ordering::SeqCst) {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        }
        self.connects.fetch_add(1, Ordering::SeqCst);
        let (client, server) = tokio::io::duplex(64 * 1024);
        let (sr, sw) = tokio::io::split(server);
        let h = tokio::spawn(async move {
            let _ = serve_connection(sr, sw, Arc::new(Stub::default()), "9.9.9").await;
        });
        self.servers.lock().unwrap().push(h);
        let (cr, cw) = tokio::io::split(client);
        Ok((Box::new(cr), Box::new(cw)))
    }
}

async fn client(c: &Arc<MemConnector>) -> BridgeBackend {
    BridgeBackend::connect(c.clone(), "test", Duration::ZERO)
        .await
        .unwrap()
}

fn req(dest: &str) -> DownloadRequest {
    DownloadRequest {
        url: "https://contoso.sharepoint.com/sites/T/Docs/P".into(),
        dest: dest.into(),
        include: vec![],
        exclude: vec![],
    }
}

#[tokio::test]
async fn calls_are_forwarded_with_results_and_errors() {
    let c = MemConnector::new();
    let b = client(&c).await;
    assert_eq!(b.mode(), "desktop");
    assert_eq!(b.app_version().await.as_deref(), Some("9.9.9"));
    let cfg = b.get_config().await.unwrap();
    assert_eq!(cfg.version, "9.9.9");
    assert!(cfg.confirmation_enforced);
    let s = b.start_download(req("/ok")).await.unwrap();
    assert_eq!(s.state, JobState::PendingApproval);
    let e = b.start_download(req("/forbidden")).await.unwrap_err();
    assert_eq!(e.code, "dest_not_allowed");
    assert_eq!(e.message, "not allowed here");
    let si = b.sign_in("contoso.sharepoint.com").await.unwrap();
    assert_eq!(si.status, SignInState::WaitingForUser);
    assert_eq!(b.cancel_job("5").await.unwrap().state, JobState::Cancelled);
    assert_eq!(b.list_jobs().await.unwrap_err().code, "unsupported");
}

#[tokio::test]
async fn large_results_pass_the_old_browser_link_limit() {
    let c = MemConnector::new();
    let b = client(&c).await;
    let l = b
        .list_folder(ListFolderRequest {
            url: "u".into(),
            depth: 1,
            max_entries: 8000,
        })
        .await
        .unwrap();
    assert_eq!(l.entries.len(), 8000);
    assert!(serde_json::to_vec(&l).unwrap().len() > 512 * 1024);
}

#[tokio::test]
async fn concurrent_calls_are_multiplexed_by_id() {
    let c = MemConnector::new();
    let b = Arc::new(client(&c).await);
    let started = Instant::now();
    let slow = {
        let b = b.clone();
        tokio::spawn(async move { b.job_status("slow").await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    // The fast call is answered while the slow one is still waiting on the same connection.
    let fast = b.job_status("fast").await.unwrap();
    assert_eq!(fast.job_id, "fast");
    assert!(started.elapsed() < Duration::from_millis(350));
    let slow = slow.await.unwrap().unwrap();
    assert_eq!(slow.job_id, "slow");
    assert_eq!(c.connects.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn wait_for_job_relays_progress_then_the_result() {
    let c = MemConnector::new();
    let b = client(&c).await;
    let seen = Mutex::new(Vec::new());
    let done = b
        .wait_for_job("3", Duration::from_secs(5), &|s: &JobSnapshot| {
            seen.lock().unwrap().push(s.bytes_done);
        })
        .await
        .unwrap();
    assert_eq!(done.state, JobState::Finished);
    assert_eq!(*seen.lock().unwrap(), vec![10, 20, 30]);
}

#[tokio::test]
async fn a_dropped_connection_fails_calls_clearly_and_reconnects_on_the_next() {
    let c = MemConnector::new();
    let b = Arc::new(client(&c).await);
    let slow = {
        let b = b.clone();
        tokio::spawn(async move { b.job_status("slow").await })
    };
    tokio::time::sleep(Duration::from_millis(80)).await;
    c.kill_servers();
    let err = slow.await.unwrap().unwrap_err();
    assert_eq!(err.code, "app_closed");
    assert!(err.message.contains("AmpSync was closed"), "{}", err.message);

    // The app is gone: the next call says so instead of hanging.
    c.refuse.store(true, Ordering::SeqCst);
    let err = b.get_config().await.unwrap_err();
    assert_eq!(err.code, "app_closed");

    // The app is back: the next call reconnects by itself.
    c.refuse.store(false, Ordering::SeqCst);
    assert_eq!(b.get_config().await.unwrap().version, "9.9.9");
    assert_eq!(c.connects.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn connect_retries_until_the_app_listens_and_then_gives_up() {
    let c = MemConnector::new();
    c.refuse.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let r = BridgeBackend::connect(c.clone(), "t", Duration::from_millis(600)).await;
    assert!(matches!(r, Err(ConnectError::Unreachable(_))));
    assert!(started.elapsed() >= Duration::from_millis(500));

    let c2 = c.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        c2.refuse.store(false, Ordering::SeqCst);
    });
    assert!(
        BridgeBackend::connect(c, "t", Duration::from_secs(5))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_protocol_mismatch_is_refused_at_hello() {
    let (client, server) = tokio::io::duplex(4096);
    let (sr, sw) = tokio::io::split(server);
    tokio::spawn(async move {
        let _ = serve_connection(sr, sw, Arc::new(Stub::default()), "9.9.9").await;
    });
    let (cr, mut cw) = tokio::io::split(client);
    let hello = ToApp {
        id: "1".into(),
        call: Call::Hello {
            protocol: PROTOCOL + 1,
            client_version: "future".into(),
        },
    };
    cw.write_all(&encode_frame(&hello).unwrap()).await.unwrap();
    let mut lines = BufReader::new(cr).lines();
    let line = lines.next_line().await.unwrap().unwrap();
    let FromApp::Reply {
        result: Outcome::Err(e),
        ..
    } = serde_json::from_str(&line).unwrap()
    else {
        panic!("expected an error reply: {line}");
    };
    assert_eq!(e.code, "protocol_mismatch");
    // ... and the app hangs up.
    assert!(lines.next_line().await.unwrap().is_none());
}

#[tokio::test]
async fn a_call_before_hello_is_refused() {
    let (client, server) = tokio::io::duplex(4096);
    let (sr, sw) = tokio::io::split(server);
    tokio::spawn(async move {
        let _ = serve_connection(sr, sw, Arc::new(Stub::default()), "9.9.9").await;
    });
    let (cr, mut cw) = tokio::io::split(client);
    let first = ToApp {
        id: "1".into(),
        call: Call::GetConfig,
    };
    cw.write_all(&encode_frame(&first).unwrap()).await.unwrap();
    let mut lines = BufReader::new(cr).lines();
    let line = lines.next_line().await.unwrap().unwrap();
    assert!(line.contains("hello_required"), "{line}");
}

#[tokio::test]
async fn the_assistant_name_reaches_the_app_and_survives_a_reconnect() {
    let c = MemConnector::new();
    let b = client(&c).await;
    assert_eq!(b.job_status("who").await.unwrap().message, "");
    b.set_client("Claude Code").await;
    assert_eq!(b.job_status("who").await.unwrap().message, "Claude Code");
    // A fresh connection after the app went away knows the assistant again.
    c.kill_servers();
    assert!(b.job_status("who").await.is_err());
    assert_eq!(b.job_status("who").await.unwrap().message, "Claude Code");
    assert_eq!(c.connects.load(Ordering::SeqCst), 2);
}
