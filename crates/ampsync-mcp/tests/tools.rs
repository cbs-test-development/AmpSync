//! The tools against the real standalone backend (`ClassicRemote` + `Engine`) and the fake
//! SharePoint from the core tests, plus a full protocol round trip over `tokio::io::duplex`.

#[path = "../../ampsync-core/tests/fake/mod.rs"]
mod fake;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ampsync_core::Error;
use ampsync_core::auth::{MemoryStore, Session, SessionStore, SignIn};
use ampsync_core::engine::Tuning;
use ampsync_core::settings::Settings;
use ampsync_mcp::backend::*;
use ampsync_mcp::server::serve;
use ampsync_mcp::standalone::{Standalone, StandaloneConfig};
use async_trait::async_trait;
use fake::*;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, split};
use url::Url;

const KIB: usize = 1024;

fn data(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| {
            ((i as u32)
                .wrapping_mul(2_654_435_761)
                .wrapping_add(u32::from(seed) * 7919)
                >> 13) as u8
        })
        .collect()
}

fn key(rel: &str) -> String {
    format!("{ROOT}/{rel}")
}

/// Hands out the fresh cookie after a moment, like a user finishing the browser sign-in.
struct FakeSigner {
    fake: Arc<Fake>,
    calls: AtomicUsize,
}

#[async_trait]
impl SignIn for FakeSigner {
    async fn sign_in(&self, _host: &str, _start: &Url) -> Result<Session, Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(50)).await;
        Ok(self.fake.session(COOKIE_FRESH))
    }
}

struct Env {
    fake: Arc<Fake>,
    backend: Standalone,
    store: Arc<MemoryStore>,
    signer: Arc<FakeSigner>,
    root: tempfile::TempDir,
    _data: tempfile::TempDir,
}

impl Env {
    fn dest(&self, name: &str) -> String {
        self.root.path().join(name).to_string_lossy().into_owned()
    }

    fn req(&self, name: &str) -> DownloadRequest {
        DownloadRequest {
            url: FOLDER_LINK.into(),
            dest: self.dest(name),
            include: vec![],
            exclude: vec![],
        }
    }
}

async fn env() -> Env {
    env_with(3, None).await
}

async fn env_with(max_jobs: usize, free: Option<u64>) -> Env {
    let fake = Fake::start().await;
    let root = tempfile::tempdir().unwrap();
    let data_dir = tempfile::tempdir().unwrap();
    let store = Arc::new(MemoryStore::new());
    store.save(&fake.session(COOKIE_OLD)).unwrap();
    let signer = Arc::new(FakeSigner {
        fake: fake.clone(),
        calls: AtomicUsize::new(0),
    });
    let settings = Settings {
        parallel_files: 2,
        auto_tune: false,
        range_size: 256 * 1024,
        large_file_threshold: 256 * 1024,
        max_retries: 3,
        mcp_allowed_roots: vec![root.path().to_path_buf()],
        ..Settings::default()
    };
    let cfg = StandaloneConfig {
        store: store.clone(),
        settings: Arc::new(move || settings.clone()),
        tuning: Tuning {
            data_dir: Some(data_dir.path().to_path_buf()),
            backoff_base: Duration::from_millis(5),
            backoff_max: Duration::from_millis(40),
            progress_interval: Duration::from_millis(20),
            rename_attempts: 3,
            rename_delay: Duration::from_millis(5),
            write_buffer: 64 * 1024,
            ..Tuning::default()
        },
        origin: Some(fake.origin.clone()),
        signer: Some(signer.clone()),
        max_jobs,
        free_space: Arc::new(move |_: &Path| Ok(free.unwrap_or(u64::MAX / 2))),
        recheck_every: Duration::from_millis(100),
        startup_wait: Duration::from_secs(20),
    };
    Env {
        fake,
        backend: Standalone::new(cfg),
        store,
        signer,
        root,
        _data: data_dir,
    }
}

async fn finish(backend: &Standalone, id: &str) -> JobSnapshot {
    let mut snap = backend.job_status(id).await.unwrap();
    for _ in 0..20 {
        snap = backend
            .wait_for_job(id, Duration::from_secs(5), &|_| {})
            .await
            .unwrap();
        if snap.state.is_terminal() {
            break;
        }
    }
    snap
}

async fn until_state(backend: &Standalone, id: &str, want: JobState) -> JobSnapshot {
    for _ in 0..200 {
        let s = backend.job_status(id).await.unwrap();
        if s.state == want {
            return s;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "job never reached {want:?}: {:?}",
        backend.job_status(id).await.unwrap()
    );
}

#[tokio::test]
async fn list_sessions_never_contains_cookies() {
    let e = env().await;
    let list = e.backend.list_sessions().await.unwrap();
    assert_eq!(list.sessions.len(), 1);
    assert_eq!(list.sessions[0].host, "contoso.sharepoint.com");
    assert_eq!(list.sessions[0].method, "pasted");
    let text = serde_json::to_string(&list).unwrap();
    for banned in ["FedAuth", "cookie", "value", "\"old\""] {
        assert!(!text.contains(banned), "{banned} in {text}");
    }
}

#[tokio::test]
async fn list_folder_lists_one_level_totals_everything_and_truncates() {
    let e = env().await;
    e.fake.add_file(&key("a.txt"), data(1, 10));
    e.fake.add_file(&key("sub/b.txt"), data(2, 20));
    e.fake.add_file(&key("sub/deep/c.txt"), data(3, 30));
    for i in 0..12 {
        e.fake.add_file(&key(&format!("many/f{i:02}.bin")), data(4, 5));
    }
    let l = e
        .backend
        .list_folder(ListFolderRequest {
            url: FOLDER_LINK.into(),
            depth: 1,
            max_entries: 500,
        })
        .await
        .unwrap();
    let paths: Vec<_> = l.entries.iter().map(|x| x.path.as_str()).collect();
    assert_eq!(paths, ["a.txt", "many", "sub"]);
    assert_eq!(l.totals.files, 1 + 1 + 1 + 12);
    assert_eq!(l.totals.bytes, 10 + 20 + 30 + 60);
    assert_eq!(l.totals.folders, 3);
    assert!(l.totals_complete && !l.truncated);

    let l = e
        .backend
        .list_folder(ListFolderRequest {
            url: FOLDER_LINK.into(),
            depth: 2,
            max_entries: 5,
        })
        .await
        .unwrap();
    assert_eq!(l.entries.len(), 5);
    assert_eq!(l.returned, 5);
    assert!(l.truncated, "more than 5 entries within depth 2");
    assert_eq!(l.totals.files, 15, "totals still cover everything");
}

#[tokio::test]
async fn plan_download_reports_counts_space_and_writes_nothing() {
    let e = env().await;
    e.fake.add_file(&key("a.txt"), data(1, 100));
    e.fake.add_file(&key("sub/b.txt"), data(2, 200));
    let dest = e.dest("plan");
    let p = e.backend.plan_download(e.req("plan")).await.unwrap();
    assert_eq!((p.files, p.bytes, p.skipped_files), (2, 300, 0));
    assert_eq!(p.bytes_needed, 300);
    assert!(p.fits && p.missing_bytes.is_none());
    assert_eq!(p.margin_bytes, 1 << 30);
    assert_eq!(p.sample_files.len(), 2);
    assert!(
        !Path::new(&dest).exists() || std::fs::read_dir(&dest).unwrap().next().is_none(),
        "planning writes nothing into the destination"
    );
    // A second plan works: the plan released its folder lock.
    e.backend.plan_download(e.req("plan")).await.unwrap();
}

#[tokio::test]
async fn plan_reports_when_it_does_not_fit_and_start_refuses_with_numbers() {
    let e = env_with(3, Some(1 << 29)).await;
    e.fake.add_file(&key("a.bin"), data(1, 4 * KIB));
    let p = e.backend.plan_download(e.req("full")).await.unwrap();
    assert!(!p.fits);
    assert_eq!(p.free_bytes, Some(1 << 29));
    assert_eq!(p.missing_bytes, Some((4 * KIB as u64 + (1 << 30)) - (1 << 29)));
    let err = e.backend.start_download(e.req("full")).await.unwrap_err();
    assert_eq!(err.code, "not_enough_space");
    assert!(
        err.message.contains("MiB") || err.message.contains("GiB"),
        "{}",
        err.message
    );
    assert!(
        e.backend.list_jobs().await.unwrap().jobs.is_empty(),
        "no job is left behind"
    );
}

#[tokio::test]
async fn start_wait_finish_and_the_files_are_on_disk() {
    let e = env().await;
    let big = data(9, 3 * 256 * KIB + 17);
    e.fake.add_file(&key("a.txt"), data(1, 100));
    e.fake.add_file(&key("sub/big.bin"), big.clone());
    let snap = e.backend.start_download(e.req("out")).await.unwrap();
    assert!(snap.job_id.starts_with("job-"));
    assert!(!snap.state.is_terminal() || snap.state == JobState::Finished);
    let done = finish(&e.backend, &snap.job_id).await;
    assert_eq!(done.state, JobState::Finished, "{done:?}");
    let summary = done.summary.unwrap();
    assert_eq!((summary.downloaded, summary.failed), (2, 0));
    assert_eq!(done.files_done, 2);
    assert_eq!(done.bytes_done, done.bytes_total);
    let out = std::path::PathBuf::from(e.dest("out"));
    assert_eq!(std::fs::read(out.join("a.txt")).unwrap(), data(1, 100));
    assert_eq!(std::fs::read(out.join("sub").join("big.bin")).unwrap(), big);
    assert_eq!(e.backend.list_jobs().await.unwrap().running, 0);

    // The same download again: everything is up to date.
    let again = e.backend.start_download(e.req("out")).await.unwrap();
    let again = finish(&e.backend, &again.job_id).await;
    assert_eq!(again.state, JobState::Finished);
    assert_eq!(again.summary.unwrap().downloaded, 0);
}

#[tokio::test]
async fn include_and_exclude_filters_apply() {
    let e = env().await;
    e.fake.add_file(&key("keep.pdf"), data(1, 10));
    e.fake.add_file(&key("skip.txt"), data(2, 10));
    e.fake.add_file(&key("tmp.pdf"), data(3, 10));
    let mut req = e.req("filtered");
    req.include = vec!["*.pdf".into()];
    req.exclude = vec!["tmp*".into()];
    let s = e.backend.start_download(req).await.unwrap();
    let done = finish(&e.backend, &s.job_id).await;
    assert_eq!(done.summary.unwrap().downloaded, 1);
    let out = std::path::PathBuf::from(e.dest("filtered"));
    assert!(out.join("keep.pdf").exists());
    assert!(!out.join("skip.txt").exists() && !out.join("tmp.pdf").exists());
}

#[tokio::test]
async fn destinations_outside_the_allowed_roots_are_rejected() {
    let e = env().await;
    e.fake.add_file(&key("a.txt"), data(1, 10));
    let outside = tempfile::tempdir().unwrap();
    let mut req = e.req("x");
    req.dest = outside.path().to_string_lossy().into_owned();
    for res in [
        e.backend.start_download(req.clone()).await.map(|_| ()),
        e.backend.plan_download(req.clone()).await.map(|_| ()),
    ] {
        let err = res.unwrap_err();
        assert_eq!(err.code, "dest_not_allowed");
        assert!(
            err.message.contains(&*e.root.path().to_string_lossy()),
            "{}",
            err.message
        );
        assert!(err.message.contains("Settings"), "{}", err.message);
    }
    assert!(std::fs::read_dir(outside.path()).unwrap().next().is_none());

    req.dest = e
        .root
        .path()
        .join("..")
        .join("escape")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        e.backend.start_download(req.clone()).await.unwrap_err().code,
        "dest_not_allowed"
    );
    req.dest = "relative/path".into();
    assert_eq!(
        e.backend.start_download(req).await.unwrap_err().code,
        "invalid_dest"
    );
}

#[tokio::test]
async fn not_signed_in_points_at_sign_in() {
    let e = env().await;
    e.store.delete("contoso.sharepoint.com").unwrap();
    let err = e.backend.start_download(e.req("x")).await.unwrap_err();
    assert_eq!(err.code, "not_signed_in");
    assert!(err.message.contains("sign_in"), "{}", err.message);
    let c = e.backend.check_session("contoso.sharepoint.com").await.unwrap();
    assert_eq!(c.status, Health::NotSignedIn);
    assert_eq!(c.sign_in, SignInState::None);
}

#[tokio::test]
async fn an_expired_session_at_the_start_asks_for_sign_in() {
    let e = env().await;
    e.fake.add_file(&key("a.txt"), data(1, 10));
    e.fake.redirect_to_login(true);
    e.fake.reject_all_cookies();
    let err = e.backend.start_download(e.req("x")).await.unwrap_err();
    assert_eq!(err.code, "needs_sign_in");
    assert!(err.message.contains("sign_in"));
    let c = e.backend.check_session(FOLDER_LINK).await.unwrap();
    assert_eq!(c.status, Health::Expired);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_that_expires_mid_job_needs_sign_in_then_resumes_after_it() {
    let e = env().await;
    let big = data(5, 8 * 256 * KIB);
    e.fake.add_file(&key("big.bin"), big.clone());
    e.fake.expire_session_after(2);
    let s = e.backend.start_download(e.req("expiring")).await.unwrap();
    let stuck = until_state(&e.backend, &s.job_id, JobState::NeedsSignIn).await;
    // (With the origin override the engine names the override host; in real use it is the tenant.)
    assert!(stuck.needs_sign_in_host.is_some());
    assert!(stuck.message.contains("sign_in"), "{}", stuck.message);

    let info = e.backend.sign_in(FOLDER_LINK).await.unwrap();
    assert_eq!(info.status, SignInState::WaitingForUser);
    // Another call while waiting does not open a second window.
    let again = e.backend.sign_in(FOLDER_LINK).await.unwrap();
    assert_eq!(again.status, SignInState::WaitingForUser);

    let done = finish(&e.backend, &s.job_id).await;
    assert_eq!(done.state, JobState::Finished, "{done:?}");
    assert_eq!(e.signer.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read(Path::new(&e.dest("expiring")).join("big.bin")).unwrap(),
        big
    );
    let c = e.backend.check_session("contoso.sharepoint.com").await.unwrap();
    assert_eq!(c.sign_in, SignInState::SignedIn);
}

/// A folder big enough, and a link slow enough, that a job is still there when the test acts.
async fn slow_env(max_jobs: usize) -> Env {
    let e = env_with(max_jobs, None).await;
    e.fake.add_file(&key("slow.bin"), data(7, 4 * 1024 * KIB));
    e.fake.bandwidth(Some(256 * KIB as u64), None);
    e
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_jobs_into_one_folder_are_refused_as_busy() {
    let e = slow_env(3).await;
    let a = e.backend.start_download(e.req("same")).await.unwrap();
    e.backend.pause_job(&a.job_id).await.unwrap();

    let err = e.backend.start_download(e.req("same")).await.unwrap_err();
    assert_eq!(err.code, "destination_busy");
    assert!(err.message.contains(&a.job_id), "{}", err.message);
    // The engine's own lock (which also covers other processes) says the same.
    let err = e.backend.plan_download(e.req("same")).await.unwrap_err();
    assert_eq!(err.code, "destination_busy");
    assert!(
        err.message.contains("Another AmpSync download"),
        "{}",
        err.message
    );

    let c = e.backend.cancel_job(&a.job_id).await.unwrap();
    assert_eq!(c.state, JobState::Cancelled);
    // Idempotent.
    assert_eq!(
        e.backend.cancel_job(&a.job_id).await.unwrap().state,
        JobState::Cancelled
    );
    // And the folder is free again (partial files are kept, so a new job resumes).
    for _ in 0..40 {
        if e.backend.plan_download(e.req("same")).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the folder stayed busy after the job was cancelled");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_a_few_jobs_run_at_once_and_pause_resume_work() {
    let e = slow_env(2).await;
    let a = e.backend.start_download(e.req("a")).await.unwrap();
    let b = e.backend.start_download(e.req("b")).await.unwrap();
    let err = e.backend.start_download(e.req("c")).await.unwrap_err();
    assert_eq!(err.code, "too_many_jobs");

    let p = e.backend.pause_job(&a.job_id).await.unwrap();
    assert_eq!(p.state, JobState::Paused, "{p:?}");
    let r = e.backend.resume_job(&a.job_id).await.unwrap();
    assert_eq!(r.state, JobState::Running, "{r:?}");

    let list = e.backend.list_jobs().await.unwrap();
    assert_eq!((list.jobs.len(), list.running, list.max_running), (2, 2, 2));
    assert!(e.backend.job_status("job-999").await.unwrap_err().code == "unknown_job");

    // Waiting with a short timeout returns the running snapshot and reports progress.
    let calls = AtomicUsize::new(0);
    let w = e
        .backend
        .wait_for_job(&b.job_id, Duration::from_millis(400), &|_| {
            calls.fetch_add(1, Ordering::SeqCst);
        })
        .await
        .unwrap();
    assert!(!w.state.is_terminal());
    assert!(calls.load(Ordering::SeqCst) >= 1);
    e.backend.cancel_job(&a.job_id).await.unwrap();
    e.backend.cancel_job(&b.job_id).await.unwrap();
}

// ----- full protocol round trip -----

/// A small JSON Schema check: type, enum, required, properties, items.
fn validate(schema: &Value, v: &Value, at: &str) {
    if let Some(t) = schema.get("type").and_then(Value::as_str) {
        let ok = match t {
            "object" => v.is_object(),
            "array" => v.is_array(),
            "string" => v.is_string(),
            "integer" => v.is_i64() || v.is_u64(),
            "number" => v.is_number(),
            "boolean" => v.is_boolean(),
            _ => true,
        };
        assert!(ok, "{at}: expected {t}, got {v}");
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array) {
        assert!(values.contains(v), "{at}: {v} not in {values:?}");
    }
    if let (Some(obj), Some(props)) = (v.as_object(), schema.get("properties").and_then(Value::as_object)) {
        for req in schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let name = req.as_str().unwrap();
            assert!(obj.contains_key(name), "{at}: missing required `{name}` in {v}");
        }
        for (name, value) in obj {
            if let Some(s) = props.get(name) {
                validate(s, value, &format!("{at}.{name}"));
            }
        }
    }
    if let (Some(items), Some(schema_items)) = (v.as_array(), schema.get("items")) {
        for (i, item) in items.iter().enumerate() {
            validate(schema_items, item, &format!("{at}[{i}]"));
        }
    }
}

struct Rpc {
    w: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    r: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    next: i64,
}

impl Rpc {
    fn start(backend: Standalone) -> Rpc {
        let (c2s_client, c2s_server) = tokio::io::duplex(1 << 22);
        let (s2c_server, s2c_client) = tokio::io::duplex(1 << 22);
        tokio::spawn(async move {
            let _ = serve(c2s_server, s2c_server, Arc::new(backend)).await;
        });
        let (_, w) = split(c2s_client);
        let (r, _) = split(s2c_client);
        Rpc {
            w,
            r: BufReader::new(r).lines(),
            next: 1,
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        self.w.write_all(format!("{msg}\n").as_bytes()).await.unwrap();
        self.w.flush().await.unwrap();
        loop {
            let line = tokio::time::timeout(Duration::from_secs(30), self.r.next_line())
                .await
                .expect("timed out")
                .unwrap()
                .expect("closed");
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == id {
                return v;
            }
        }
    }

    async fn tool(&mut self, name: &str, args: Value) -> Value {
        self.call("tools/call", json!({ "name": name, "arguments": args }))
            .await["result"]
            .clone()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn protocol_round_trip_lists_tools_and_calls_them_with_structured_output() {
    let e = env().await;
    e.fake.add_file(&key("a.txt"), data(1, 100));
    e.fake.add_file(&key("sub/b.txt"), data(2, 200));
    let dest = e.dest("rt");
    let mut c = Rpc::start(e.backend.clone());

    let init = c
        .call(
            "initialize",
            json!({ "protocolVersion": "2025-11-25", "capabilities": {} }),
        )
        .await;
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");

    // tools/list: every tool, with schemas and annotations.
    let list = c.call("tools/list", json!({})).await;
    let tools = list["result"]["tools"].as_array().unwrap();
    let names: Vec<_> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    let expected = [
        "get_config",
        "list_sessions",
        "check_session",
        "list_folder",
        "plan_download",
        "start_download",
        "job_status",
        "wait_for_job",
        "list_jobs",
        "pause_job",
        "resume_job",
        "cancel_job",
        "sign_in",
    ];
    assert_eq!(names, expected);
    let read_only = [
        "get_config",
        "list_sessions",
        "check_session",
        "list_folder",
        "plan_download",
        "job_status",
        "wait_for_job",
        "list_jobs",
    ];
    for t in tools {
        let name = t["name"].as_str().unwrap();
        assert_eq!(t["inputSchema"]["type"], "object", "{name}");
        assert_eq!(t["inputSchema"]["additionalProperties"], false, "{name}");
        assert!(t["inputSchema"]["properties"].is_object(), "{name}");
        assert!(t["inputSchema"]["required"].is_array(), "{name}");
        assert_eq!(t["outputSchema"]["type"], "object", "{name}");
        assert!(!t["description"].as_str().unwrap().is_empty());
        assert!(!t["title"].as_str().unwrap().is_empty());
        let a = &t["annotations"];
        for hint in [
            "readOnlyHint",
            "destructiveHint",
            "idempotentHint",
            "openWorldHint",
        ] {
            assert!(a[hint].is_boolean(), "{name}.{hint}");
        }
        assert_eq!(a["readOnlyHint"], read_only.contains(&name), "{name}");
        assert_eq!(a["destructiveHint"], false, "{name}: nothing is ever deleted");
        for (prop, schema) in t["inputSchema"]["properties"].as_object().unwrap() {
            assert!(
                schema["description"].is_string(),
                "{name}.{prop} has a description"
            );
        }
    }
    let by_name = |n: &str| tools.iter().find(|t| t["name"] == n).unwrap();
    assert_eq!(by_name("cancel_job")["annotations"]["idempotentHint"], true);
    assert_eq!(by_name("get_config")["annotations"]["openWorldHint"], false);
    assert_eq!(by_name("list_folder")["annotations"]["openWorldHint"], true);
    assert!(
        by_name("list_folder")["description"]
            .as_str()
            .unwrap()
            .contains("untrusted")
    );

    // tools/call list_folder: text for the model, structuredContent that fits the schema.
    let res = c.tool("list_folder", json!({ "url": FOLDER_LINK })).await;
    assert_eq!(res["isError"], false, "{res}");
    assert!(res["content"][0]["text"].as_str().unwrap().contains("a.txt"));
    let sc = &res["structuredContent"];
    assert_eq!(sc["entries"].as_array().unwrap().len(), 2);
    assert_eq!(sc["totals"]["files"], 2);
    assert_eq!(sc["truncated"], false);
    validate(&by_name("list_folder")["outputSchema"], sc, "list_folder");

    // The rest of the tools conform to their output schemas too.
    for (name, args) in [
        ("get_config", json!({})),
        ("list_sessions", json!({})),
        ("check_session", json!({ "url_or_host": FOLDER_LINK })),
        ("plan_download", json!({ "url": FOLDER_LINK, "dest": dest })),
        ("start_download", json!({ "url": FOLDER_LINK, "dest": dest })),
    ] {
        let res = c.tool(name, args).await;
        assert_eq!(res["isError"], false, "{name}: {res}");
        validate(&by_name(name)["outputSchema"], &res["structuredContent"], name);
        if name == "start_download" {
            let id = res["structuredContent"]["job_id"].as_str().unwrap().to_string();
            let waited = c
                .tool("wait_for_job", json!({ "job_id": id, "timeout_s": 30 }))
                .await;
            assert_eq!(waited["structuredContent"]["state"], "finished", "{waited}");
            validate(
                &by_name("wait_for_job")["outputSchema"],
                &waited["structuredContent"],
                "wait_for_job",
            );
            let jobs = c.tool("list_jobs", json!({})).await;
            validate(
                &by_name("list_jobs")["outputSchema"],
                &jobs["structuredContent"],
                "list_jobs",
            );
            let st = c.tool("job_status", json!({ "job_id": id })).await;
            validate(
                &by_name("job_status")["outputSchema"],
                &st["structuredContent"],
                "job_status",
            );
        }
    }
    assert_eq!(
        std::fs::read(Path::new(&dest).join("sub").join("b.txt")).unwrap(),
        data(2, 200)
    );

    let cfg = c.tool("get_config", json!({})).await;
    let roots = cfg["structuredContent"]["allowed_roots"].as_array().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(cfg["structuredContent"]["backend"], "standalone");
    assert_eq!(cfg["structuredContent"]["confirm_downloads"], true);
    assert_eq!(cfg["structuredContent"]["allow_anywhere"], false);

    // Sessions over the wire never carry cookies.
    let sessions = c.tool("list_sessions", json!({})).await.to_string();
    assert!(
        !sessions.contains("FedAuth") && !sessions.contains("\"value\""),
        "{sessions}"
    );

    // A refused destination is a tool-level error, not a protocol error.
    let res = c
        .tool(
            "start_download",
            json!({ "url": FOLDER_LINK, "dest": std::env::temp_dir().join("elsewhere") }),
        )
        .await;
    assert_eq!(res["isError"], true);
    assert!(res["content"][0]["text"].as_str().unwrap().contains("allowed"));
}
