//! The JSON-RPC / MCP layer against a stub backend, over `tokio::io::duplex`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ampsync_mcp::backend::*;
use ampsync_mcp::server::serve;
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines, WriteHalf, split};

struct Stub {
    /// Set when a `wait_for_job` call is dropped (cancelled).
    dropped: Arc<AtomicBool>,
}

struct SetOnDrop(Arc<AtomicBool>);
impl Drop for SetOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn snapshot() -> JobSnapshot {
    JobSnapshot {
        job_id: "job-1".into(),
        state: JobState::Running,
        url: "u".into(),
        dest: "d".into(),
        message: String::new(),
        elapsed_s: 0,
        files_total: 2,
        files_done: 1,
        files_skipped: 0,
        files_failed: 0,
        bytes_total: 100,
        bytes_done: 50,
        rate_bps: 0,
        eta_s: None,
        current_files: vec![],
        failures: vec![],
        summary: None,
        error: None,
        needs_sign_in_host: None,
    }
}

fn nope<T>() -> ToolResult<T> {
    Err(ToolError::new("stub", "the stub does not do that"))
}

#[async_trait]
impl Backend for Stub {
    fn mode(&self) -> &'static str {
        "stub"
    }
    async fn get_config(&self) -> ToolResult<ConfigInfo> {
        nope()
    }
    async fn list_sessions(&self) -> ToolResult<SessionList> {
        nope()
    }
    async fn check_session(&self, _: &str) -> ToolResult<SessionCheck> {
        nope()
    }
    async fn list_folder(&self, _: ListFolderRequest) -> ToolResult<FolderListing> {
        nope()
    }
    async fn plan_download(&self, _: DownloadRequest) -> ToolResult<PlanInfo> {
        nope()
    }
    async fn start_download(&self, _: DownloadRequest) -> ToolResult<JobSnapshot> {
        nope()
    }
    async fn job_status(&self, _: &str) -> ToolResult<JobSnapshot> {
        nope()
    }
    async fn wait_for_job(
        &self,
        id: &str,
        _: Duration,
        on_progress: ProgressFn<'_>,
    ) -> ToolResult<JobSnapshot> {
        on_progress(&snapshot());
        if id == "slow" {
            let _guard = SetOnDrop(self.dropped.clone());
            std::future::pending::<()>().await;
        }
        Ok(snapshot())
    }
    async fn list_jobs(&self) -> ToolResult<JobList> {
        nope()
    }
    async fn pause_job(&self, _: &str) -> ToolResult<JobSnapshot> {
        nope()
    }
    async fn resume_job(&self, _: &str) -> ToolResult<JobSnapshot> {
        nope()
    }
    async fn cancel_job(&self, _: &str) -> ToolResult<JobSnapshot> {
        nope()
    }
    async fn sign_in(&self, _: &str) -> ToolResult<SignInInfo> {
        nope()
    }
}

struct Client {
    to_server: WriteHalf<DuplexStream>,
    from_server: Lines<BufReader<tokio::io::ReadHalf<DuplexStream>>>,
}

impl Client {
    fn start(backend: Arc<dyn Backend>) -> Client {
        let (c2s_client, c2s_server) = tokio::io::duplex(1 << 20);
        let (s2c_server, s2c_client) = tokio::io::duplex(1 << 20);
        tokio::spawn(async move {
            let _ = serve(c2s_server, s2c_server, backend).await;
        });
        let (_unused, to_server) = split(c2s_client);
        let (from_server, _unused2) = split(s2c_client);
        Client {
            to_server,
            from_server: BufReader::new(from_server).lines(),
        }
    }

    async fn send_raw(&mut self, line: &str) {
        self.to_server.write_all(line.as_bytes()).await.unwrap();
        self.to_server.write_all(b"\n").await.unwrap();
        self.to_server.flush().await.unwrap();
    }

    async fn send(&mut self, v: Value) {
        self.send_raw(&v.to_string()).await;
    }

    async fn recv(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(5), self.from_server.next_line())
            .await
            .expect("timed out waiting for the server")
            .unwrap()
            .expect("server closed the stream");
        serde_json::from_str(&line).unwrap()
    }

    async fn request(&mut self, id: i64, method: &str, params: Value) -> Value {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }))
            .await;
        self.recv().await
    }

    async fn initialize(&mut self) -> Value {
        let r = self
            .request(
                0,
                "initialize",
                json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } }),
            )
            .await;
        self.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .await;
        r
    }
}

fn stub() -> (Arc<dyn Backend>, Arc<AtomicBool>) {
    let dropped = Arc::new(AtomicBool::new(false));
    (
        Arc::new(Stub {
            dropped: dropped.clone(),
        }),
        dropped,
    )
}

#[tokio::test]
async fn initialize_echoes_a_known_version_and_describes_the_server() {
    let mut c = Client::start(stub().0);
    let r = c
        .request(1, "initialize", json!({ "protocolVersion": "2025-03-26" }))
        .await;
    assert_eq!(r["id"], 1);
    let res = &r["result"];
    assert_eq!(res["protocolVersion"], "2025-03-26");
    assert_eq!(res["capabilities"]["tools"]["listChanged"], false);
    assert_eq!(res["serverInfo"]["name"], "ampsync");
    assert_eq!(res["serverInfo"]["title"], "AmpSync");
    assert_eq!(res["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    let instructions = res["instructions"].as_str().unwrap();
    for needle in [
        "get_config",
        "check_session",
        "plan_download",
        "wait_for_job",
        "untrusted",
    ] {
        assert!(instructions.contains(needle), "{needle} in {instructions}");
    }
}

#[tokio::test]
async fn initialize_with_an_unknown_version_answers_with_the_newest() {
    let mut c = Client::start(stub().0);
    let r = c
        .request(1, "initialize", json!({ "protocolVersion": "1999-01-01" }))
        .await;
    assert_eq!(r["result"]["protocolVersion"], "2025-11-25");
}

#[tokio::test]
async fn requests_before_initialize_are_rejected_except_ping() {
    let mut c = Client::start(stub().0);
    let r = c.request(1, "tools/list", json!({})).await;
    assert_eq!(r["error"]["code"], -32600);
    assert!(
        r["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not initialized")
    );
    let r = c.request(2, "ping", json!({})).await;
    assert_eq!(r["result"], json!({}));
    c.initialize().await;
    let r = c.request(3, "tools/list", json!({})).await;
    assert!(r["result"]["tools"].is_array());
}

#[tokio::test]
async fn unknown_methods_and_garbage_get_the_right_errors() {
    let mut c = Client::start(stub().0);
    c.initialize().await;
    let r = c.request(1, "resources/list", json!({})).await;
    assert_eq!(r["error"]["code"], -32601);

    c.send_raw("{ this is not json").await;
    let r = c.recv().await;
    assert_eq!(r["error"]["code"], -32700);
    assert!(r["id"].is_null());

    c.send_raw("[1,2]").await;
    let r = c.recv().await;
    assert_eq!(r["error"]["code"], -32600);
}

#[tokio::test]
async fn notifications_and_client_responses_get_no_reply() {
    let mut c = Client::start(stub().0);
    c.initialize().await;
    c.send(json!({ "jsonrpc": "2.0", "method": "notifications/something_else" }))
        .await;
    c.send(json!({ "jsonrpc": "2.0", "id": 77, "result": {} })).await;
    // The next message the server writes is the answer to this ping, nothing before it.
    let r = c.request(9, "ping", json!({})).await;
    assert_eq!(r["id"], 9);
}

#[tokio::test]
async fn bad_tool_calls_are_invalid_params_and_tool_failures_are_results() {
    let mut c = Client::start(stub().0);
    c.initialize().await;
    let r = c
        .request(
            1,
            "tools/call",
            json!({ "name": "no_such_tool", "arguments": {} }),
        )
        .await;
    assert_eq!(r["error"]["code"], -32602);
    assert!(r["error"]["message"].as_str().unwrap().contains("no_such_tool"));

    let r = c
        .request(
            2,
            "tools/call",
            json!({ "name": "list_folder", "arguments": { "url": "x", "surprise": 1 } }),
        )
        .await;
    assert_eq!(r["error"]["code"], -32602);
    assert!(
        r["error"]["message"].as_str().unwrap().contains("surprise"),
        "{r}"
    );

    let r = c
        .request(3, "tools/call", json!({ "name": "list_folder", "arguments": {} }))
        .await;
    assert_eq!(r["error"]["code"], -32602);

    let r = c
        .request(4, "tools/call", json!({ "name": "get_config", "arguments": {} }))
        .await;
    assert!(r["error"].is_null(), "{r}");
    assert_eq!(r["result"]["isError"], true);
    assert_eq!(r["result"]["content"][0]["text"], "the stub does not do that");
}

#[tokio::test]
async fn a_slow_call_does_not_block_ping_and_cancellation_stops_it() {
    let (backend, dropped) = stub();
    let mut c = Client::start(backend);
    c.initialize().await;
    c.send(json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call",
        "params": { "name": "wait_for_job", "arguments": { "job_id": "slow" } } }))
        .await;
    // Answered while the slow call is still running.
    let r = c.request(6, "ping", json!({})).await;
    assert_eq!(r["id"], 6);
    assert!(!dropped.load(Ordering::SeqCst));

    c.send(json!({ "jsonrpc": "2.0", "method": "notifications/cancelled", "params": { "requestId": 5 } }))
        .await;
    for _ in 0..100 {
        if dropped.load(Ordering::SeqCst) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(dropped.load(Ordering::SeqCst), "the slow call was aborted");
    // No response for 5: the next message is the answer to the next ping.
    let r = c.request(7, "ping", json!({})).await;
    assert_eq!(r["id"], 7);
}

#[tokio::test]
async fn progress_notifications_carry_the_clients_token() {
    let mut c = Client::start(stub().0);
    c.initialize().await;
    c.send(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": { "name": "wait_for_job", "arguments": { "job_id": "fast" }, "_meta": { "progressToken": "tok" } } }))
        .await;
    let first = c.recv().await;
    assert_eq!(first["method"], "notifications/progress", "{first}");
    assert_eq!(first["params"]["progressToken"], "tok");
    assert_eq!(first["params"]["progress"], 50.0);
    assert_eq!(first["params"]["total"], 100.0);
    assert!(first.get("id").is_none());
    let second = c.recv().await;
    assert_eq!(second["id"], 3);
    assert_eq!(second["result"]["structuredContent"]["state"], "running");

    // Without a token there is no notification.
    let r = c
        .request(
            4,
            "tools/call",
            json!({ "name": "wait_for_job", "arguments": { "job_id": "fast" } }),
        )
        .await;
    assert_eq!(r["id"], 4);
}

#[tokio::test]
async fn closing_the_input_lets_running_calls_answer_first() {
    let (c2s_client, c2s_server) = tokio::io::duplex(1 << 16);
    let (s2c_server, s2c_client) = tokio::io::duplex(1 << 16);
    let (backend, _) = stub();
    let server = tokio::spawn(serve(c2s_server, s2c_server, backend));
    let (_r, mut w) = split(c2s_client);
    w.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{}}\n{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"tools/list\"}\n")
        .await
        .unwrap();
    drop(w);
    drop(_r);
    let mut lines = BufReader::new(s2c_client).lines();
    let a = lines.next_line().await.unwrap().unwrap();
    let b = lines.next_line().await.unwrap().unwrap();
    assert!(a.contains("\"id\":1") && b.contains("\"id\":2"), "{a} {b}");
    assert!(
        lines.next_line().await.unwrap().is_none(),
        "server closes its output"
    );
    server.await.unwrap().unwrap();
}
