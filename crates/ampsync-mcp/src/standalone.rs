//! The standalone backend: AmpSync's engine runs inside the MCP process (D28). Sessions come from
//! the same store as `ampsync login`, settings from `settings.toml`, and jobs live as long as the
//! process (D7 lets the next run resume them).

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use ampsync_core::Error;
use ampsync_core::SessionStatus;
use ampsync_core::auth::probe_url::{host_root, site_url_for};
use ampsync_core::auth::{self, BrowserKind, BrowserSignIn, Session, SessionStore, SignIn, SignInMethod};
use ampsync_core::engine::{Engine, Event, Tuning};
use ampsync_core::link::{self, LinkKind, ParsedLink};
use ampsync_core::plan::{JobSpec, PlannedAction};
use ampsync_core::remote::{ClassicRemote, Remote, RemoteEntry};
use ampsync_core::settings::Settings;
use ampsync_core::space::{self, DiskWait};
use async_trait::async_trait;
use futures::StreamExt;
use time::format_description::well_known::Rfc3339;
use tokio::sync::broadcast::error::RecvError;
use url::Url;

use crate::backend::*;
use crate::jobs::Job;
use crate::safety;

/// Jobs that may run at once in one process (D28).
pub const MAX_RUNNING_JOBS: usize = 3;
/// Finished jobs kept for `list_jobs` and `job_status`.
const KEEP_JOBS: usize = 50;
/// Sample files in a plan.
const SAMPLE_FILES: usize = 20;
/// A listing stops scanning for totals after this many entries or this long.
const SCAN_ENTRIES: u64 = 250_000;
const SCAN_TIME: Duration = Duration::from_secs(50);

type FreeSpaceFn = dyn Fn(&Path) -> io::Result<u64> + Send + Sync;
type SettingsFn = dyn Fn() -> Settings + Send + Sync;

/// Everything the standalone backend needs from outside. [`StandaloneConfig::production`] fills it
/// from the environment; tests inject their own.
pub struct StandaloneConfig {
    pub store: Arc<dyn SessionStore>,
    /// Read at every call, so changes made in AmpSync Settings apply without a restart.
    pub settings: Arc<SettingsFn>,
    pub tuning: Tuning,
    /// Send every SharePoint request here instead of the tenant (tests, debugging proxies).
    pub origin: Option<Url>,
    /// Interactive sign-in. `None` tries Edge, then Chrome.
    pub signer: Option<Arc<dyn SignIn>>,
    pub max_jobs: usize,
    pub free_space: Arc<FreeSpaceFn>,
    /// How often a job waiting on a full disk looks at the free space.
    pub recheck_every: Duration,
    /// How long `start_download` waits for the listing before it returns `planning`.
    pub startup_wait: Duration,
}

impl StandaloneConfig {
    /// The real session store (keychain, or files with `AMPSYNC_SESSION_STORE=file`) and the
    /// user's `settings.toml`.
    pub fn production() -> Result<Self, Error> {
        if let Err(m) = auth::StoreKind::from_env() {
            return Err(Error::State(m));
        }
        let store: Arc<dyn SessionStore> = Arc::from(auth::default_store()?);
        Ok(StandaloneConfig {
            store,
            settings: Arc::new(|| match Settings::load() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("ampsync mcp: {e}; using default settings.");
                    Settings::default()
                }
            }),
            tuning: Tuning::default(),
            origin: None,
            signer: None,
            max_jobs: MAX_RUNNING_JOBS,
            free_space: Arc::new(ampsync_core::free_space),
            recheck_every: space::RECHECK_EVERY,
            startup_wait: Duration::from_secs(20),
        })
    }
}

#[derive(Debug, Clone)]
struct SignInEntry {
    state: SignInState,
    error: Option<String>,
}

struct Inner {
    cfg: StandaloneConfig,
    jobs: Mutex<Vec<Arc<Job>>>,
    next_id: AtomicU64,
    sign_ins: Mutex<HashMap<String, SignInEntry>>,
}

#[derive(Clone)]
pub struct Standalone {
    inner: Arc<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Standalone {
    pub fn new(cfg: StandaloneConfig) -> Self {
        Standalone {
            inner: Arc::new(Inner {
                cfg,
                jobs: Mutex::default(),
                next_id: AtomicU64::new(1),
                sign_ins: Mutex::default(),
            }),
        }
    }

    pub fn from_environment() -> Result<Self, Error> {
        Ok(Self::new(StandaloneConfig::production()?))
    }
}

// ----- errors -----

/// Map an engine error to what the AI should read and do.
pub fn map_error(e: &Error, url: &str) -> ToolError {
    match e {
        Error::AuthExpired { host } => ToolError::new(
            "needs_sign_in",
            format!(
                "The sign-in for {host} has expired, or SharePoint refused it. Call sign_in with a link on {host}, \
                 ask the user to finish signing in in the browser window, then try again."
            ),
        ),
        Error::InvalidLink(m) => ToolError::new(
            "invalid_link",
            format!("`{url}` is not a usable SharePoint folder link: {m}"),
        ),
        Error::NotFound(m) => ToolError::new(
            "not_found",
            format!("Not found: {m}. Check the link, and that the user has access to the folder."),
        ),
        Error::DestinationBusy { path } => ToolError::new(
            "destination_busy",
            format!(
                "Another AmpSync download is already using `{}`. Wait for it to finish or cancel it \
                 (list_jobs shows this session's jobs; it may also be running in the AmpSync app or another process).",
                path.display()
            ),
        ),
        Error::Throttled { retry_after } => ToolError::new(
            "throttled",
            format!(
                "SharePoint is throttling requests; try again in about {} s.",
                retry_after.as_secs().max(1)
            ),
        ),
        Error::Http { status, context } => ToolError::new(
            "remote_error",
            format!(
                "SharePoint answered HTTP {status} ({context}). A 403 or 404 usually means the user has no access to this folder."
            ),
        ),
        Error::Network(m) => ToolError::new("network_error", format!("Network error: {m}. Try again.")),
        Error::Integrity { .. } | Error::RemoteChanged { .. } => {
            ToolError::new("remote_error", e.to_string())
        }
        Error::Io { .. } if e.is_disk_full() => ToolError::new("disk_full", format!("The disk is full: {e}")),
        Error::Io { .. } => ToolError::new("local_io_error", e.to_string()),
        Error::State(m) if m.starts_with("invalid pattern") || m.starts_with("invalid patterns") => {
            ToolError::new("invalid_pattern", format!("Bad include/exclude pattern: {m}"))
        }
        Error::State(m) if m.starts_with("keychain:") => ToolError::new(
            "session_store",
            format!(
                "The sign-in store is not available: {m}. On a headless machine or in a container, set \
                 AMPSYNC_SESSION_STORE=file for the AmpSync process."
            ),
        ),
        Error::State(m) => ToolError::new("internal_error", format!("Internal error: {m}")),
        Error::Cancelled => ToolError::new("cancelled", "The operation was cancelled."),
    }
}

fn space_error(n: &space::NotEnoughSpace, dest: &Path) -> ToolError {
    ToolError::new(
        "not_enough_space",
        format!(
            "Not enough free space for `{}`: the download needs {} and AmpSync keeps {} free on top, but only {} is free; \
             {} more must be freed. Free some space or choose another folder.",
            dest.display(),
            human_bytes(n.needed),
            human_bytes(space::MARGIN),
            human_bytes(n.free),
            human_bytes(n.missing)
        ),
    )
}

// ----- where a call is aimed -----

struct Target {
    host: String,
    /// `None` when only a host name was given.
    link: Option<ParsedLink>,
    start_url: Url,
}

fn start_url(link: &ParsedLink) -> Url {
    match &link.kind {
        LinkKind::Sharing { url } => url.clone(),
        LinkKind::Folder { site_url, .. } => site_url.clone(),
    }
}

/// A SharePoint link, or a bare host name when `allow_host` is set.
fn parse_target(input: &str, allow_host: bool) -> ToolResult<Target> {
    let t = input.trim();
    if allow_host && !t.is_empty() && !t.contains(['/', ':', '?']) {
        let host = t.to_ascii_lowercase();
        if link::is_sharepoint_host(&host)
            && let Ok(url) = Url::parse(&format!("https://{host}/"))
        {
            return Ok(Target {
                host,
                link: None,
                start_url: url,
            });
        }
    }
    match link::parse(t) {
        Ok(l) => Ok(Target {
            host: l.host.clone(),
            start_url: start_url(&l),
            link: Some(l),
        }),
        Err(e) => Err(map_error(&e, t)),
    }
}

pub fn method_label(m: &SignInMethod) -> &'static str {
    match m {
        SignInMethod::Webview => "webview",
        SignInMethod::Browser { kind } | SignInMethod::BrowserLink { kind } => {
            let browser = match kind {
                BrowserKind::Edge => "edge",
                BrowserKind::Chrome => "chrome",
            };
            if matches!(m, SignInMethod::Browser { .. }) {
                browser
            } else if browser == "edge" {
                "browser_link_edge"
            } else {
                "browser_link_chrome"
            }
        }
        SignInMethod::Pasted => "pasted",
    }
}

pub fn captured(s: &Session) -> String {
    s.captured_at.format(&Rfc3339).unwrap_or_default()
}

pub fn health(s: SessionStatus) -> Health {
    match s {
        SessionStatus::Valid => Health::Valid,
        SessionStatus::Expired => Health::Expired,
        SessionStatus::Unknown => Health::Unknown,
    }
}

/// Edge, then Chrome, each with its own throwaway profile (D3, D16).
struct BrowserSigner;

#[async_trait]
impl SignIn for BrowserSigner {
    async fn sign_in(&self, host: &str, start_url: &Url) -> Result<Session, Error> {
        let mut last = None;
        for kind in [BrowserKind::Edge, BrowserKind::Chrome] {
            match (BrowserSignIn { kind }).sign_in(host, start_url).await {
                Ok(s) => return Ok(s),
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap_or(Error::Cancelled))
    }
}

impl Inner {
    fn settings(&self) -> Settings {
        (self.cfg.settings)().sanitized()
    }

    fn remote(&self, session: &Session) -> Arc<ClassicRemote> {
        Arc::new(match &self.cfg.origin {
            Some(o) => ClassicRemote::with_origin(session, o.clone()),
            None => ClassicRemote::new(session),
        })
    }

    fn engine(&self, session: &Session, settings: Settings) -> Engine<ClassicRemote> {
        Engine::with_tuning(self.remote(session), settings, self.cfg.tuning.clone())
    }

    fn load_session(&self, host: &str) -> ToolResult<Session> {
        match self.cfg.store.load(host) {
            Ok(Some(s)) => Ok(s),
            Ok(None) => Err(ToolError::new(
                "not_signed_in",
                format!(
                    "Not signed in to {host}. Call sign_in with a link on {host}, ask the user to finish signing in \
                     in the browser window, then try again."
                ),
            )),
            Err(e) => Err(map_error(&e, "")),
        }
    }

    fn find(&self, job_id: &str) -> ToolResult<Arc<Job>> {
        lock(&self.jobs)
            .iter()
            .find(|j| j.id() == job_id)
            .cloned()
            .ok_or_else(|| {
                ToolError::new(
                    "unknown_job",
                    format!("No job `{job_id}` in this session. list_jobs shows the jobs there are; jobs end with the AmpSync MCP process."),
                )
            })
    }

    /// Where to ask whether `session` still works.
    async fn probe(&self, session: &Session, link: Option<&ParsedLink>) -> SessionStatus {
        match &self.cfg.origin {
            // Test or proxy mode: go through the same origin override as every other request.
            Some(_) => {
                let remote = self.remote(session);
                match link {
                    Some(l) => match remote.resolve(l).await {
                        Ok(_) => remote.probe().await,
                        Err(Error::AuthExpired { .. }) => SessionStatus::Expired,
                        Err(_) => SessionStatus::Unknown,
                    },
                    None => SessionStatus::Unknown,
                }
            }
            None => {
                let site = match link {
                    Some(l) => site_url_for(l),
                    None => host_root(&session.host),
                };
                ampsync_core::check_session(session, &site).await
            }
        }
    }

    /// Everything a download or plan needs, with the destination checked (D31).
    fn prepare(&self, req: &DownloadRequest) -> ToolResult<Prepared> {
        let target = parse_target(&req.url, false)?;
        let settings = self.settings();
        let dest = safety::check_dest(&req.dest, &settings.mcp_roots(), settings.mcp_allow_anywhere)?;
        let session = self.load_session(&target.host)?;
        let mut spec = JobSpec::new(req.url.clone(), dest.clone());
        spec.include = req.include.clone();
        spec.exclude = req.exclude.clone();
        // `prune` and `redownload` are never exposed (D28): the defaults stay.
        let engine = self.engine(&session, settings);
        Ok(Prepared {
            engine,
            spec,
            dest,
            host: target.host,
        })
    }

    /// Resume the jobs that stopped for want of a sign-in on `session`'s host.
    fn resume_after_sign_in(&self, session: &Session) {
        let jobs = lock(&self.jobs).clone();
        for job in jobs {
            if job.host.eq_ignore_ascii_case(&session.host)
                && job.state() == JobState::NeedsSignIn
                && let Some(h) = job.handle()
            {
                h.replace_session(session.clone());
                job.sign_in_done();
            }
        }
    }
}

struct Prepared {
    engine: Engine<ClassicRemote>,
    spec: JobSpec,
    dest: PathBuf,
    host: String,
}

/// Wait until `pred` holds for the job's snapshot or `timeout` passes; returns the last snapshot.
async fn until(job: &Job, timeout: Duration, pred: impl Fn(&JobSnapshot) -> bool) -> JobSnapshot {
    let mut rx = job.subscribe();
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let snap = job.snapshot();
        if pred(&snap) {
            return snap;
        }
        match tokio::time::timeout_at(deadline, rx.changed()).await {
            Ok(Ok(())) => {}
            _ => return job.snapshot(),
        }
    }
}

/// Plan, check space, start the engine and follow its events until the job ends.
async fn run_job(inner: Arc<Inner>, job: Arc<Job>, engine: Engine<ClassicRemote>, spec: JobSpec) {
    let planned = tokio::select! {
        r = engine.plan(&spec) => r,
        () = job.cancel_notify.notified() => {
            job.mark_cancelled();
            return;
        }
    };
    let plan = match planned {
        Ok(p) => p,
        Err(e) => {
            job.fail(map_error(&e, &spec.source));
            return;
        }
    };
    if job.cancel_requested() {
        job.mark_cancelled();
        return;
    }
    let free = if plan.bytes_needed > 0 {
        (inner.cfg.free_space)(&spec.dest)
    } else {
        Ok(0)
    };
    if let Err(n) = space::check_before_start(plan.bytes_needed, &free, false) {
        job.fail(space_error(&n, &spec.dest));
        return;
    }
    if plan.totals.files == 0 {
        job.finish_up_to_date(plan.totals.skipped);
        return;
    }
    let (files, bytes, skipped) = (plan.totals.files, plan.totals.bytes, plan.totals.skipped);
    let dest = spec.dest.clone();
    let handle = Arc::new(engine.start(spec, plan));
    let mut events = handle.events();
    // Handle first, state second: whoever sees `running` can already pause or cancel.
    job.set_handle(handle.clone());
    job.set_running(files, bytes, skipped);
    if job.cancel_requested() {
        handle.cancel();
    }

    // A full disk pauses the job; look at the free space now and then and resume when there is
    // room (the same policy as the CLI, `space::DiskWait`).
    let mut disk: Option<DiskWait> = None;
    let mut next_check = tokio::time::Instant::now() + inner.cfg.recheck_every;
    loop {
        tokio::select! {
            received = events.recv() => match received {
                Ok(event) => {
                    let full = matches!(event, Event::DiskFull { .. });
                    if job.apply(&event, &mut disk) {
                        break;
                    }
                    if full {
                        next_check = tokio::time::Instant::now() + inner.cfg.recheck_every;
                    }
                }
                // Progress is cumulative; only per-file counters can fall short until the summary.
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => {
                    if !job.is_terminal() {
                        job.fail(ToolError::new("job_failed", "The transfer stopped unexpectedly."));
                    }
                    break;
                }
            },
            () = tokio::time::sleep_until(next_check), if disk.is_some() => {
                next_check = tokio::time::Instant::now() + inner.cfg.recheck_every;
                if let Some(wait) = disk
                    && let Ok(free) = (inner.cfg.free_space)(&dest)
                    && wait.ready(free)
                {
                    handle.resume();
                }
            }
        }
    }
}

#[async_trait]
impl Backend for Standalone {
    fn mode(&self) -> &'static str {
        "standalone"
    }

    async fn get_config(&self) -> ToolResult<ConfigInfo> {
        let s = self.inner.settings();
        Ok(ConfigInfo {
            backend: "standalone".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            allowed_roots: s.mcp_roots().iter().map(|p| p.to_string_lossy().into_owned()).collect(),
            allow_anywhere: s.mcp_allow_anywhere,
            confirm_downloads: s.mcp_confirm_downloads,
            confirmation_enforced: false,
            max_running_jobs: u32::try_from(self.inner.cfg.max_jobs).unwrap_or(u32::MAX),
            max_list_entries: MAX_LIST_ENTRIES as u32,
            jobs_end_with_process: true,
            note: "Running without the AmpSync app: downloads run inside this process and stop when it ends; \
                   starting the same download again resumes. The app's ask-before-download prompt only applies \
                   when the app is running."
                .into(),
        })
    }

    async fn list_sessions(&self) -> ToolResult<SessionList> {
        let store = &self.inner.cfg.store;
        let mut hosts = store.hosts().map_err(|e| map_error(&e, ""))?;
        hosts.sort();
        let mut sessions = Vec::new();
        for h in &hosts {
            if let Ok(Some(s)) = store.load(h) {
                sessions.push(s);
            }
        }
        let statuses = futures::future::join_all(sessions.iter().map(|s| self.inner.probe(s, None))).await;
        Ok(SessionList {
            sessions: sessions
                .iter()
                .zip(statuses)
                .map(|(s, st)| SessionInfo {
                    host: s.host.clone(),
                    method: method_label(&s.method).to_string(),
                    signed_in_at: captured(s),
                    status: health(st),
                })
                .collect(),
        })
    }

    async fn check_session(&self, url_or_host: &str) -> ToolResult<SessionCheck> {
        let inner = &self.inner;
        let target = parse_target(url_or_host, true)?;
        let (sign_in, sign_in_error) = lock(&inner.sign_ins)
            .get(&target.host.to_ascii_lowercase())
            .map(|e| (e.state, e.error.clone()))
            .unwrap_or((SignInState::None, None));
        let session = match inner.cfg.store.load(&target.host) {
            Ok(s) => s,
            Err(e) => return Err(map_error(&e, "")),
        };
        let Some(session) = session else {
            return Ok(SessionCheck {
                host: target.host,
                status: Health::NotSignedIn,
                method: None,
                signed_in_at: None,
                sign_in,
                sign_in_error,
            });
        };
        let status = inner.probe(&session, target.link.as_ref()).await;
        Ok(SessionCheck {
            host: target.host,
            status: health(status),
            method: Some(method_label(&session.method).to_string()),
            signed_in_at: Some(captured(&session)),
            sign_in,
            sign_in_error,
        })
    }

    async fn list_folder(&self, req: ListFolderRequest) -> ToolResult<FolderListing> {
        let inner = &self.inner;
        let target = parse_target(&req.url, false)?;
        let link = target.link.expect("a link was required");
        let session = inner.load_session(&target.host)?;
        let remote = inner.remote(&session);
        let fail = |e: Error| map_error(&e, &req.url);
        let root = remote.resolve(&link).await.map_err(fail)?;

        let depth = req.depth.max(1) as usize;
        let max = req.max_entries.clamp(1, MAX_LIST_ENTRIES);
        let mut entries: Vec<FolderEntry> = Vec::new();
        let mut totals = FolderTotals::default();
        let mut truncated = false;
        let mut complete = true;
        let mut seen = 0u64;
        let started = Instant::now();
        let mut stream = remote.walk(&root);
        while let Some(entry) = stream.next().await {
            let (path, kind, size) = match entry.map_err(fail)? {
                RemoteEntry::File(f) => {
                    totals.files += 1;
                    totals.bytes += f.size;
                    (f.rel_path.to_string(), EntryKind::File, Some(f.size))
                }
                RemoteEntry::Folder { rel_path } => {
                    totals.folders += 1;
                    (rel_path.to_string(), EntryKind::Folder, None)
                }
            };
            if path.split('/').count() <= depth {
                if entries.len() < max {
                    entries.push(FolderEntry { path, kind, size });
                } else {
                    truncated = true;
                }
            }
            seen += 1;
            if seen >= SCAN_ENTRIES || started.elapsed() > SCAN_TIME {
                complete = false;
                break;
            }
        }
        entries.sort_by_cached_key(|e| e.path.to_lowercase());
        Ok(FolderListing {
            folder: root.display_name.clone(),
            depth: depth as u32,
            returned: entries.len() as u64,
            entries,
            truncated,
            totals,
            totals_complete: complete,
        })
    }

    async fn plan_download(&self, req: DownloadRequest) -> ToolResult<PlanInfo> {
        let inner = &self.inner;
        let p = inner.prepare(&req)?;
        let plan = p
            .engine
            .plan(&p.spec)
            .await
            .map_err(|e| map_error(&e, &req.url))?;
        let free = if plan.bytes_needed > 0 {
            (inner.cfg.free_space)(&p.dest)
        } else {
            Ok(0)
        };
        let check = space::check_before_start(plan.bytes_needed, &free, false);
        let resuming = plan
            .items
            .iter()
            .filter(|i| matches!(i.action, PlannedAction::Resume { .. }))
            .count() as u64;
        let sample_files = plan
            .items
            .iter()
            .filter(|i| !matches!(i.action, PlannedAction::SkipUnchanged))
            .take(SAMPLE_FILES)
            .map(|i| i.file.rel_path.to_string())
            .collect();
        Ok(PlanInfo {
            folder: plan.root.display_name.clone(),
            dest: p.dest.to_string_lossy().into_owned(),
            files: plan.totals.files,
            bytes: plan.totals.bytes,
            resuming_files: resuming,
            skipped_files: plan.totals.skipped,
            skipped_bytes: plan.totals.skipped_bytes,
            bytes_needed: plan.bytes_needed,
            free_bytes: (plan.bytes_needed > 0)
                .then(|| free.as_ref().ok().copied())
                .flatten(),
            margin_bytes: space::MARGIN,
            fits: check.is_ok(),
            missing_bytes: check.err().map(|n| n.missing),
            sample_files,
        })
    }

    async fn start_download(&self, req: DownloadRequest) -> ToolResult<JobSnapshot> {
        let inner = &self.inner;
        let p = inner.prepare(&req)?;
        let job = {
            let mut jobs = lock(&inner.jobs);
            let running: Vec<_> = jobs.iter().filter(|j| !j.is_terminal()).collect();
            if running.len() >= inner.cfg.max_jobs {
                return Err(ToolError::new(
                    "too_many_jobs",
                    format!(
                        "{} downloads are already running (the most at once is {}). Wait for one to finish with \
                         wait_for_job, or cancel one with cancel_job.",
                        running.len(),
                        inner.cfg.max_jobs
                    ),
                ));
            }
            if let Some(other) = running.iter().find(|j| same_path(&j.dest_key, &p.dest)) {
                return Err(ToolError::new(
                    "destination_busy",
                    format!(
                        "Job {} is already downloading into `{}`. Wait for it, or cancel it, before starting another into the same folder.",
                        other.id(),
                        p.dest.display()
                    ),
                ));
            }
            let id = format!("job-{}", inner.next_id.fetch_add(1, Ordering::SeqCst));
            let job = Job::new(id, req.url.clone(), p.dest.clone(), p.host.clone());
            jobs.push(job.clone());
            // Keep the table small: drop the oldest ended jobs.
            while jobs.len() > KEEP_JOBS {
                match jobs.iter().position(|j| j.is_terminal()) {
                    Some(i) => {
                        jobs.remove(i);
                    }
                    None => break,
                }
            }
            job
        };
        tokio::spawn(run_job(inner.clone(), job.clone(), p.engine, p.spec));

        // Most errors (busy folder, no access, not enough space) show up while listing; give it a
        // moment so they come back as this call's answer. A huge folder just reports `planning`.
        let snap = until(&job, inner.cfg.startup_wait, |s| s.state != JobState::Planning).await;
        if snap.state == JobState::Failed
            && let Some(err) = job.failure()
        {
            lock(&inner.jobs).retain(|j| !Arc::ptr_eq(j, &job));
            return Err(err);
        }
        Ok(snap)
    }

    async fn job_status(&self, job_id: &str) -> ToolResult<JobSnapshot> {
        Ok(self.inner.find(job_id)?.snapshot())
    }

    async fn wait_for_job(
        &self,
        job_id: &str,
        timeout: Duration,
        on_progress: ProgressFn<'_>,
    ) -> ToolResult<JobSnapshot> {
        let job = self.inner.find(job_id)?;
        let mut rx = job.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        let every = Duration::from_secs(1);
        let mut last_sent: Option<f64> = None;
        let mut last_at: Option<tokio::time::Instant> = None;
        loop {
            let snap = job.snapshot();
            let now = tokio::time::Instant::now();
            if snap.state.is_terminal() || now >= deadline {
                return Ok(snap);
            }
            // At most one notification a second, and `progress` must only ever grow.
            if last_at.is_none_or(|t| now.duration_since(t) >= every)
                && last_sent.is_none_or(|l| snap.bytes_done as f64 > l)
            {
                on_progress(&snap);
                last_sent = Some(snap.bytes_done as f64);
                last_at = Some(now);
            }
            let wake = last_at.map_or(deadline, |t| (t + every).min(deadline));
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return Ok(job.snapshot());
                    }
                }
                () = tokio::time::sleep_until(wake) => {}
            }
        }
    }

    async fn list_jobs(&self) -> ToolResult<JobList> {
        let jobs = lock(&self.inner.jobs).clone();
        let snaps: Vec<_> = jobs.iter().map(|j| j.snapshot()).collect();
        Ok(JobList {
            running: snaps.iter().filter(|s| !s.state.is_terminal()).count() as u32,
            max_running: u32::try_from(self.inner.cfg.max_jobs).unwrap_or(u32::MAX),
            jobs: snaps,
        })
    }

    async fn pause_job(&self, job_id: &str) -> ToolResult<JobSnapshot> {
        let job = self.inner.find(job_id)?;
        if job.is_terminal() {
            return Ok(job.snapshot());
        }
        let Some(handle) = job.handle() else {
            return Err(ToolError::new(
                "job_planning",
                "The job is still listing the folder and cannot be paused yet. Wait a moment, or cancel_job.",
            ));
        };
        handle.pause();
        Ok(until(&job, Duration::from_secs(1), |s| s.state != JobState::Running).await)
    }

    async fn resume_job(&self, job_id: &str) -> ToolResult<JobSnapshot> {
        let job = self.inner.find(job_id)?;
        if job.is_terminal() {
            return Ok(job.snapshot());
        }
        let Some(handle) = job.handle() else {
            return Ok(job.snapshot());
        };
        let before = job.state();
        handle.resume();
        Ok(until(&job, Duration::from_secs(1), |s| s.state != before).await)
    }

    async fn cancel_job(&self, job_id: &str) -> ToolResult<JobSnapshot> {
        let job = self.inner.find(job_id)?;
        if job.is_terminal() {
            return Ok(job.snapshot());
        }
        job.request_cancel();
        if let Some(handle) = job.handle() {
            handle.cancel();
        }
        Ok(until(&job, Duration::from_secs(3), |s| s.state.is_terminal()).await)
    }

    async fn sign_in(&self, url: &str) -> ToolResult<SignInInfo> {
        let inner = self.inner.clone();
        let target = parse_target(url, true)?;
        let host = target.host.clone();
        let key = host.to_ascii_lowercase();
        {
            let mut map = lock(&inner.sign_ins);
            if map
                .get(&key)
                .is_some_and(|e| e.state == SignInState::WaitingForUser)
            {
                return Ok(SignInInfo {
                    host,
                    status: SignInState::WaitingForUser,
                    message: waiting_message(&target.host),
                });
            }
            map.insert(
                key.clone(),
                SignInEntry {
                    state: SignInState::WaitingForUser,
                    error: None,
                },
            );
        }
        let start = target.start_url.clone();
        let task_host = host.clone();
        tokio::spawn(async move {
            let signer: Arc<dyn SignIn> = inner
                .cfg
                .signer
                .clone()
                .unwrap_or_else(|| Arc::new(BrowserSigner));
            let result = signer.sign_in(&task_host, &start).await;
            let entry = match result {
                Ok(session) => match inner.cfg.store.save(&session) {
                    Ok(()) => {
                        inner.resume_after_sign_in(&session);
                        SignInEntry {
                            state: SignInState::SignedIn,
                            error: None,
                        }
                    }
                    Err(e) => SignInEntry {
                        state: SignInState::Failed,
                        error: Some(format!(
                            "Signed in, but the session could not be saved: {}",
                            map_error(&e, "").message
                        )),
                    },
                },
                Err(Error::Cancelled) => SignInEntry {
                    state: SignInState::Failed,
                    error: Some("The sign-in was cancelled or the window was closed.".into()),
                },
                Err(e) => SignInEntry {
                    state: SignInState::Failed,
                    error: Some(format!(
                        "Could not sign in through a browser: {}. On a machine without Edge or Chrome, sign in with \
                         `ampsync login --method paste` instead.",
                        map_error(&e, "").message
                    )),
                },
            };
            lock(&inner.sign_ins).insert(task_host.to_ascii_lowercase(), entry);
        });
        Ok(SignInInfo {
            message: waiting_message(&host),
            host,
            status: SignInState::WaitingForUser,
        })
    }
}

fn waiting_message(host: &str) -> String {
    format!(
        "AmpSync is signing in to {host}. If a browser window opens on the user's computer, ask them to finish \
         signing in there (password and MFA); with the browser link set up it may finish by itself. Then call check_session until sign_in is signed_in; any download paused for the \
         expired sign-in resumes by itself."
    )
}

fn same_path(a: &Path, b: &Path) -> bool {
    if cfg!(windows) {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}
