//! The MCP bridge in the desktop app (D29): AI assistants started through `ampsync-desktop --mcp`
//! (or `ampsync mcp`) talk to this app over a per-user pipe or socket, so their downloads go
//! through the app's queue and reuse its sign-in.
//!
//! [`start`] listens on the endpoint (the same SID-only ACL and 0600 socket as the browser link,
//! `link_ipc::listen`) and serves each connection with `ampsync_mcp::bridge::serve_connection`,
//! backed by [`AppBackend`]. The bridge listens only while `Settings.mcp_enabled` is on.
//!
//! D31: an AI-started download is checked against the allowed folders, and with
//! `mcp_confirm_downloads` on it waits in the queue as `AwaitingApproval` until the user answers
//! the `ai-approval` prompt (`ai_approval_answer`). This module has no UI; the frontend listens
//! for the event and calls the commands.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use ampsync_core::Error;
use ampsync_core::engine::{Event, Tuning};
use ampsync_core::link;
use ampsync_core::plan::JobSpec;
use ampsync_core::space::{self, DiskWait};
use ampsync_mcp::backend::*;
use ampsync_mcp::jobs::{Job, message_for};
use ampsync_mcp::safety;
use ampsync_mcp::standalone::{Standalone, StandaloneConfig, captured, map_error, method_label};
use async_trait::async_trait;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};

use crate::AppState;
use crate::error::{CmdError, CmdResult};
use crate::queue::{ItemStatus, Origin, QueueItem, QueueItemView};

/// How long `start_download` lists the folder to size it up before it enqueues without an estimate.
const PLAN_WAIT: Duration = Duration::from_secs(40);
/// Most AI-started downloads that may wait for an answer, and that may be unfinished, at once.
const MAX_AWAITING: usize = 5;
const MAX_OPEN_AI_JOBS: usize = 20;
/// Name shown for the asking tool until the MCP process says which assistant it serves.
const AI_CLIENT: &str = "An AI assistant";

/// Set once the bridge listens; job events are only tracked from then on.
static STARTED: AtomicBool = AtomicBool::new(false);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

// ----- state -----

struct Tracked {
    job: Arc<Job>,
    disk: Option<DiskWait>,
}

#[derive(Clone)]
struct SignInEntry {
    state: SignInState,
    error: Option<String>,
}

/// What the bridge keeps besides the queue itself: rolling progress per job (fed by the queue's
/// job events) and the state of AI-started sign-ins.
#[derive(Default)]
pub struct McpState {
    trackers: Mutex<HashMap<u64, Tracked>>,
    sign_ins: Mutex<HashMap<String, SignInEntry>>,
}

/// Called by the queue runner for every engine event of job `id`.
pub fn observe(app: &AppHandle, id: u64, ev: &Event) {
    if !STARTED.load(Ordering::Relaxed) {
        return;
    }
    let state = app.state::<AppState>();
    {
        let mut map = lock(&state.mcp.trackers);
        let t = map.entry(id).or_insert_with(|| {
            let (url, dest, host) = state
                .queue
                .view_of(id)
                .map(|v| (v.spec.source, v.spec.dest, v.host))
                .unwrap_or_default();
            Tracked {
                job: Job::new(id.to_string(), url, dest, host),
                disk: None,
            }
        });
        t.job.apply(ev, &mut t.disk);
    }
    state.queue.notify_changed();
}

// ----- the server -----

/// Tells the listener and every open connection to end (see [`stop`]).
static STOP: Mutex<Option<tokio::sync::watch::Sender<bool>>> = Mutex::new(None);

/// Listen for MCP clients. Does nothing if already listening.
pub fn start(app: &AppHandle) {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let endpoint = match crate::link_ipc::mcp_endpoint() {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!("AI tools bridge is off: cannot name its endpoint: {e}");
            STARTED.store(false, Ordering::SeqCst);
            return;
        }
    };
    let backend: Arc<dyn Backend> = Arc::new(AppBackend::new(app.clone()));
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    *lock(&STOP) = Some(stop_tx);
    let mut listener_stop = stop_rx.clone();
    tauri::async_runtime::spawn(async move {
        let listen = crate::link_ipc::listen("AI tools bridge", endpoint, move |stream| {
            let backend = backend.clone();
            let mut stop = stop_rx.clone();
            tauri::async_runtime::spawn(async move {
                let (rd, wr) = tokio::io::split(stream);
                let serve = ampsync_mcp::bridge::serve_connection(rd, wr, backend, env!("CARGO_PKG_VERSION"));
                tokio::select! {
                    result = serve => {
                        if let Err(e) = result {
                            tracing::debug!("AI tools bridge connection ended: {e}");
                        }
                    }
                    _ = stop.changed() => {}
                }
            });
        });
        tokio::select! {
            () = listen => {}
            _ = listener_stop.changed() => {}
        }
    });
}

/// Stop listening and drop every open connection (the last AI client was disconnected). The next
/// [`start`] opens the endpoint again.
pub fn stop() {
    if let Some(tx) = lock(&STOP).take() {
        let _ = tx.send(true);
    }
    #[cfg(unix)]
    if let Ok(path) = crate::link_ipc::mcp_endpoint() {
        let _ = std::fs::remove_file(path);
    }
    STARTED.store(false, Ordering::SeqCst);
}

/// Start the bridge at launch, only when the user has switched AI tools on.
pub fn spawn_if_enabled(app: &AppHandle) {
    if app.state::<AppState>().settings().mcp_enabled {
        start(app);
    }
}

// ----- the backend -----

pub struct AppBackend {
    app: AppHandle,
    /// Listing and planning reuse the standalone implementation, fed with the app's store and
    /// settings, so the folder checks (D31) are the same everywhere.
    standalone: Arc<Standalone>,
    /// The assistant on this connection (from the bridge's `set_client`).
    client: String,
}

impl AppBackend {
    pub fn new(app: AppHandle) -> Self {
        let state = app.state::<AppState>();
        let settings_app = app.clone();
        let cfg = StandaloneConfig {
            store: state.store.clone(),
            settings: Arc::new(move || settings_app.state::<AppState>().settings()),
            tuning: Tuning::default(),
            origin: None,
            signer: None,
            max_jobs: 1,
            free_space: Arc::new(ampsync_core::free_space),
            recheck_every: space::RECHECK_EVERY,
            startup_wait: Duration::from_secs(20),
        };
        AppBackend {
            standalone: Arc::new(Standalone::new(cfg)),
            client: AI_CLIENT.into(),
            app,
        }
    }

    fn state(&self) -> tauri::State<'_, AppState> {
        self.app.state::<AppState>()
    }

    fn view(&self, job_id: &str) -> ToolResult<QueueItemView> {
        job_id
            .trim()
            .parse::<u64>()
            .ok()
            .and_then(|id| self.state().queue.view_of(id))
            .ok_or_else(|| unknown_job(job_id))
    }

    /// The rolling state of one queue item, in the shape the standalone backend reports.
    fn snapshot(&self, v: &QueueItemView) -> JobSnapshot {
        let state = self.state();
        let tracked = lock(&state.mcp.trackers).get(&v.id).map(|t| t.job.snapshot());
        let mut s = tracked.unwrap_or_else(|| {
            Job::new(
                v.id.to_string(),
                v.spec.source.clone(),
                v.spec.dest.clone(),
                v.host.clone(),
            )
            .snapshot()
        });
        s.job_id = v.id.to_string();
        s.url = v.spec.source.clone();
        s.dest = v.spec.dest.to_string_lossy().into_owned();
        s.state = job_state(v.status);
        // Until the engine reports its plan, the numbers the job was queued with are the best there are.
        if s.files_total == 0 && s.bytes_total == 0 {
            s.files_total = v.est_files;
            s.bytes_total = v.est_bytes;
        }
        if s.state == JobState::NeedsSignIn {
            s.needs_sign_in_host = Some(v.host.clone());
        } else {
            s.needs_sign_in_host = None;
        }
        if s.state != JobState::Running {
            s.rate_bps = 0;
        }
        if let Some(sum) = &v.summary {
            s.files_done = sum.downloaded;
            s.files_skipped = sum.skipped;
            s.files_failed = sum.failed;
            s.bytes_done = sum.bytes;
            s.failures = sum
                .failures
                .iter()
                .rev()
                .take(20)
                .rev()
                .map(|f| FailureInfo {
                    path: f.rel_path.clone(),
                    error: f.error.clone(),
                })
                .collect();
            s.summary = Some(JobSummary {
                downloaded: sum.downloaded,
                skipped: sum.skipped,
                failed: sum.failed,
                bytes: sum.bytes,
                elapsed_ms: sum.elapsed_ms,
            });
        }
        s.error = (s.state == JobState::Failed).then(|| v.error.clone()).flatten();
        s.eta_s = (s.state == JobState::Running && s.rate_bps > 0 && s.bytes_total > s.bytes_done)
            .then(|| (s.bytes_total - s.bytes_done) / s.rate_bps);
        s.message = match v.status {
            ItemStatus::Queued => "Waiting in the AmpSync app's queue (it runs one download at a time). Call wait_for_job to follow it.".into(),
            ItemStatus::Preparing => "Signing in and comparing the folder with the destination.".into(),
            _ => message_for(&s, None),
        };
        s
    }

    /// Wait until `pred` holds for the job or `timeout` passes. `None` when the job is gone.
    async fn until(
        &self,
        id: u64,
        timeout: Duration,
        pred: impl Fn(&JobSnapshot) -> bool,
    ) -> Option<JobSnapshot> {
        let state = self.state();
        let mut rx = state.queue.subscribe_changes();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let snap = self.snapshot(&state.queue.view_of(id)?);
            if pred(&snap) {
                return Some(snap);
            }
            match tokio::time::timeout_at(deadline, rx.changed()).await {
                Ok(Ok(())) => {}
                _ => return state.queue.view_of(id).map(|v| self.snapshot(&v)),
            }
        }
    }
}

fn unknown_job(job_id: &str) -> ToolError {
    ToolError::new(
        "unknown_job",
        format!("No job `{job_id}` in the AmpSync app. list_jobs shows the jobs there are."),
    )
}

fn job_state(s: ItemStatus) -> JobState {
    match s {
        ItemStatus::AwaitingApproval => JobState::PendingApproval,
        ItemStatus::Queued | ItemStatus::Preparing => JobState::Planning,
        ItemStatus::Running => JobState::Running,
        ItemStatus::Paused => JobState::Paused,
        ItemStatus::NeedsSignIn => JobState::NeedsSignIn,
        ItemStatus::NeedsSpace => JobState::DiskFull,
        ItemStatus::Done => JobState::Finished,
        ItemStatus::Failed => JobState::Failed,
        ItemStatus::Cancelled => JobState::Cancelled,
        ItemStatus::Denied => JobState::Denied,
    }
}

fn health_of(label: &str) -> Health {
    match label {
        "active" => Health::Valid,
        "expired" => Health::Expired,
        _ => Health::Unknown,
    }
}

fn folder_title(source: &str, planned: Option<&str>) -> String {
    if let Some(p) = planned.filter(|p| !p.is_empty()) {
        return p.to_string();
    }
    link::parse(source)
        .ok()
        .and_then(|l| match l.kind {
            link::LinkKind::Folder {
                server_relative_path, ..
            } => server_relative_path
                .rsplit('/')
                .find(|s| !s.is_empty())
                .map(str::to_string),
            link::LinkKind::Sharing { .. } => None,
        })
        .unwrap_or_else(|| "SharePoint folder".into())
}

#[async_trait]
impl Backend for AppBackend {
    fn mode(&self) -> &'static str {
        "desktop"
    }

    fn with_client(&self, name: &str) -> Option<Arc<dyn Backend>> {
        let name = name.trim();
        Some(Arc::new(AppBackend {
            app: self.app.clone(),
            standalone: self.standalone.clone(),
            client: if name.is_empty() {
                AI_CLIENT.into()
            } else {
                name.into()
            },
        }))
    }

    async fn get_config(&self) -> ToolResult<ConfigInfo> {
        let s = self.state().settings().sanitized();
        Ok(ConfigInfo {
            backend: "desktop".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            allow_anywhere: s.mcp_allow_anywhere,
            allowed_roots: s.mcp_roots().iter().map(|p| p.to_string_lossy().into_owned()).collect(),
            confirm_downloads: s.mcp_confirm_downloads,
            confirmation_enforced: true,
            max_running_jobs: 1,
            max_list_entries: MAX_LIST_ENTRIES as u32,
            jobs_end_with_process: false,
            note: "Connected to the AmpSync app: downloads join its queue (one runs at a time), show in its window \
                   and keep going if this assistant disconnects. With the ask-before-download setting on, the user \
                   must allow each download in the app first."
                .into(),
        })
    }

    async fn list_sessions(&self) -> ToolResult<SessionList> {
        let state = self.state();
        let mut hosts = state.store.hosts().map_err(|e| map_error(&e, ""))?;
        hosts.sort();
        let mut sessions = Vec::new();
        for h in hosts {
            if let Ok(Some(s)) = state.store.load(&h) {
                sessions.push(SessionInfo {
                    status: health_of(state.status_of(&h)),
                    method: method_label(&s.method).to_string(),
                    signed_in_at: captured(&s),
                    host: h,
                });
            }
        }
        Ok(SessionList { sessions })
    }

    async fn check_session(&self, url_or_host: &str) -> ToolResult<SessionCheck> {
        let state = self.state();
        let (host, url) =
            crate::commands::host_and_url(url_or_host.trim()).map_err(|e| map_error(&e, url_or_host))?;
        let (sign_in, sign_in_error) = lock(&state.mcp.sign_ins)
            .get(&host.to_ascii_lowercase())
            .map(|e| (e.state, e.error.clone()))
            .unwrap_or((SignInState::None, None));
        let session = state.store.load(&host).map_err(|e| map_error(&e, ""))?;
        let Some(session) = session else {
            return Ok(SessionCheck {
                host,
                status: Health::NotSignedIn,
                method: None,
                signed_in_at: None,
                sign_in,
                sign_in_error,
            });
        };
        let status = match crate::signin::validate(&session, &crate::signin::site_url_of(&url)).await {
            crate::signin::Validity::Valid => {
                state.set_status(&self.app, &host, "active");
                Health::Valid
            }
            crate::signin::Validity::Invalid => {
                state.set_status(&self.app, &host, "expired");
                Health::Expired
            }
            crate::signin::Validity::Unknown => Health::Unknown,
        };
        Ok(SessionCheck {
            host,
            status,
            method: Some(method_label(&session.method).to_string()),
            signed_in_at: Some(captured(&session)),
            sign_in,
            sign_in_error,
        })
    }

    async fn list_folder(&self, req: ListFolderRequest) -> ToolResult<FolderListing> {
        self.standalone.list_folder(req).await
    }

    async fn plan_download(&self, req: DownloadRequest) -> ToolResult<PlanInfo> {
        self.standalone.plan_download(req).await
    }

    async fn start_download(&self, req: DownloadRequest) -> ToolResult<JobSnapshot> {
        let state = self.state();
        let settings = state.settings().sanitized();
        // D31: the destination is exactly what the AI named, and must lie under an allowed folder.
        let dest = safety::check_dest(&req.dest, &settings.mcp_roots(), settings.mcp_allow_anywhere)?;
        let parsed = link::parse(&req.url).map_err(|e| map_error(&e, &req.url))?;
        if let Some(other) = state.queue.job_using(&dest) {
            return Err(ToolError::new(
                "destination_busy",
                format!(
                    "Job {other} in the AmpSync app already uses `{}`. Wait for it, or cancel it, before starting another into the same folder.",
                    dest.display()
                ),
            ));
        }
        let (open, waiting) = state.queue.ai_counts();
        if waiting >= MAX_AWAITING || open >= MAX_OPEN_AI_JOBS {
            return Err(ToolError::new(
                "too_many_jobs",
                format!(
                    "{open} AI-started downloads are already open ({waiting} waiting for the user's approval). Wait for the user to answer, or for some to finish, before starting more."
                ),
            ));
        }
        // Size the download up (also checks the sign-in and the space), but not for ever: a huge
        // folder is queued without an estimate.
        let plan = match tokio::time::timeout(PLAN_WAIT, self.standalone.plan_download(req.clone())).await {
            Ok(Ok(p)) => Some(p),
            Ok(Err(e)) => return Err(e),
            Err(_) => None,
        };
        if let Some(p) = &plan
            && !p.fits
        {
            return Err(ToolError::new(
                "not_enough_space",
                format!(
                    "Not enough free space for `{}`: the download needs {} and AmpSync keeps {} free on top, but only {} is free; {} more must be freed. Free some space or choose another folder.",
                    dest.display(),
                    human_bytes(p.bytes_needed),
                    human_bytes(p.margin_bytes),
                    human_bytes(p.free_bytes.unwrap_or(0)),
                    human_bytes(p.missing_bytes.unwrap_or(0))
                ),
            ));
        }
        let (est_files, est_bytes) = plan.as_ref().map_or((0, 0), |p| (p.files, p.bytes));
        let title = folder_title(&req.url, plan.as_ref().map(|p| p.folder.as_str()));
        // `prune` and `redownload` are never exposed (D28): the defaults stay.
        let mut spec = JobSpec::new(req.url.clone(), dest.clone());
        spec.include = req.include;
        spec.exclude = req.exclude;
        let item = QueueItem {
            id: 0,
            path_label: format!("{} -> {}", title, dest.display()),
            title,
            host: parsed.host,
            spec,
            est_files,
            est_bytes,
            status: ItemStatus::Queued,
            error: None,
            summary: None,
            origin: Origin::Ai {
                client: self.client.clone(),
            },
        };
        // Nothing to download (all up to date) needs no approval: nothing will be written.
        let needs_approval = settings.mcp_confirm_downloads && !plan.as_ref().is_some_and(|p| p.files == 0);
        let id = state.queue.add_as(&self.app, item, needs_approval);
        if needs_approval {
            raise_approval(&self.app, id);
        }
        let view = state
            .queue
            .view_of(id)
            .ok_or_else(|| unknown_job(&id.to_string()))?;
        Ok(self.snapshot(&view))
    }

    async fn job_status(&self, job_id: &str) -> ToolResult<JobSnapshot> {
        Ok(self.snapshot(&self.view(job_id)?))
    }

    async fn wait_for_job(
        &self,
        job_id: &str,
        timeout: Duration,
        on_progress: ProgressFn<'_>,
    ) -> ToolResult<JobSnapshot> {
        let id = self.view(job_id)?.id;
        let state = self.state();
        let mut rx = state.queue.subscribe_changes();
        let deadline = tokio::time::Instant::now() + timeout;
        let every = Duration::from_secs(1);
        let mut last_sent: Option<u64> = None;
        let mut last_at: Option<tokio::time::Instant> = None;
        loop {
            let Some(view) = state.queue.view_of(id) else {
                return Err(unknown_job(job_id));
            };
            let snap = self.snapshot(&view);
            let now = tokio::time::Instant::now();
            if snap.state.is_terminal() || now >= deadline {
                return Ok(snap);
            }
            // At most one update a second, and `progress` must only ever grow.
            if last_at.is_none_or(|t| now.duration_since(t) >= every)
                && last_sent.is_none_or(|l| snap.bytes_done > l)
            {
                on_progress(&snap);
                last_sent = Some(snap.bytes_done);
                last_at = Some(now);
            }
            let wake = last_at.map_or(deadline, |t| (t + every).min(deadline));
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return Ok(snap);
                    }
                }
                () = tokio::time::sleep_until(wake) => {}
            }
        }
    }

    async fn list_jobs(&self) -> ToolResult<JobList> {
        let state = self.state();
        let views = state.queue.snapshot();
        // Forget progress of jobs the queue has dropped.
        lock(&state.mcp.trackers).retain(|id, _| views.iter().any(|v| v.id == *id));
        let jobs: Vec<JobSnapshot> = views.iter().map(|v| self.snapshot(v)).collect();
        Ok(JobList {
            running: jobs.iter().filter(|s| !s.state.is_terminal()).count() as u32,
            max_running: 1,
            jobs,
        })
    }

    async fn pause_job(&self, job_id: &str) -> ToolResult<JobSnapshot> {
        let view = self.view(job_id)?;
        let before = self.snapshot(&view);
        if before.state.is_terminal() {
            return Ok(before);
        }
        self.state().queue.pause(&self.app, view.id);
        Ok(self
            .until(view.id, Duration::from_secs(1), |s| s.state != before.state)
            .await
            .unwrap_or(before))
    }

    async fn resume_job(&self, job_id: &str) -> ToolResult<JobSnapshot> {
        let view = self.view(job_id)?;
        let before = self.snapshot(&view);
        if before.state.is_terminal() {
            return Ok(before);
        }
        self.state().queue.resume(&self.app, view.id);
        Ok(self
            .until(view.id, Duration::from_secs(1), |s| s.state != before.state)
            .await
            .unwrap_or(before))
    }

    async fn cancel_job(&self, job_id: &str) -> ToolResult<JobSnapshot> {
        let view = self.view(job_id)?;
        let before = self.snapshot(&view);
        if before.state.is_terminal() {
            return Ok(before);
        }
        self.state().queue.cancel(&self.app, view.id);
        match self
            .until(view.id, Duration::from_secs(3), |s| s.state.is_terminal())
            .await
        {
            Some(s) => Ok(s),
            // A job that had not started is removed from the queue outright.
            None => {
                let mut s = before;
                s.state = JobState::Cancelled;
                s.message = message_for(&s, None);
                Ok(s)
            }
        }
    }

    async fn sign_in(&self, url: &str) -> ToolResult<SignInInfo> {
        let state = self.state();
        let (host, start_url) = crate::commands::host_and_url(url.trim()).map_err(|e| map_error(&e, url))?;
        let key = host.to_ascii_lowercase();
        let waiting = |host: &str| SignInInfo {
            host: host.to_string(),
            status: SignInState::WaitingForUser,
            message: format!(
                "AmpSync is signing in to {host}. If the browser link is set up this usually finishes by itself in a few \
                 seconds; otherwise the AmpSync window asks the user to sign in (password and MFA). Call check_session \
                 until sign_in is signed_in; a download waiting for the sign-in resumes by itself."
            ),
        };
        if state.signin.is_window_open() {
            state.signin.focus(&self.app);
            return Ok(waiting(&host));
        }
        {
            let mut map = lock(&state.mcp.sign_ins);
            if map
                .get(&key)
                .is_some_and(|e| e.state == SignInState::WaitingForUser)
            {
                return Ok(waiting(&host));
            }
            map.insert(
                key.clone(),
                SignInEntry {
                    state: SignInState::WaitingForUser,
                    error: None,
                },
            );
        }
        let app = self.app.clone();
        let task_host = host.clone();
        tauri::async_runtime::spawn(async move {
            let state = app.state::<AppState>();
            // The same path as the Sign-ins view's "auto": the browser link first when it is
            // linked, else the chooser (which raises the window).
            let entry = match state
                .signin
                .obtain(&app, &task_host, &start_url, true, true)
                .await
            {
                Ok(session) => {
                    state.set_status(&app, &session.host, "active");
                    state.queue.deliver_session(&session);
                    SignInEntry {
                        state: SignInState::SignedIn,
                        error: None,
                    }
                }
                Err(Error::Cancelled | Error::AuthExpired { .. }) => SignInEntry {
                    state: SignInState::Failed,
                    error: Some("The sign-in was cancelled or not completed.".into()),
                },
                Err(e) => SignInEntry {
                    state: SignInState::Failed,
                    error: Some(format!("Could not sign in: {}", map_error(&e, "").message)),
                },
            };
            lock(&state.mcp.sign_ins).insert(task_host.to_ascii_lowercase(), entry);
        });
        Ok(waiting(&host))
    }
}

// ----- approval (D31) -----

/// What the approval prompt shows.
#[derive(Debug, Clone, Serialize)]
pub struct ApprovalRequest {
    pub id: u64,
    pub title: String,
    pub host: String,
    pub source: String,
    pub dest: PathBuf,
    pub est_files: u64,
    pub est_bytes: u64,
    /// Free space on the destination drive, when it could be read.
    pub free_bytes: Option<u64>,
    /// The asking tool.
    pub client: String,
}

fn approval_of(v: &QueueItemView) -> ApprovalRequest {
    ApprovalRequest {
        id: v.id,
        title: v.title.clone(),
        host: v.host.clone(),
        source: v.spec.source.clone(),
        dest: v.spec.dest.clone(),
        est_files: v.est_files,
        est_bytes: v.est_bytes,
        free_bytes: ampsync_core::free_space(&v.spec.dest).ok(),
        client: match &v.origin {
            Origin::Ai { client } => client.clone(),
            Origin::User => String::new(),
        },
    }
}

/// Tell the frontend a download waits for an answer, and bring the window forward.
fn raise_approval(app: &AppHandle, id: u64) {
    let state = app.state::<AppState>();
    if let Some(v) = state.queue.view_of(id) {
        crate::tray::show_main(app);
        let _ = app.emit("ai-approval", approval_of(&v));
    }
}

/// Downloads an AI tool started that wait for the user's answer (the frontend asks after a reload).
#[tauri::command(rename_all = "snake_case")]
pub fn ai_approval_pending(state: State<'_, AppState>) -> Vec<ApprovalRequest> {
    state
        .queue
        .awaiting_approval()
        .iter()
        .filter(|v| matches!(v.origin, Origin::Ai { .. }))
        .map(approval_of)
        .collect()
}

/// Answer an approval prompt: `allow`, `always` (allow, and stop asking) or `deny`.
#[tauri::command(rename_all = "snake_case")]
pub fn ai_approval_answer(
    app: AppHandle,
    state: State<'_, AppState>,
    id: u64,
    decision: String,
) -> CmdResult<()> {
    let moved = match decision.as_str() {
        "allow" => state.queue.approve(&app, id),
        "always" => {
            let moved = state.queue.approve(&app, id);
            if moved {
                let mut s = state.settings();
                s.mcp_confirm_downloads = false;
                s.save()?;
                *state.settings.write().unwrap_or_else(|p| p.into_inner()) = s;
            }
            moved
        }
        "deny" => state.queue.deny(&app, id),
        _ => return Err(CmdError::new("error", "Unknown answer.")),
    };
    if moved {
        Ok(())
    } else {
        Err(CmdError::new(
            "error",
            "That download is no longer waiting for an answer.",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_statuses_map_to_the_shared_job_states() {
        use ItemStatus::*;
        let table = [
            (AwaitingApproval, JobState::PendingApproval),
            (Queued, JobState::Planning),
            (Preparing, JobState::Planning),
            (Running, JobState::Running),
            (Paused, JobState::Paused),
            (NeedsSignIn, JobState::NeedsSignIn),
            (NeedsSpace, JobState::DiskFull),
            (Done, JobState::Finished),
            (Failed, JobState::Failed),
            (Cancelled, JobState::Cancelled),
            (Denied, JobState::Denied),
        ];
        for (item, job) in table {
            assert_eq!(job_state(item), job, "{item:?}");
        }
        // Only the states that end a job are terminal for `wait_for_job`.
        assert!(job_state(Denied).is_terminal());
        assert!(!job_state(AwaitingApproval).is_terminal());
    }

    #[test]
    fn titles_come_from_the_plan_else_the_link() {
        assert_eq!(folder_title("x", Some("Reports")), "Reports");
        assert_eq!(
            folder_title(
                "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Projects/Q3",
                None
            ),
            "Q3"
        );
        assert_eq!(folder_title("not a link", None), "SharePoint folder");
    }

    #[test]
    fn session_labels_map_to_health() {
        assert_eq!(health_of("active"), Health::Valid);
        assert_eq!(health_of("expired"), Health::Expired);
        assert_eq!(health_of("checking"), Health::Unknown);
    }
}
