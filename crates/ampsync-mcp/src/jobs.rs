//! One download job as the MCP server sees it: a rolling snapshot fed by the engine's events.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use ampsync_core::engine::{Event, JobHandle};
use ampsync_core::space::DiskWait;
use tokio::sync::{Notify, watch};

use crate::backend::*;

/// Failures kept in a snapshot.
pub const MAX_FAILURES: usize = 20;
/// Current files listed in a snapshot.
const MAX_CURRENT: usize = 8;

struct Inner {
    snap: JobSnapshot,
    current: Vec<String>,
    /// `(needed, free)` bytes from the last disk-full event.
    disk: Option<(u64, u64)>,
    /// Why the job failed, for the caller of `start_download` while the job is still starting.
    failure: Option<ToolError>,
}

pub struct Job {
    pub host: String,
    /// The canonical destination (D7), for "is this folder in use" checks.
    pub dest_key: PathBuf,
    started: Instant,
    inner: Mutex<Inner>,
    changed: watch::Sender<u64>,
    handle: Mutex<Option<Arc<JobHandle>>>,
    cancel_requested: AtomicBool,
    pub cancel_notify: Notify,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Job {
    pub fn new(id: String, url: String, dest: PathBuf, host: String) -> Arc<Job> {
        let snap = JobSnapshot {
            job_id: id,
            state: JobState::Planning,
            url,
            dest: dest.to_string_lossy().into_owned(),
            message: String::new(),
            elapsed_s: 0,
            files_total: 0,
            files_done: 0,
            files_skipped: 0,
            files_failed: 0,
            bytes_total: 0,
            bytes_done: 0,
            rate_bps: 0,
            eta_s: None,
            current_files: Vec::new(),
            failures: Vec::new(),
            summary: None,
            error: None,
            needs_sign_in_host: None,
        };
        Arc::new(Job {
            host,
            dest_key: dest,
            started: Instant::now(),
            inner: Mutex::new(Inner {
                snap,
                current: Vec::new(),
                disk: None,
                failure: None,
            }),
            changed: watch::channel(0).0,
            handle: Mutex::new(None),
            cancel_requested: AtomicBool::new(false),
            cancel_notify: Notify::new(),
        })
    }

    pub fn id(&self) -> String {
        lock(&self.inner).snap.job_id.clone()
    }

    pub fn state(&self) -> JobState {
        lock(&self.inner).snap.state
    }

    pub fn is_terminal(&self) -> bool {
        self.state().is_terminal()
    }

    /// Subscribe to "something changed" ticks.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn touch(&self) {
        self.changed.send_modify(|v| *v += 1);
    }

    /// A copy of the current state with the derived fields filled in.
    pub fn snapshot(&self) -> JobSnapshot {
        let g = lock(&self.inner);
        let mut s = g.snap.clone();
        s.elapsed_s = self.started.elapsed().as_secs();
        s.current_files = g.current.iter().take(MAX_CURRENT).cloned().collect();
        s.eta_s = (s.state == JobState::Running && s.rate_bps > 0 && s.bytes_total > s.bytes_done)
            .then(|| (s.bytes_total - s.bytes_done) / s.rate_bps);
        s.message = message_for(&s, g.disk);
        s
    }

    pub fn failure(&self) -> Option<ToolError> {
        lock(&self.inner).failure.clone()
    }

    pub fn set_handle(&self, handle: Arc<JobHandle>) {
        *lock(&self.handle) = Some(handle);
    }

    pub fn handle(&self) -> Option<Arc<JobHandle>> {
        lock(&self.handle).clone()
    }

    pub fn request_cancel(&self) {
        self.cancel_requested.store(true, Ordering::SeqCst);
        // Stores a permit when nobody waits yet, so planning that starts later still sees it.
        self.cancel_notify.notify_one();
    }

    pub fn cancel_requested(&self) -> bool {
        self.cancel_requested.load(Ordering::SeqCst)
    }

    /// The job ended in an error before or while starting.
    pub fn fail(&self, err: ToolError) {
        {
            let mut g = lock(&self.inner);
            if g.snap.state.is_terminal() {
                return;
            }
            g.snap.state = JobState::Failed;
            g.snap.error = Some(err.message.clone());
            g.failure = Some(err);
            g.current.clear();
        }
        self.touch();
    }

    pub fn mark_cancelled(&self) {
        {
            let mut g = lock(&self.inner);
            if g.snap.state.is_terminal() {
                return;
            }
            g.snap.state = JobState::Cancelled;
            g.current.clear();
        }
        self.touch();
    }

    /// Nothing to download: the destination already has everything.
    pub fn finish_up_to_date(&self, skipped: u64) {
        {
            let mut g = lock(&self.inner);
            g.snap.state = JobState::Finished;
            g.snap.files_skipped = skipped;
            g.snap.summary = Some(JobSummary {
                downloaded: 0,
                skipped,
                failed: 0,
                bytes: 0,
                elapsed_ms: u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX),
            });
        }
        self.touch();
    }

    /// Planning is over; downloading starts.
    pub fn set_running(&self, files: u64, bytes: u64, skipped: u64) {
        {
            let mut g = lock(&self.inner);
            g.snap.state = JobState::Running;
            g.snap.files_total = files;
            g.snap.bytes_total = bytes;
            g.snap.files_skipped = skipped;
        }
        self.touch();
    }

    /// The sign-in was renewed (or the user resumed): the job is running again, as far as we know.
    pub fn sign_in_done(&self) {
        let mut g = lock(&self.inner);
        if g.snap.state == JobState::NeedsSignIn {
            g.snap.needs_sign_in_host = None;
        }
    }

    /// Fold one engine event into the snapshot. Returns true for a terminal event.
    pub fn apply(&self, event: &Event, disk: &mut Option<DiskWait>) -> bool {
        let mut terminal = false;
        {
            let mut g = lock(&self.inner);
            let s = &mut g.snap;
            match event {
                Event::Planned {
                    files,
                    bytes,
                    skipped,
                    ..
                } => {
                    s.files_total = *files;
                    s.bytes_total = *bytes;
                    s.files_skipped = *skipped;
                }
                Event::FileStarted { rel_path, .. } => {
                    let p = rel_path.to_string();
                    if !g.current.contains(&p) {
                        g.current.push(p);
                    }
                }
                Event::Progress {
                    bytes_done,
                    bytes_total,
                    rate_bps,
                } => {
                    s.bytes_done = *bytes_done;
                    s.bytes_total = *bytes_total;
                    s.rate_bps = *rate_bps;
                }
                Event::FileVerified { rel_path, .. } => {
                    s.files_done += 1;
                    let p = rel_path.to_string();
                    g.current.retain(|c| *c != p);
                }
                Event::FileSkipped { .. } => s.files_skipped += 1,
                Event::FileFailed {
                    rel_path,
                    error,
                    will_retry,
                } => {
                    if !will_retry {
                        s.files_failed += 1;
                        push_failure(&mut s.failures, rel_path.to_string(), error.clone());
                        let p = rel_path.to_string();
                        g.current.retain(|c| *c != p);
                    }
                }
                Event::AuthExpired { host } => {
                    s.state = JobState::NeedsSignIn;
                    s.needs_sign_in_host = Some(host.clone());
                    s.rate_bps = 0;
                }
                Event::DiskFull { needed, free, .. } => {
                    s.state = JobState::DiskFull;
                    s.rate_bps = 0;
                    s.error = None;
                    *disk = Some(DiskWait::new(*needed, *free));
                    g.disk = Some((*needed, *free));
                }
                Event::Paused => {
                    if s.state == JobState::Running {
                        s.state = JobState::Paused;
                    }
                    s.rate_bps = 0;
                }
                Event::Resumed => {
                    if !s.state.is_terminal() {
                        s.state = JobState::Running;
                        s.needs_sign_in_host = None;
                    }
                    *disk = None;
                }
                Event::Finished(summary) => {
                    s.state = JobState::Finished;
                    s.files_done = summary.downloaded;
                    s.files_skipped = summary.skipped;
                    s.files_failed = summary.failed;
                    s.rate_bps = 0;
                    s.summary = Some(JobSummary {
                        downloaded: summary.downloaded,
                        skipped: summary.skipped,
                        failed: summary.failed,
                        bytes: summary.bytes,
                        elapsed_ms: u64::try_from(summary.elapsed.as_millis()).unwrap_or(u64::MAX),
                    });
                    s.failures.clear();
                    for f in &summary.failures {
                        push_failure(&mut s.failures, f.rel_path.to_string(), f.error.clone());
                    }
                    g.current.clear();
                    terminal = true;
                }
                Event::Failed { error } => {
                    s.state = JobState::Failed;
                    s.error = Some(error.clone());
                    s.rate_bps = 0;
                    g.current.clear();
                    terminal = true;
                }
                Event::Cancelled => {
                    s.state = JobState::Cancelled;
                    s.rate_bps = 0;
                    g.current.clear();
                    terminal = true;
                }
                Event::LanesChanged { .. }
                | Event::RangeDone { .. }
                | Event::LaneProgress { .. }
                | Event::Throttled { .. } => {}
            }
        }
        self.touch();
        terminal
    }
}

fn push_failure(list: &mut Vec<FailureInfo>, path: String, error: String) {
    list.push(FailureInfo { path, error });
    if list.len() > MAX_FAILURES {
        list.remove(0);
    }
}

/// Plain-words status for a snapshot.
pub fn message_for(s: &JobSnapshot, disk: Option<(u64, u64)>) -> String {
    match s.state {
        JobState::PendingApproval => {
            "Waiting for the user to allow this download in the AmpSync app. Ask them to look at the AmpSync window, then call wait_for_job or job_status.".into()
        }
        JobState::Denied => "The user denied this download in the AmpSync app. Do not start it again unless they ask.".into(),
        JobState::Planning => "Listing the folder and comparing it with the destination.".into(),
        JobState::Running => "Downloading. Call wait_for_job to follow it.".into(),
        JobState::Paused => "Paused. Call resume_job to continue.".into(),
        JobState::NeedsSignIn => format!(
            "The sign-in for {} expired. Call sign_in with a link on that site and ask the user to finish in the browser; the job resumes by itself.",
            s.needs_sign_in_host.as_deref().unwrap_or("the site")
        ),
        JobState::DiskFull => match disk {
            Some((n, f)) => format!(
                "The disk is full: {} still to download, {} free. The job resumes by itself when space is freed, or call resume_job.",
                human_bytes(n),
                human_bytes(f)
            ),
            None => {
                "The disk is full. The job resumes by itself when space is freed, or call resume_job.".into()
            }
        },
        JobState::Finished => match &s.summary {
            Some(sum) if sum.failed > 0 => format!(
                "Finished with {} failed file(s). Start the same download again to retry them.",
                sum.failed
            ),
            Some(sum) if sum.downloaded == 0 => {
                "Nothing to download: everything is already up to date.".into()
            }
            _ => "Finished: every file was downloaded and verified.".into(),
        },
        JobState::Failed => s.error.clone().unwrap_or_else(|| "The job failed.".into()),
        JobState::Cancelled => {
            "Cancelled. Downloaded files stay; starting the same download again resumes.".into()
        }
    }
}
