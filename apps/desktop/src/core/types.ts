// Shapes that cross the Rust <-> JavaScript boundary. Field names are snake_case on both sides.

export type CloseBehavior = "ask" | "tray" | "pause";
export type SplashMode = "on" | "reduced" | "off";
/** How to sign in when a link needs it; absent = ask every time (D26). */
export type SignInChoice = "window" | "edge" | "chrome" | "browser_link";

export interface Settings {
  /** Simultaneous downloads when `auto_tune` is off. */
  parallel_files: number;
  /** AmpSync chooses the number of simultaneous downloads (D22). */
  auto_tune: boolean;
  /** Notify when a download finishes, fails or needs sign-in; absent until the user was asked (D23). */
  notify_on_finish?: boolean | null;
  /** The remembered way to sign in; absent means ask every time (D26). */
  sign_in_with?: SignInChoice | null;
  /** Startup animation (D25). */
  splash: SplashMode;
  range_size: number;
  large_file_threshold: number;
  bandwidth_limit?: number | null;
  max_retries: number;
  tour_seen: boolean;
  save_passwords: boolean;
  check_updates: boolean;
  use_windows_account: boolean;
  default_dest?: string | null;
  close_behavior: CloseBehavior;
  /** The browser link was set up (set on the first successful `hello` from the extension). */
  browser_link: boolean;
  /** Renew sign-ins through the browser link a little before they expire. */
  renew_in_background: boolean;
  /** RFC 3339; the "link your browser" nudge stays away for 14 days after this. */
  link_nudge_dismissed_at?: string | null;
  /** AI tools are switched on (set by connecting the first assistant, cleared by disconnecting the last). */
  mcp_enabled?: boolean;
  /** Folders AI tools may save to; empty means the default folder. Edited through `ai_settings_set`. */
  mcp_allowed_roots?: string[];
  mcp_allow_anywhere?: boolean;
  /** Ask before an AI-started download begins. */
  mcp_confirm_downloads?: boolean;
}

export type ItemStatus =
  | "queued"
  | "preparing"
  | "running"
  | "paused"
  | "needs_sign_in"
  /** The destination disk is full; Retry resumes. */
  | "needs_space"
  | "done"
  | "failed"
  | "cancelled"
  /** An AI tool asked for this download and the user has not answered yet (`ai-approval`). */
  | "awaiting_approval"
  /** The user denied an AI-started download. */
  | "denied";

/** Who put a download in the queue: the user, or an AI tool through the MCP bridge. */
export type Origin = { kind: "user" } | { kind: "ai"; client: string };

/** An AI-started download waiting for Allow / Allow and don't ask again / Deny (`ai-approval`). */
export interface ApprovalRequest {
  id: number;
  title: string;
  host: string;
  source: string;
  dest: string;
  est_files: number;
  est_bytes: number;
  /** Free space on the destination drive, when it could be read. */
  free_bytes: number | null;
  /** The asking tool. */
  client: string;
}

export type ApprovalDecision = "allow" | "always" | "deny";

export interface JobSpec {
  source: string;
  dest: string;
  include: string[];
  exclude: string[];
  files?: string[] | null;
  existing: "skip_unchanged" | "redownload";
  prune: boolean;
}

export interface SummaryLite {
  downloaded: number;
  skipped: number;
  failed: number;
  bytes: number;
  elapsed_ms: number;
  failures: { rel_path: string; error: string }[];
}

/** The job description as the queue view receives it: no file list, only its length. */
export type QueueSpec = Omit<JobSpec, "files"> & { file_count?: number | null };

export interface QueueItem {
  id: number;
  title: string;
  path_label: string;
  host: string;
  spec: QueueSpec;
  est_files: number;
  est_bytes: number;
  status: ItemStatus;
  error?: string | null;
  summary?: SummaryLite | null;
  /** Absent in views from before AI tools existed; read as `{ kind: "user" }`. */
  origin?: Origin;
}

export type EngineEvent =
  | { type: "planned"; files: number; bytes: number; skipped: number }
  | { type: "file_started"; rel_path: string; size: number; lane: number; done_ranges: number[] }
  | { type: "progress"; bytes_done: number; bytes_total: number; rate_bps: number }
  | { type: "lane_progress"; lane: number; rel_path: string; offset: number; size: number }
  | { type: "file_verified"; rel_path: string; by: "hash" | "size_and_etag" | "size_and_mtime" }
  | { type: "file_failed"; rel_path: string; error: string; will_retry: boolean }
  | { type: "throttled"; retry_after_ms: number }
  | { type: "auth_expired"; host: string }
  | { type: "disk_full"; path: string; needed: number; free: number }
  | { type: "range_done"; rel_path: string; index: number; count: number }
  | { type: "lanes_changed"; lanes: number; reason: LanesReason }
  | { type: "paused" }
  | { type: "resumed" }
  | ({ type: "finished" } & SummaryLiteEvent)
  | { type: "failed"; error: string }
  | { type: "cancelled" };

/** Why automatic tuning changed the lane count (D22). */
export type LanesReason = "probe_up" | "no_gain" | "throttled" | "budget";

export interface SummaryLiteEvent {
  downloaded: number;
  skipped: number;
  failed: number;
  bytes: number;
  elapsed_ms: number;
}

export interface JobEventPayload {
  job_id: number;
  event: EngineEvent;
}

export interface Resolved {
  host: string;
  site_name: string;
  library: string;
  display_name: string;
  server_relative_path: string;
  site_url: string;
}

/**
 * The listing as flat, parallel arrays in display order (folders first, then files, each sorted
 * case-insensitively). A parent always precedes its children and a folder's subtree is the
 * contiguous range after it. Top-level entries have parent -1.
 */
export interface PlanTree {
  total_files: number;
  total_bytes: number;
  listed_ms: number;
  names: string[];
  parents: number[];
  /** 1 for a folder, 0 for a file. */
  dirs: number[];
  /** File sizes in bytes; 0 for folders. */
  sizes: number[];
  /** Last-modified time of each file in unix seconds; 0 for folders. */
  modified: number[];
}

/** What `parse_link` makes of pasted, dropped or clipboard text. */
export interface ParsedLinkInfo {
  host: string;
  kind: "sharing" | "folder";
  /** The text for the link field: trimmed, Safe Links wrapper removed. */
  link: string;
}

/** Payload of the `incoming-link` event (the tray's "Download link from clipboard"). */
export interface IncomingLink {
  text: string;
  source: "tray";
}

/** Free space on the volume that holds a destination folder. */
export interface DiskSpace {
  free: number;
  /** A drive letter (`D:`), a network share, or a mount point (`/home`). */
  volume: string;
}

export interface SessionInfo {
  host: string;
  method: "webview" | "edge" | "chrome" | "paste" | "browser_link_edge" | "browser_link_chrome";
  captured_at: string;
  status: "active" | "expired" | "checking" | "unknown";
}

export interface AppInfo {
  version: string;
  repo: string;
  build: string;
  target: string;
  credential_store: string;
  os: string;
}

export interface Contributor {
  login: string;
  name: string;
  avatar: string | null;
  contributions: number;
  url: string;
}

export interface ContributorList {
  repo: string;
  items: Contributor[];
}

export interface UpdateInfo {
  version: string;
  url: string;
}

export interface CmdError {
  kind: string;
  message: string;
  host?: string;
}

export interface EnqueueReq {
  source: string;
  save_to: string;
  folder_name: string;
  include: string[];
  exclude: string[];
  /** Exactly these files (D20), instead of globs, for selections too scattered for 50 patterns. */
  files?: string[] | null;
  existing: "skip_unchanged" | "redownload";
  title: string;
  path_label: string;
  est_files: number;
  est_bytes: number;
}

export type ViewId = "transfers" | "new" | "signins" | "settings" | "about";

export type LinkBrowser = "edge" | "chrome";

/** State of the browser link, from `link_status` and the `link-state` event. */
export interface LinkStatus {
  /** `settings.browser_link`. */
  enabled: boolean;
  /** An extension is attached through the relay right now. */
  connected: boolean;
  /** From the last hello. */
  browser: LinkBrowser | null;
  ext_version: string | null;
  /** RFC 3339: the last session received from the link. */
  last_renewed: string | null;
  /** Sessions received from the link in the last 7 days. */
  renewals_7d: number;
  /** Interactive sign-in prompts in the last 7 days. */
  prompts_7d: number;
  /** `!enabled && prompts_7d >= 2 && not dismissed in the last 14 days`. */
  nudge: boolean;
  /** Unpacked extension folder (may not exist before `link_prepare`). */
  folder: string;
}

export interface LinkTestResult {
  ok: boolean;
  message: string;
}

/** How a client stands (the `ai_clients_status` command). */
export type AiClientState = "not_installed" | "not_connected" | "connected" | "needs_repair" | "manual";

export interface AiClientStatus {
  id: "claude-code" | "codex" | "claude-desktop";
  name: string;
  status: AiClientState;
  /** Why, in plain words (what the entry points to). May be empty. */
  detail: string;
  /** A command to run by hand, when AmpSync cannot (`claude` not on PATH). */
  manual_command: string | null;
}

/** The AI-related settings as the card shows them. */
export interface AiSettings {
  /** What the user chose; empty means the default applies. */
  allowed_roots: string[];
  /** The folders in force. */
  effective_roots: string[];
  confirm: boolean;
  /** AI tools may save to any folder except system folders. */
  allow_anywhere: boolean;
}
