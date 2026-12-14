# AmpSync architecture

AmpSync downloads large SharePoint Online folders to a local disk, file by file, verifying each file and resuming after any interruption. This document is the contract every crate is built against. Change it before changing an interface.

## Decisions

| # | Decision | Why |
|---|----------|-----|
| D1 | Download only. Re-running a job mirrors: unchanged files are skipped, partial files resume, nothing local is deleted unless `--prune`. | Replaces OneDrive zip downloads; two-way sync is out of scope. |
| D2 | Auth uses the user's SharePoint browser session (FedAuth / rtFa cookies). No Entra app registration. | Works in any tenant without IT involvement. |
| D3 | Sign-in methods, tried in order: the browser link first when it is set up and connected (after a saved session, see D27), then (1) embedded webview (persistent profile, see D15), (2) installed Edge/Chrome with a throwaway profile read over the DevTools protocol, (3) pasted `Cookie` header. | Conditional Access may block embedded webviews. The browser link uses the user's own signed-in browser, so it does not depend on the webview. |
| D4 | Zero config for users. The tenant host is taken from the pasted URL. Sessions live in the OS keychain, keyed by host. Settings are edited in the GUI and saved to `settings.toml` in the per-user config dir. | Non-developers must never edit a file. |
| D5 | No hardcoded tenants, sites, URLs or company names anywhere in code. | Public, cross-org repo. |
| D6 | Files are written to `<name>.ampsync-part`, downloaded in parallel byte ranges, verified (QuickXorHash when available, else size + unchanged eTag), then atomically renamed. | Corruption-proof, resumable. |
| D7 | Job state lives in SQLite in the per-user app data dir: `<data_local_dir>/jobs/<key>/state.db`, where `<key>` is the hex of the first 16 bytes of SHA-256 over the canonical destination path (Windows: case-folded, no `\\?\`). Nothing of AmpSync stays in the download destination once a job is done. | Survives crashes and reboots; lets a rerun resume; keeps shared, zipped and code folders clean. |
| D8 | Throttling: honour `Retry-After` on 429/503 globally (all lanes pause), exponential backoff with jitter otherwise. User-Agent `NONISV|AmpSync|AmpSync/<version>`. | Microsoft guidance. |
| D9 | Expired session pauses the job (never fails it) and emits `Event::AuthExpired`. | 80 GB jobs outlive sessions. |
| D10 | Platforms: Windows x64 and Ubuntu x64. No macOS in v1. No code signing, no auto-update, no telemetry. | Agreed scope. |
| D11 | GUI is Tauri 2 + Svelte 5, with an approved "instrument panel" design (graphite + amber, IBM Plex). | |
| D13 | First launch shows a skippable walkthrough: a dimmed overlay spotlights one control at a time with a short text box (Back / Next / Skip, step counter). It is replayable from Settings. The "seen" flag lives in `settings.toml`. | Non-developer users. |
| D15 | The webview sign-in uses a persistent AmpSync-only browser profile (per-user data dir), separate from the user's browsers. On launch the app silently checks every saved session (hidden webview load of the site); if Microsoft needs a password or MFA, the sign-in window opens right then, before any download starts. Mid-job expiry also tries a silent refresh first and shows the window only if interaction is required. On Windows, WebView2 SSO with the OS work account is enabled, so managed machines sign in with no prompt. Password saving is a Settings toggle, off by default. "Sign out" deletes the profile and the stored session. | Personal machines otherwise hit MFA on every sign-in; prompts should come at launch, not halfway through an 80 GB job. |
| D16 | AmpSync never reads browser profile files, signs in to, or syncs with the user's existing browser profiles (Edge, Chrome, Teams, …). The one exception is the opt-in browser link (D27): an extension the user installs in their own browser shares only SharePoint sign-in cookies. The webview profile lives only in AmpSync's own data dir. The Edge/Chrome fallback always launches a fresh AmpSync-owned `--user-data-dir` with `--disable-sync` and browser implicit sign-in disabled, and only the SharePoint web session is captured. No AmpSync code path reads cookies or passwords from a browser profile; cookies arrive only from the extension (D27). | User requirement; browser profiles hold personal and work identities that AmpSync must not touch. The link is used only when the user installs it and turns it on. |
| D17 | Release builds (installers, portable exe, AppImage, .deb, CLI binaries) run only when a `v*` tag is pushed, and publish a GitHub Release for that tag. Pushes to `main` build nothing. Pull requests run only fmt + clippy + tests on Windows and Ubuntu. `v1.0.0` is tagged after the user has tested on a personal and a work Windows machine. | Avoids burning CI and publishing artifacts on every push. |
| D18 | Probe result (real tenant, 2026-10-22): with cookies, `/_api/v2.0/*` returns 403 and `SP.OAuth.Token/Acquire` returns 400, so no QuickXorHash. Classic REST listing works; `/_layouts/15/download.aspx?UniqueId=` honours Range (206); `GetFileByServerRelativePath/$value` ignores Range. v1 ships `ClassicRemote` only; verification is exact size + eTag unchanged (re-`stat` after download). `V2Remote` stays a documented extension point, not implemented. | Measured, not assumed. |
| D14 | Commits and PRs carry only human authors: no bot or AI-tool co-author trailers or "generated with" lines. | The contributor list shows people. |
| D12 | Contributors list is generated from the GitHub API at build time; repo slug comes from `AMPSYNC_REPO` / `GITHUB_REPOSITORY`, never hardcoded. | Forks show their own contributors; works offline. |
| D20 | `JobSpec.files` is an optional explicit list of files. The picker sends globs when 50 patterns or fewer describe the selection, otherwise the list. `include` / `exclude` still apply on top, and the usual skip and resume rules hold. | Filtered selections (v1.1 search) scatter across the tree. |
| D21 | `Plan.bytes_needed` is the bytes still to download (skipped files and ranges already on disk excluded; equal to `totals.bytes`). `free_space(dest)` (the `fs4` crate) reports the space on the destination's volume, using the nearest existing parent. A write that fails with disk full (`StorageFull`, `ENOSPC`, Windows 112 / 39) pauses the job like `AuthExpired`, emits `Event::DiskFull { path, needed, free }`, and never fails the job or deletes finished or partial work; `resume` retries. | Big jobs fill disks; a full disk must be recoverable, not a pile of failed files. |
| D22 | Parallel downloads are tuned automatically by default (`Settings.auto_tune`, true); `parallel_files` is the fixed value when it is off. AIMD per 10 s of active transfer: start 4 lanes, bounds 2 to 16; +1 lane, kept only if throughput beats the window before it by at least 5% in two windows in a row, else taken back with a hold of 60 s that doubles with every miss in a row (up to 8 min; a clear gain of 10% resets it), so noise cannot ratchet the count up; halve (minimum 2) on 429/503 and hold 2 min after the `Retry-After` wait; above 2,400 requests per rolling 5 minutes (80% of SharePoint's ~3,000) stop adding lanes and use 32 MiB ranges for files started from then on. Lanes change mid-job without losing or repeating work (`Event::LanesChanged { lanes, reason }`). | The best lane count depends on the link and the tenant; a fixed number is wrong somewhere. |
| D23 | `Settings.notify_on_finish: Option<bool>`; `None` means the user has not been asked yet (the key is absent from `settings.toml`). The desktop asks once, at the first download, and notifies only while the window is unfocused. | Notifications are opt-in. |
| D24 | `Event::RangeDone { rel_path, index, count }` is sent once per range of a file split into ranges; `Event::FileStarted` carries `done_ranges` (ranges already on disk when resuming). Ranges lie on a fixed grid of the file's range size, so indices are stable across resumes. | Drives the fill map for big files. |
| D25 | `Settings.splash: SplashMode` with `on` (default), `reduced`, `off`. The desktop implements the behaviour. | Startup animation is a preference. |
| D26 | When the desktop needs an interactive sign-in (after the silent refresh fails) it asks how: `SignIn::obtain` emits `signin-choose { host }`, raises the main window, and waits for the `choose_sign_in(method, remember)` command (`method` null = cancel, which is `Error::Cancelled`). `Settings.sign_in_with: Option<SignInChoice>` (`window`, `edge`, `chrome`; absent = ask) is the remembered answer and skips the question. `signin-state` carries `choosing`, `window_open`, `browser_open`, `closed`. `pending_sign_in_choice` lets a late-loading page show the dialog; `cancel_sign_in` cancels the question, the window or the browser. | The in-app window can render black on managed computers; the user must be able to pick the browser method without hunting for the Sign-ins view. |
| D27 | Browser link (opt-in). The user installs a small AmpSync extension in their own Edge or Chrome profile by hand (developer mode, Load unpacked). The extension shares only SharePoint sign-in cookies (FedAuth and rtFa) with AmpSync over native messaging. The browser starts a relay from AmpSync's own exe, which reaches the running app through a per-user named pipe (Linux: a 0600 Unix socket). AmpSync checks the host and cookie domains, keeps a pushed session only for sites it already has or has queued, and never reads browser profile files. The host is registered for the current user only, and unlink or Remove all data removes it. | Stops repeated sign-in prompts where IT expires SharePoint sessions often. The user installs the extension, so the browser's own controls stay in charge. No store listing and no machine-wide install. |
| D28 | MCP server. A library crate `ampsync-mcp` (stdio) with two entry points: `ampsync-desktop --mcp` and `ampsync mcp`; no separate binary. The protocol layer is hand-written JSON-RPC 2.0 over stdio (newline-delimited messages, MCP revisions 2025-11-25, 2025-06-18 and 2025-03-26, tools only) with no MCP SDK dependency. Tools: read-only `list_sessions`, `check_session`, `list_folder` (output capped by `max_entries`, default 500, with a `truncated` flag), `plan_download`; and `start_download`, `job_status`, `wait_for_job` (at most 55 s), `list_jobs`, `pause_job`, `resume_job`, `cancel_job`, `sign_in`. Limits: `prune` and `redownload` are never exposed; at most 3 running jobs per MCP process; session cookies are never returned; file and folder names are data, and tool descriptions say they are untrusted. With the desktop app running the server uses its queue (D29); otherwise it runs the engine in process and its jobs end with the process (they resume next run, D7). | AI assistants can list and fetch SharePoint folders without any hosting or marketplace; everything stays on the user's computer. A hand-written protocol layer keeps the dependency surface small; only the tools subset of MCP is needed. |
| D29 | Desktop bridge for the MCP server. NDJSON (one JSON object per line) over a per-user channel: Windows named pipe `\\.\pipe\ampsync-mcp-<first 16 hex of sha256(SID)>` with an ACL for the user's SID only, remote clients rejected and the first instance required to be ours (the same listener code as the browser link); Linux Unix socket `$XDG_RUNTIME_DIR/ampsync-mcp.sock`, else `<data dir>/mcp.sock`, mode 0600. The protocol lives in `ampsync-mcp::bridge` (the request and result structs are in that crate and the app depends on it, so no copy in core). Protocol version 1: the client sends `hello { protocol, client_version }` first; the app answers `{ protocol, app_version }`, or refuses a different protocol with code `protocol_mismatch` and the client falls back to in-process mode and says so on stderr. Each request is `{ id, call: { op, ... } }` with one `op` per backend method (`get_config`, `list_sessions`, `check_session`, `list_folder`, `plan_download`, `start_download`, `job_status`, `list_jobs`, `pause_job`, `resume_job`, `cancel_job`, `sign_in`, `wait_for_job`); each reply is `{ type: "reply", id, result: { ok } | { err: { code, message } } }`, and `wait_for_job` also gets unsolicited `{ type: "progress", id, snapshot }` (about 1 per second). Calls run concurrently and are matched by id. The frame limit is 8 MiB (the browser link's is 256 KiB) because a `list_folder` result can be large; a longer line closes the connection. If the connection drops, calls in flight fail with "AmpSync was closed; reopen it or retry." and the next call reconnects. The desktop listens only while `Settings.mcp_enabled` is on. Entry points: `ampsync-desktop --mcp` checks `mcp_enabled` first (off: standalone at once), tries the bridge, otherwise starts itself as `--tray` (detached, no console window) and retries for 10 s, otherwise runs standalone; `ampsync mcp` tries the bridge once without starting anything (`--standalone` skips it). `--tray` starts with the main window hidden; a second `--tray` launch does not raise the running app's window. | AI-started downloads appear in the app's queue and reuse its sign-in. No network port, so nothing outside the user's own session can reach it. |
| D30 | Client registration (the "AI tools" card). Registered command is `<exe> --mcp`, where exe is `$APPIMAGE` when set, else the current executable. Status per client: `not_installed`, `not_connected`, `connected`, `needs_repair` (an entry exists but does not start this copy: moved, deleted, other arguments) and `manual` (Claude Code is installed but `claude` is not on PATH, so the card shows the command to copy). Claude Code: only through its own CLI (`claude mcp add --scope user ampsync -- <exe> --mcp`, `claude mcp remove --scope user ampsync`, remove first when repairing); `~/.claude.json` (or `$CLAUDE_CONFIG_DIR/.claude.json`) is never written, only read to see whether the top-level `mcpServers.ampsync` entry exists and where it points. Codex: `codex mcp add/remove ampsync` when the CLI is on PATH; otherwise a text edit of `~/.codex/config.toml` (or `$CODEX_HOME`) that only adds, replaces in place or removes the `[mcp_servers.ampsync]` table and its subtables (`toml_edit` is not available offline, so a small header scanner skips lookalike lines inside multi-line strings and arrays, keeps comments and line endings, and the result is re-parsed with `toml` to prove that nothing but that entry changed; a layout it cannot handle is refused). Claude Desktop: the `mcpServers.ampsync` key of `claude_desktop_config.json` (`%APPDATA%\Claude`, the Store build's package folder, or `~/.config/Claude`); serde_json `preserve_order` keeps every other key and its order, but the file is re-indented to two spaces; the card says to restart Claude Desktop. Every file edit saves the original once as `<file>.ampsync-bak` (an existing backup is never overwritten, so the user's own version survives repeated edits) and writes atomically (temp file and rename). CLIs run through an injectable `Runner` with no console window, no stdin and a 20 s timeout; their stderr goes to the card. On Windows `.exe`, `.cmd`, `.bat` and `.ps1` shims are found. Connecting the first client sets `mcp_enabled` and opens the bridge; disconnecting the last one clears it and closes the bridge (open connections end). `ai_settings_set` stores the allowed folders (absolute, existing, deduplicated; empty falls back as in D31, and the card says where) and the ask switch; `set_settings` never overwrites these three fields. The assistant's name: the MCP server reads `clientInfo.name` and `title` from `initialize`, maps them to a product name (Claude Code, Codex, Claude Desktop, "Claude" for the desktop app's agent mode; a trailing `-ampsync` is dropped; else the title or name as sent; else "An AI assistant") and sends it to the app with the additive bridge op `set_client` (protocol stays 1; an app that does not know the op answers an error that is ignored; the name is re-sent after a reconnect). The app keeps it per connection and uses it as `Origin::Ai { client }` and in the approval prompt. Unlink, Remove all data and `--purge` (the uninstaller) remove AmpSync's entries from all three, best effort, with errors listed in the purge report. | One click instead of hand-edited config, without risking files the clients own. |
| D31 | Download safety for AI tools. `dest` must be absolute and lie under an allowed root: `Settings.mcp_allowed_roots`, else `default_dest`, else `<Downloads>/AmpSync` (`Settings::mcp_roots`). `Settings.mcp_confirm_downloads` (default on): with the desktop bridge, an AI-started download waits for the user's Allow or Deny in the app before it starts. `Settings.mcp_allow_anywhere` (default off) lifts the root restriction: `check_dest(dest, roots, allow_anywhere)` then accepts any absolute folder that is non-empty, has no NUL and no `..`, and is canonicalised as in D7, and refuses a drive or filesystem root and system folders (Windows: `%SystemRoot%`, `%windir%`, `%ProgramFiles%`, `%ProgramFiles(x86)%`, `%ProgramW6432%`, `%ProgramData%`; Linux: `/bin /boot /dev /etc /lib /lib64 /proc /sbin /sys /usr /var`), each with anything below it. The roots then only serve as suggestions in `get_config` (`allow_anywhere` is part of its result). Both backends read the setting live, so a change applies to the next call. The approval prompt still applies when it is on. Roots and both toggles are edited only in the app's settings, never by a tool. | A prompt-injected or mistaken AI cannot write anywhere on disk or start a large download unseen. |

## Layout

```
Cargo.toml                 workspace
crates/
  ampsync-core/            all logic; no UI, no webview
  ampsync-cli/             `ampsync` binary (clap + indicatif)
  ampsync-mcp/             MCP server library (hand-written JSON-RPC over stdio; D28 to D31)
apps/
  desktop/                 Svelte 5 frontend (Vite)
  desktop/src-tauri/       `ampsync-desktop` crate (Tauri 2), workspace member
spikes/probe/              throwaway probe, NOT a workspace member
```

## `ampsync-core` modules and interfaces

Signatures are normative; bodies and private helpers are free.

### `link` — understand what the user pasted

```rust
pub struct ParsedLink {
    pub host: String,                 // "contoso.sharepoint.com"
    pub kind: LinkKind,
}
pub enum LinkKind {
    Sharing { url: Url },                              // /:f:/s/Site/E...
    Folder { site_url: Url, server_relative_path: String }, // ?id= or direct path
}
pub fn parse(input: &str) -> Result<ParsedLink, Error>;
```

### `auth` — sessions and where they're stored

```rust
pub enum SignInMethod { Webview, Browser { kind: BrowserKind }, Pasted, BrowserLink { kind: BrowserKind } }
pub enum BrowserKind { Edge, Chrome }

pub struct Session {
    pub host: String,
    pub cookies: Vec<SessionCookie>,   // name, value, domain, path, expires
    pub method: SignInMethod,
    pub captured_at: OffsetDateTime,
}

pub trait SessionStore: Send + Sync {
    fn load(&self, host: &str) -> Result<Option<Session>, Error>;
    fn save(&self, session: &Session) -> Result<(), Error>;
    fn delete(&self, host: &str) -> Result<(), Error>;
    fn hosts(&self) -> Result<Vec<String>, Error>;
}
pub struct KeyringStore;        // OS keychain via `keyring` crate
pub struct MemoryStore;         // tests

/// Implemented in core for Browser and Pasted; the Webview method is implemented
/// by the GUI/CLI because it needs a window.
#[async_trait]
pub trait SignIn: Send + Sync {
    async fn sign_in(&self, host: &str, start_url: &Url) -> Result<Session, Error>;
}
// Webview sign-in completion (learned from the probe): do NOT rely on page-load events alone;
// SharePoint keeps navigating client-side after sign-in, so a check on "page finished" can run
// before FedAuth exists and never run again. Poll the webview cookie store every ~750 ms from the
// event-loop thread (never from a WebView2 callback: deadlock) and finish as soon as FedAuth for
// the tenant host and rtFa are both present, then close the window automatically. Also pump the
// event loop briefly after dropping the window so Windows destroys it (else "Not responding").
pub struct BrowserSignIn { pub kind: BrowserKind }
pub struct PastedSignIn { pub cookie_header: String }
```

Also in `auth` (shared by the CLI, the MCP server and the desktop):

```rust
pub enum StoreKind { Keychain, File }              // AMPSYNC_SESSION_STORE
impl StoreKind { pub fn parse(value: &str) -> Result<Self, String>; pub fn from_env() -> Result<Self, String>; }
pub fn default_store() -> Result<Box<dyn SessionStore>, Error>;   // keychain unless `file`; bad value = Error::State
// auth::probe_url: where to probe a session (the site that holds the link, never the tenant root)
pub fn probe_url::site_url_for(link: &ParsedLink) -> Url;
pub fn probe_url::host_root(host: &str) -> Url;                   // `https://host/`, last resort
```

### `space` — disk-space policy (D21)

Pure; wording and volume labels stay in the front ends.

```rust
pub const MARGIN: u64;            // 1 GiB kept free on top of the download
pub const RECHECK_EVERY: Duration; // 15 s while waiting on a full disk
pub const PROGRESS_STEP: u64;      // 1 GiB
pub fn shortfall(needed: u64, free: u64) -> Option<u64>;
pub struct NotEnoughSpace { pub needed: u64, pub free: u64, pub missing: u64 }
pub fn check_before_start(needed: u64, free: &io::Result<u64>, ignore: bool) -> Result<(), NotEnoughSpace>;
pub struct DiskWait; impl DiskWait { pub fn new(needed: u64, free_when_full: u64) -> Self; pub fn ready(&self, free_now: u64) -> bool; }
```

### `ipc` — per-user pipe names and socket paths (D27, D29)

```rust
pub fn pipe_name_for(user_identity: &str) -> String;   // \\.\pipe\ampsync-link-<hash> (re-exported by browser_link)
pub fn mcp_pipe_name_for(sid: &str) -> String;         // \\.\pipe\ampsync-mcp-<first 16 hex of sha256(sid)>
pub fn mcp_socket_path() -> PathBuf;                   // $XDG_RUNTIME_DIR/ampsync-mcp.sock, else <data>/mcp.sock
pub fn mcp_socket_path_in(runtime_dir: Option<&Path>, data_dir: &Path) -> PathBuf;
#[cfg(windows)] pub fn current_user_sid() -> io::Result<String>;   // cached; moved from the desktop
```

### `ai_clients` — registering with AI assistants (D30)

```rust
pub enum Client { ClaudeCode, Codex, ClaudeDesktop }            // ids "claude-code", "codex", "claude-desktop"
pub enum Status { NotInstalled, NotConnected, Connected, NeedsRepair, Manual }
pub struct ClientStatus { id, name, status, detail, manual_command: Option<String> }
pub struct Env { home, claude_json, codex_config, desktop_dirs, path_dirs, pathext, exe }   // Env::from_system(exe), Env::rooted(home, exe)
pub trait Runner { fn run(&self, program: &Path, args: &[String]) -> Result<Output, String>; }   // SystemRunner: no window, 20 s
pub fn registered_exe() -> Option<PathBuf>;                      // $APPIMAGE, else current_exe
pub fn status(env, client) -> ClientStatus;  pub fn status_all(env) -> Vec<ClientStatus>;      // read-only
pub fn connect(env, runner, client) -> Result<ClientStatus, String>;     // also repairs
pub fn disconnect(env, runner, client) -> Result<ClientStatus, String>;
pub fn remove_all(env, runner) -> Vec<String>;                   // purge: best effort, returns problems
pub fn edit_codex_toml(text, command: Option<&str>) -> Result<String, String>;     // add/replace/remove one table
pub fn edit_desktop_json(text, command: Option<&str>) -> Result<String, String>;   // set/remove mcpServers.ampsync
pub fn write_with_backup(path, old, new) -> Result<(), String>;  // <file>.ampsync-bak once, then tmp + rename
```

The desktop module `ai_clients.rs` adds the commands `ai_clients_status`, `ai_client_connect(id)`, `ai_client_disconnect(id)`, `ai_settings_get` and `ai_settings_set { allowed_roots?, confirm? }`.

### `settings` additions (D28 to D31)

`Settings` gains `mcp_enabled: bool` (default false), `mcp_allowed_roots: Vec<PathBuf>` (default
empty, left out of the file when empty) and `mcp_confirm_downloads: bool` (default true), `mcp_allow_anywhere: bool` (default false), and
`fn mcp_roots(&self) -> Vec<PathBuf>`: allowed roots, else `default_dest`, else `<Downloads>/AmpSync`.
`engine::Event`, `Summary`, `FileFailure`, `VerifiedBy` and `autotune::LanesReason` also implement
`Deserialize` with exactly the JSON shape they serialise to (`elapsed_ms`, `retry_after_ms` as
milliseconds), so events can cross the bridge.

### `browser_link` — hand-over of the user's own browser session

Pure protocol, validation and location helpers (no I/O); the desktop crate does the sockets and
registry writes. See `docs/plans/browser-link.md`.

```rust
pub const EXTENSION_ID: &str; pub const HOST_NAME: &str; pub const ALLOWED_ORIGIN: &str;
pub const PROTOCOL_VERSION: u32;                 // 1
pub const MAX_COOKIES: usize; MAX_COOKIE_VALUE: usize; MAX_MESSAGE: usize; MAX_INCOMING: usize;

pub struct WireCookie { name, value, domain, path: String, expires: Option<i64> }
pub enum FromExtension { Hello{ext_version,browser,protocol}, Session{id,host,reason,cookies},
                         Error{id,host,code}, Pong{id}, Unknown }   // "type"-tagged, snake_case
pub enum ToExtension   { Refresh{id,host,start_url,interactive}, Ping{id}, App{running} }
pub enum SessionReason { Changed, Requested, Initial, Other }
pub enum ErrorCode     { SigninRequired, Timeout, NoPermission, BadRequest, Other }

pub fn validate_session(host: &str, cookies: &[WireCookie], kind: BrowserKind,
                        now: OffsetDateTime) -> Result<Session, Error>;
pub fn read_native_frame<R: Read>(r: &mut R) -> io::Result<Option<Vec<u8>>>;
pub fn write_native_frame<W: Write>(w: &mut W, payload: &[u8]) -> io::Result<()>;
pub fn encode_line<T: Serialize>(msg: &T) -> io::Result<Vec<u8>>;      // JSON + '
'
pub fn pipe_name_for(user_identity: &str) -> String;                    // Windows, SID string in
pub fn socket_path(runtime_dir: Option<&Path>, data_dir: &Path) -> PathBuf;   // Linux
pub fn extension_dir / native_host_dir / host_manifest_path / signin_stats_path(data_dir: &Path) -> PathBuf;
pub fn host_manifest_json(exe_path: &Path) -> String;
pub fn registry_targets() -> Vec<RegistryTarget>;                       // HKCU subkeys
pub fn linux_manifest_targets(config_home: &Path) -> Vec<ManifestTarget>;
pub fn is_allowed_origin(arg: &str) -> bool;
```

`link::SHAREPOINT_SUFFIXES` and `link::is_sharepoint_host` are public. `Settings` gains
`browser_link`, `renew_in_background`, `link_nudge_dismissed_at`; `SignInChoice` gains `BrowserLink`
(`"browser_link"`).

### `remote` — talking to SharePoint

One trait. v1 implements `ClassicRemote` only (D18). Facts from the probe it must respect:
- Sharing links resolve by following the 302 (cookie jar on) to `…/_layouts/15/onedrive.aspx?id=<server-relative folder path>` (OneDrive personal sites: `/personal/<user>/Documents/...`); team sites look like `/sites/<Site>/<Library>/...`.
- Listing: `GET {site}/_api/web/GetFolderByServerRelativePath(decodedurl='{path}')/Files?$select=Name,Length,TimeLastModified,ETag,UniqueId,ServerRelativeUrl` and `/Folders?$select=Name,ServerRelativeUrl,UniqueId,ItemCount`, header `Accept: application/json;odata=nometadata`. `Length` arrives as a string. Folder paths must be percent-encoded with `'` doubled.
- Download: `GET {site}/_layouts/15/download.aspx?UniqueId={guid}` with `Range: bytes=a-b` → 206 with `Content-Range`. Always check the status is 206 and Content-Range matches before writing; a 200 means the server ignored Range.
- Auth expiry shows up as 401/403 or a redirect to `login.microsoftonline.com`; the client must not follow redirects off the tenant host for API calls.

```rust
pub struct RemoteRoot { pub site_url: Url, pub drive_id: Option<String>, pub item_id: Option<String>,
                        pub server_relative_path: String, pub display_name: String }

pub struct RemoteFile {
    pub rel_path: RelPath,            // relative to the root, '/'-separated
    pub size: u64,
    pub etag: String,
    pub modified: OffsetDateTime,
    pub hash: Option<RemoteHash>,     // QuickXor(base64) | Sha256(hex)
    pub locator: FileLocator,         // opaque to callers; how to download it
}
pub enum RemoteEntry { File(RemoteFile), Folder { rel_path: RelPath } }

#[async_trait]
pub trait Remote: Send + Sync {
    async fn resolve(&self, link: &ParsedLink) -> Result<RemoteRoot, Error>;
    /// Recursive listing, streamed so huge trees start showing immediately.
    fn walk<'a>(&'a self, root: &'a RemoteRoot) -> BoxStream<'a, Result<RemoteEntry, Error>>;
    /// Bytes `range` of a file. Must return exactly that range or an error.
    async fn read_range(&self, file: &RemoteFile, range: Range<u64>) -> Result<BoxStream<'static, Result<Bytes, Error>>, Error>;
    /// Re-fetch metadata of one file (used to confirm the eTag didn't change).
    async fn stat(&self, file: &RemoteFile) -> Result<RemoteFile, Error>;
    /// Swap cookies after a re-sign-in (default no-op). Used by JobHandle::replace_session.
    fn replace_session(&self, session: Session) {}
}
pub struct ClassicRemote;  // /_api/web + /_layouts/15/download.aspx  (v1)
// V2Remote (/_api/v2.x) is not implemented: it needs a bearer token we cannot get from cookies (D18).
pub fn http_client(session: &Session) -> reqwest::Client; // cookie jar, UA, timeouts
```

### `errors`

```rust
#[derive(thiserror::Error, Debug)]
pub enum Error {
    AuthExpired { host: String },                // 401/403 or redirect to login.microsoftonline.com
    Throttled { retry_after: Duration },         // 429/503
    NotFound(String),
    Integrity { rel_path: RelPath, expected: String, actual: String },
    RemoteChanged { rel_path: RelPath },         // eTag changed mid-download
    InvalidLink(String),
    Http { status: u16, context: String },
    Network(String),
    Io { path: PathBuf, source: std::io::Error },
    State(String),
    Cancelled,
}
impl Error { pub fn is_retryable(&self) -> bool; }
```

### `hash`

`QuickXorHash` streaming hasher (`update(&[u8])`, `finalize() -> [u8; 20]`, base64 helper), tested against known vectors.

### `plan` — what will happen before anything downloads

```rust
pub struct JobSpec {
    pub source: String,                 // whatever the user pasted
    pub dest: PathBuf,
    pub include: Vec<String>,           // globs on rel_path; empty = everything
    pub exclude: Vec<String>,
    pub existing: ExistingPolicy,       // SkipUnchanged (default) | Redownload
    pub prune: bool,                    // CLI only; default false
}
pub struct Plan { pub root: RemoteRoot, pub items: Vec<PlannedFile>, pub totals: Totals,
                  pub bytes_needed: u64 }   // D21: bytes still to download, == totals.bytes
pub fn free_space(dest: &Path) -> io::Result<u64>;  // D21: also `ampsync_core::free_space`
pub enum PlannedAction { Download, Resume { have: u64 }, SkipUnchanged }
```

### `state` — SQLite job state

Tables: `job` (spec, root, created/updated), `file` (rel_path PK, size, etag, hash, status, bytes_done, verified_by, error). Opened with WAL. All writes go through one task to avoid lock contention.

### `engine` — the transfer engine

```rust
pub struct Settings {
    pub parallel_files: u8,            // default 6, 1..=16; the fixed lane count when auto_tune is off
    pub auto_tune: bool,               // default true (D22): lanes chosen by the engine, 2..=16
    // application fields: notify_on_finish: Option<bool> (D23), splash: SplashMode (D25)
    pub range_size: u64,               // default 16 MiB (keeps a fast download under SharePoint's ~3000 requests / 5 min per user)
    pub large_file_threshold: u64,     // files above this get parallel ranges; default 64 MiB
    pub bandwidth_limit: Option<u64>,  // bytes/s, shared across lanes
    pub max_retries: u32,              // per range; default 8
}

pub struct Engine<R: Remote> { /* remote, settings */ }
impl<R: Remote + 'static> Engine<R> {
    pub fn new(remote: Arc<R>, settings: Settings) -> Self;
    pub async fn plan(&self, spec: &JobSpec) -> Result<Plan, Error>;
    pub fn start(&self, spec: JobSpec, plan: Plan) -> JobHandle;
}

pub struct JobHandle { /* … */ }
impl JobHandle {
    pub fn events(&self) -> tokio::sync::broadcast::Receiver<Event>;
    pub fn pause(&self);
    pub fn resume(&self);                       // also used after re-sign-in
    pub fn replace_session(&self, s: Session);  // swap cookies, then resume
    pub fn cancel(&self);
    pub async fn wait(self) -> Result<Summary, Error>;
}

pub enum Event {
    Planned { files: u64, bytes: u64, skipped: u64 },
    FileStarted { rel_path: RelPath, size: u64, lane: u8, done_ranges: Vec<u32> }, // D24
    Progress { bytes_done: u64, bytes_total: u64, rate_bps: u64 }, // throttled to ~4 Hz
    LaneProgress { lane: u8, rel_path: RelPath, offset: u64, size: u64 },
    FileVerified { rel_path: RelPath, by: VerifiedBy },             // Hash | SizeAndEtag | SizeAndMtime
    FileSkipped { rel_path: RelPath },
    FileFailed { rel_path: RelPath, error: String, will_retry: bool },
    Throttled { retry_after: Duration },
    AuthExpired { host: String },                                   // job is now paused
    DiskFull { path: String, needed: u64, free: u64 },              // job is now paused (D21)
    RangeDone { rel_path: RelPath, index: u32, count: u32 },        // once per range of a ranged file (D24)
    LanesChanged { lanes: u8, reason: LanesReason },                // probe_up | no_gain | throttled | budget (D22)
    Paused, Resumed,
    Finished(Summary),
}
```

Engine rules:
- Files ≤ `large_file_threshold` are one request each; larger files are split into `range_size` ranges spread across lanes. Total in-flight requests never exceed the lane count (`parallel_files`, or the tuned count with `auto_tune`; see D22). A lane that is taken away finishes its current range or file first.
- Each range is written with positional writes into the preallocated `.ampsync-part`; completed ranges are recorded in `state.db` so a restart only fetches missing ranges.
- After the last byte: verify hash if present, else size + `stat()` eTag unchanged. Then rename over the destination. On mismatch: delete the part file and retry the file once, then `FileFailed`.
- Windows: use `\\?\` long paths; replace characters illegal on Windows (`<>:"|?*` and trailing dots/spaces) with a visible substitute and record the mapping in `state.db`.

### Scaffold notes (as built)

The code in `crates/ampsync-core` is now the source of truth for exact types. Additions beyond this doc: `ClassicRemote::new(&Session)`, `MemoryStore::new()`, one flat `settings::Settings` (engine + app fields, re-exported as `engine::Settings`), `PlannedFile`, `Totals`, `Summary`, `FileFailure`, `state::{FileRecord, FileStatus}`. `Event` serializes with a snake_case `type` tag and durations as `*_ms`. `link::parse` rejects site-only URLs with no library.

### After the first review (as built)

- `download.aspx` answers 206 with `Content-Type: text/html` on real tenants. Download responses never infer auth expiry from content type; only 401/403 or a login redirect do.
- `auth::check_session(&Session, &site_url) -> SessionStatus { Valid, Expired, Unknown }` and `Remote::probe()`. Only `Expired` rejects a session; `Unknown` (e.g. 403 on a restricted site) keeps it. Probes go to the link's own site, not the tenant root.
- On `AuthExpired` for one file the engine probes the session: still `Valid` ⇒ that file fails with 403 and the job continues; otherwise the job pauses.
- Listing, resolve and stat go through `remote::RetryPolicy` (honours `Retry-After`, bounded backoff).
- `<data_local_dir>/jobs/<key>/lock` is held (`File::try_lock`) from plan until the job ends; a second process gets `Error::DestinationBusy`. Before rename, recorded ranges must cover the whole file.
- Plan-time skips are reported only as counts on `Event::Planned { skipped, skipped_bytes }`.
- The Edge/Chrome fallback talks CDP over `--remote-debugging-pipe` / `--remote-debugging-io-pipes`; no TCP port is opened.

### Job state outside the destination (as built)

- Module `appdirs`: `data_dir()` (`ProjectDirs::from("", "", "AmpSync").data_local_dir()`, Windows `%LOCALAPPDATA%\AmpSync\data`; the env var `AMPSYNC_DATA_DIR` replaces it), `config_dir()`, `webview_cache_dir()`, `job_key(dest)`, `job_dir(data_dir, dest)`. A job directory holds `state.db`, `lock` and `dest.txt` (the destination path, for humans).
- `StateDb::open(dest)` resolves the job directory; `StateDb::open_in(Some(data_dir), dest)` and `StateDb::open_at(state_dir)` are for callers and tests that must not touch the real app data. `Tuning::data_dir` does the same for the engine; the integration tests set it to a temporary directory.
- Migration: a `<dest>/.ampsync/state.db` from older builds is moved to the job directory on first open and the old folder is removed when empty.
- Part files stay next to their target (`<name>.ampsync-part`, same volume, atomic rename). When a job ends without being cancelled, no part file is left in the folders it covers, except the part file of a failed download with recorded ranges (resumable; the next successful run removes it).
- No state record for a file: plan treats a local file as `SkipUnchanged` when its size equals the remote size and its mtime equals the remote `modified` (within 2 s; the engine sets the mtime after the rename) and records it as `VerifiedBy::SizeAndMtime`. A copied or moved destination therefore skips everything.
- `purge::purge_all() -> Result<PurgeReport, Error>` (for uninstall and "sign out of everything") deletes every keychain session and the host index, the config dir, the data dir (job state, `signin-profile`, `queue.json`, `update-check.json`) and the desktop WebView cache `<local data>/io.github.ampsync.desktop`. Best effort, symlinks are never followed, download destinations are never touched. `purge_with(&PurgeTargets, &dyn SessionStore)` takes injected locations for tests.

## `ampsync-mcp`

Library used by `ampsync mcp` (CLI feature `mcp`, on by default, independent of `webview`) and by `ampsync-desktop --mcp` and the desktop bridge server. Modules: `protocol` (JSON-RPC shapes, version negotiation), `server` (`serve(reader, writer, backend)`: one reader, one writer task, one task per request, `notifications/cancelled` aborts, progress notifications), `tools` (hand-written JSON Schemas, annotations, dispatch), `backend` (the `Backend` trait and its plain result structs), `standalone` (engine in process; `StandaloneConfig` injects store, settings, tuning, origin and sign-in for tests), `jobs` (rolling job snapshot), `safety` (`check_dest`, D31). The bridge (D29) is `bridge`: protocol v1 (`ToApp { id, call: Call }`, `FromApp::{Reply, Progress}`, `Outcome`), `encode_frame` / `read_frame` (8 MiB cap), `serve_connection(reader, writer, backend, app_version)` for the app's side and `BridgeBackend` (a `Backend` that forwards over a `Connector`; `IpcConnector` is the per-user pipe or socket) for the MCP process, with `connect_bridge(wait)` in the crate root.

- `initialize` echoes the client's `protocolVersion` when it is one of `2025-11-25`, `2025-06-18`, `2025-03-26`, else answers with the newest. Other requests before it fail with -32600, except `ping`.
- `tools/call` results carry `content` (a summary, then the data as JSON for clients that show only text), `structuredContent` and `isError`. Tool-level failures are `isError` results; unknown tools and bad arguments are -32602.
- Standalone jobs: states `planning`, `running`, `paused`, `needs_sign_in`, `disk_full`, `finished`, `failed`, `cancelled`. `disk_full` resumes by itself through `space::DiskWait`; `needs_sign_in` resumes after `sign_in` succeeds for that host. At most 3 running jobs; two jobs never share a destination.
- Desktop jobs (through the bridge): the job id is the queue item id. The desktop `AppBackend` (`apps/desktop/src-tauri/src/mcp_bridge.rs`) maps queue statuses onto the same states: `awaiting_approval` is `pending_approval`, `queued` and `preparing` are `planning`, `needs_space` is `disk_full`, `done` is `finished`, and `denied` is `denied` (a terminal state only the desktop reports). `list_folder` and `plan_download` reuse the standalone implementation fed with the app's session store and settings. `start_download` checks `dest` against `mcp_roots()` (D31; `dest` is the final folder, nothing is appended), plans (up to 40 s; a bigger folder is queued without an estimate), refuses a destination another unfinished job uses, allows at most 5 waiting approvals and 20 unfinished AI jobs, and enqueues an item with `origin: { kind: "ai", client }`. With `mcp_confirm_downloads` on (and something to download) the item is `AwaitingApproval`: the runner skips it, the app emits the Tauri event `ai-approval` and raises the window, and the commands `ai_approval_pending` and `ai_approval_answer(id, "allow" | "always" | "deny")` settle it (`always` also turns `mcp_confirm_downloads` off). `sign_in` runs the Sign-ins view's `auto` path in the background and answers `waiting_for_user`. Progress comes from the queue's job events, shown at most once a second. `wait_for_job` waits at most as long as asked. Queue files without `origin` load as `user`.

## `ampsync-cli`

```
ampsync login <url> [--method webview|edge|chrome|paste]
ampsync logout <host>
ampsync sessions
ampsync ls <url> [--depth N]
ampsync get <url> <dest> [--include GLOB]... [--exclude GLOB]... [--parallel N]
                         [--limit RATE] [--redownload] [--prune] [--ignore-space] [--yes] [--json]
ampsync purge [--yes]          # delete all sign-ins, settings and app data; downloads are kept
```
Exit codes: 0 ok, 1 error, 2 usage, 3 auth expired (rerun resumes), 4 some files failed. `--json` emits one `Event` per line for scripting.

`get` v1.1 behaviour (D21, D22): after planning it compares `Plan.bytes_needed + 1 GiB` with `free_space(dest)` and refuses with exit 1 and the shortfall unless `--ignore-space`; `--parallel N` sets `auto_tune = false` (there is no `--auto`; omitting `--parallel` is automatic). On `Event::DiskFull` the job is already paused: the CLI re-checks `free_space` every 15 s (and on Enter at a terminal) and calls `resume()` when the rest fits plus the margin, or at least 1 GiB more is free than when the disk filled up; free space that never grew does not retry by itself. The same loop runs under `--json`, which passes every event through unchanged; `range_done` is only ever printed there. The CLI's webview sign-in uses `wry`/`tao` directly behind a `webview` cargo feature (on by default) so headless builds can opt out.

## `ampsync-desktop`

Tauri 2 commands mirror the engine (`resolve`, `plan`, `enqueue`, `pause`, `resume`, `cancel`, `sign_in`, `sign_out`, `sessions`, `get_settings`, `set_settings`, `contributors`), plus `parse_link` and `disk_space` (below). Engine events are forwarded to the frontend as Tauri events. A queue runs jobs one at a time. The frontend has the views Transfers, New download, Sign-ins, Settings, About, plus the first-run walkthrough (steps defined as data: target selector, view to show, title, body), skippable at any step and replayable from Settings.

### Desktop additions in v1.1

- `plan` returns `PlanTree` as flat parallel arrays (`names`, `parents`, `dirs`, `sizes`, `modified`). `modified` is the last-modified time of each file in unix seconds (0 for folders), so the picker's date filter runs in the frontend with no extra requests.
- `parse_link(text) -> ParsedLinkInfo { host, kind, link }` classifies pasted, dropped or clipboard text (Safe Links wrappers removed, the first SharePoint folder link in running text) and fails with a short plain message for anything else. The frontend never guesses what a string is.
- `disk_space(dest) -> { free, volume }` (D21) wraps `ampsync_core::free_space`, which walks up to the nearest existing parent, and names the volume for people: a drive letter (`D:`) or share on Windows, the mount point from `/proc/self/mountinfo` on Linux. It makes no network call and runs on a blocking thread, since a disconnected network drive can stall. The picker compares `free` with the selection's size plus a 1 GB margin (the plan's `bytes_needed` is only known once a job starts, so the picker uses selected bytes and the real need can be lower when files are skipped); the Transfers banner polls it while a job waits for space.
- Queue items sent to the frontend (`queue-changed`, `get_queue`) are `QueueItemView`: the job's `spec` without `files` (D20), plus `spec.file_count`. A 100k-file selection makes `files` megabytes, which the frontend never needs. `queue.json` still holds the full list, so a restart resumes, and is rewritten only when what a restart would see changes (a fingerprint of the persisted statuses and fields); moves between preparing, running, needs-sign-in and needs-space all restore as queued and cause no write.
- `ItemStatus::NeedsSpace` (`needs_space`) is set on `Event::DiskFull` and left on `Resumed`; `Paused` does not overwrite it. A restart restores it as queued.
- Frontend events: `lanes_changed` marks the speed chart and sets the lane count shown (the job starts at 4 under auto-tuning with no event; lane slots 0 to 15 are stable). `range_done` and `file_started.done_ranges` feed per-file range maps (`core/fillmap.ts`, plain typed arrays kept outside Svelte's reactivity); a second `file_started` for a path restarts its map; the map redraws once per animation frame however many events arrived. The range size is taken from the settings and corrected by the first `range_done` count (double range size after the request budget was hit).

Desktop extras (v1.1): the taskbar progress bar and a tray progress ring (progress.rs, redrawn at most every 2 s); opt-in notifications decided by a pure function ( On Windows, toasts are shown directly under the bundle identifier as AppUserModelID, registered per user under `HKCU\Software\Classes\AppUserModelId` before the first toast (the portable exe has no shortcut to carry it, and the plugin falls back to PowerShell's ID for `target\release` builds); `purge_all` removes the key.
otify.rs, D23: window unfocused, user opted in, only finished / failed / sign-in needed); and the startup splash (D25): the main window is created hidden, index.html paints the splash, splash_info reports the mode, the sign-in check state and the credit line from the build-time contributor list, and show_window (or a 5 s fallback timer) shows the window.

## Testing

- Unit tests in every core module.
- Integration tests run the engine against a mock SharePoint server (`wiremock` or an `axum` fake) that supports both remote APIs, Range requests, 429 with `Retry-After`, auth expiry mid-job, eTag change mid-job, and corrupted bytes.
- CI on pull requests only: `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test` on `windows-latest` and `ubuntu-24.04`.
- Release workflow on `v*` tags only (D17).
