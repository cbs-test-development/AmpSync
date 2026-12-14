//! What the tools need from AmpSync, as a trait. The standalone implementation runs the engine
//! in this process; a bridge implementation (D29) forwards the same calls to the desktop app.
//! Tools only talk to this trait, so both modes behave the same.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// A tool-level failure: reported to the AI as a result with `isError: true` and a clear message,
/// never as a JSON-RPC error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError {
    /// Short machine-readable code, e.g. `not_signed_in`.
    pub code: std::borrow::Cow<'static, str>,
    /// What went wrong and what to do about it.
    pub message: String,
}

impl ToolError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        ToolError {
            code: code.into(),
            message: message.into(),
        }
    }

    /// A code that arrived over the bridge (D29).
    pub fn with_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        ToolError {
            code: code.into().into(),
            message: message.into(),
        }
    }
}

pub type ToolResult<T> = Result<T, ToolError>;

/// Listing limits (D28).
pub const DEFAULT_LIST_ENTRIES: usize = 500;
pub const MAX_LIST_ENTRIES: usize = 5000;
/// Longest wait of `wait_for_job` in seconds (D28).
pub const MAX_WAIT_SECS: u64 = 55;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ListFolderRequest {
    pub url: String,
    pub depth: u32,
    pub max_entries: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DownloadRequest {
    pub url: String,
    pub dest: String,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConfigInfo {
    /// `standalone` (engine in this process) or `desktop` (through the AmpSync app).
    pub backend: String,
    pub version: String,
    /// Folders downloads may be saved under. Changed only in AmpSync Settings, never by a tool.
    pub allowed_roots: Vec<String>,
    /// True when the user let AI tools save to any folder except system folders.
    #[serde(default)]
    pub allow_anywhere: bool,
    /// The user's "ask before AI downloads start" setting.
    pub confirm_downloads: bool,
    /// Whether this backend can ask the user (only with the desktop app).
    pub confirmation_enforced: bool,
    pub max_running_jobs: u32,
    pub max_list_entries: u32,
    pub jobs_end_with_process: bool,
    pub note: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Health {
    Valid,
    Expired,
    Unknown,
    NotSignedIn,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionInfo {
    pub host: String,
    pub method: String,
    pub signed_in_at: String,
    pub status: Health,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionList {
    pub sessions: Vec<SessionInfo>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SignInState {
    None,
    WaitingForUser,
    SignedIn,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionCheck {
    pub host: String,
    pub status: Health,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in_at: Option<String>,
    /// Progress of the latest `sign_in` call for this host.
    pub sign_in: SignInState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SignInInfo {
    pub host: String,
    pub status: SignInState,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Folder,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FolderEntry {
    /// Path relative to the listed folder, `/`-separated. Comes from SharePoint: untrusted data.
    pub path: String,
    pub kind: EntryKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct FolderTotals {
    pub files: u64,
    pub folders: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FolderListing {
    /// Name of the listed folder (untrusted data).
    pub folder: String,
    pub depth: u32,
    pub entries: Vec<FolderEntry>,
    pub returned: u64,
    /// More entries within `depth` exist than `max_entries` allowed.
    pub truncated: bool,
    /// Totals over everything under the folder (all depths) as far as the scan got.
    pub totals: FolderTotals,
    /// False when the scan stopped early (a very large folder), so `totals` are a lower bound.
    pub totals_complete: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PlanInfo {
    pub folder: String,
    pub dest: String,
    /// Files that would be downloaded or resumed.
    pub files: u64,
    /// Bytes still to download for those files.
    pub bytes: u64,
    pub resuming_files: u64,
    pub skipped_files: u64,
    pub skipped_bytes: u64,
    /// Same as `bytes`: what must fit on the destination drive.
    pub bytes_needed: u64,
    /// Free space on the destination drive, when it could be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_bytes: Option<u64>,
    /// Space AmpSync keeps free on top of the download.
    pub margin_bytes: u64,
    pub fits: bool,
    /// Extra bytes to free when `fits` is false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub missing_bytes: Option<u64>,
    /// The first few files that would be downloaded (untrusted names).
    pub sample_files: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    /// Desktop only: waiting for the user to allow or deny the download in the AmpSync app.
    PendingApproval,
    Planning,
    Running,
    Paused,
    NeedsSignIn,
    DiskFull,
    Finished,
    Failed,
    Cancelled,
    /// Desktop only: the user denied the download in the AmpSync app.
    Denied,
}

impl JobState {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            JobState::Finished | JobState::Failed | JobState::Cancelled | JobState::Denied
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FailureInfo {
    pub path: String,
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JobSummary {
    pub downloaded: u64,
    pub skipped: u64,
    pub failed: u64,
    pub bytes: u64,
    pub elapsed_ms: u64,
}

/// The rolling state of one download job.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JobSnapshot {
    pub job_id: String,
    pub state: JobState,
    pub url: String,
    pub dest: String,
    /// What to know or do next, in plain words.
    pub message: String,
    pub elapsed_s: u64,
    pub files_total: u64,
    pub files_done: u64,
    pub files_skipped: u64,
    pub files_failed: u64,
    pub bytes_total: u64,
    pub bytes_done: u64,
    pub rate_bps: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eta_s: Option<u64>,
    /// Files being transferred right now (untrusted names).
    pub current_files: Vec<String>,
    /// The last 20 files that failed.
    pub failures: Vec<FailureInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<JobSummary>,
    /// Set when `state` is `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Set when `state` is `needs_sign_in`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub needs_sign_in_host: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JobList {
    pub jobs: Vec<JobSnapshot>,
    pub running: u32,
    pub max_running: u32,
}

/// Called with each new snapshot while `wait_for_job` waits (for MCP progress notifications).
pub type ProgressFn<'a> = &'a (dyn Fn(&JobSnapshot) + Send + Sync);

#[async_trait]
pub trait Backend: Send + Sync {
    /// `standalone` or `desktop`.
    fn mode(&self) -> &'static str;

    /// Server side of the bridge: a backend for one connection whose assistant is `name` (the
    /// desktop app records it as the origin of the jobs). `None`: this backend does not care.
    fn with_client(&self, _name: &str) -> Option<Arc<dyn Backend>> {
        None
    }

    /// MCP side: the assistant on the other end of this process's stdio, learned from
    /// `initialize` (a display name, see [`client_label`]). Called once, before any tool call.
    async fn set_client(&self, _name: &str) {}

    async fn get_config(&self) -> ToolResult<ConfigInfo>;
    /// Saved sign-ins: host, method, time, status. Never cookies.
    async fn list_sessions(&self) -> ToolResult<SessionList>;
    async fn check_session(&self, url_or_host: &str) -> ToolResult<SessionCheck>;
    async fn list_folder(&self, req: ListFolderRequest) -> ToolResult<FolderListing>;
    /// Lists and compares only; nothing is downloaded.
    async fn plan_download(&self, req: DownloadRequest) -> ToolResult<PlanInfo>;
    /// Starts a background job; returns its first snapshot.
    async fn start_download(&self, req: DownloadRequest) -> ToolResult<JobSnapshot>;
    async fn job_status(&self, job_id: &str) -> ToolResult<JobSnapshot>;
    /// Waits until the job ends or `timeout` passes, then returns the snapshot.
    async fn wait_for_job(
        &self,
        job_id: &str,
        timeout: Duration,
        on_progress: ProgressFn<'_>,
    ) -> ToolResult<JobSnapshot>;
    async fn list_jobs(&self) -> ToolResult<JobList>;
    async fn pause_job(&self, job_id: &str) -> ToolResult<JobSnapshot>;
    async fn resume_job(&self, job_id: &str) -> ToolResult<JobSnapshot>;
    async fn cancel_job(&self, job_id: &str) -> ToolResult<JobSnapshot>;
    /// Starts an interactive sign-in and returns at once (`waiting_for_user`).
    async fn sign_in(&self, url: &str) -> ToolResult<SignInInfo>;
}

/// `1.5 GiB` style size for messages.
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

/// A display name for the assistant that sent `initialize` (`clientInfo.name` and `.title`).
/// Known assistants get their product name; anything else is shown as sent, else a generic name.
pub fn client_label(name: Option<&str>, title: Option<&str>) -> String {
    let clean = |s: Option<&str>| {
        s.map(|s| s.chars().filter(|c| !c.is_control()).collect::<String>())
            .map(|s| s.trim().chars().take(40).collect::<String>())
            .filter(|s| !s.is_empty())
    };
    let (name, title) = (clean(name), clean(title));
    for candidate in [&name, &title].into_iter().flatten() {
        let l = candidate.to_ascii_lowercase();
        if l.contains("local-agent-mode") {
            return "Claude".into();
        }
        if l.contains("claude code") || l.contains("claude-code") {
            return "Claude Code".into();
        }
        if l.contains("codex") {
            return "Codex".into();
        }
        if l.contains("claude") {
            return "Claude Desktop".into();
        }
    }
    // Some clients send the server name they were configured with (`foo-ampsync`); drop that suffix.
    let strip = |s: String| {
        let l = s.to_ascii_lowercase();
        for suf in ["-ampsync", "_ampsync"] {
            if l.ends_with(suf) && s.len() > suf.len() {
                return s[..s.len() - suf.len()].trim().to_string();
            }
        }
        s
    };
    title
        .or(name)
        .map(strip)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "An AI assistant".into())
}

#[cfg(test)]
mod label_tests {
    use super::client_label;

    #[test]
    fn known_assistants_get_product_names() {
        assert_eq!(client_label(Some("claude-code"), None), "Claude Code");
        assert_eq!(client_label(Some("Claude Code"), Some("x")), "Claude Code");
        assert_eq!(client_label(Some("codex-mcp-client"), None), "Codex");
        assert_eq!(client_label(Some("codex"), Some("Codex")), "Codex");
        assert_eq!(client_label(Some("claude-ai"), None), "Claude Desktop");
        assert_eq!(client_label(Some("Claude Desktop"), None), "Claude Desktop");
    }

    #[test]
    fn unknown_names_fall_back() {
        assert_eq!(client_label(Some("cursor-vscode"), Some("Cursor")), "Cursor");
        assert_eq!(client_label(Some("my-tool"), None), "my-tool");
        assert_eq!(client_label(None, None), "An AI assistant");
        assert_eq!(client_label(Some("  "), Some("")), "An AI assistant");
        assert_eq!(client_label(Some("a\u{7}b"), None), "ab");
    }

    #[test]
    fn agent_mode_and_server_name_suffixes() {
        assert_eq!(client_label(Some("local-agent-mode-ampsync"), None), "Claude");
        assert_eq!(client_label(Some("local-agent-mode"), Some("x")), "Claude");
        assert_eq!(client_label(Some("foo-ampsync"), None), "foo");
        assert_eq!(client_label(Some("Bar_AmpSync"), None), "Bar");
        assert_eq!(client_label(Some("-ampsync"), None), "-ampsync");
        assert_eq!(client_label(Some("claude-code"), None), "Claude Code");
    }
}
