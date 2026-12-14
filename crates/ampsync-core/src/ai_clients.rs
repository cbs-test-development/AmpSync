//! Registering AmpSync's MCP server with AI assistants (D30): Claude Code, Codex and Claude Desktop.
//!
//! The registered command is `<AmpSync exe> --mcp` (`$APPIMAGE` on an AppImage). Per client:
//!
//! - **Claude Code**: only through its own CLI (`claude mcp add/remove --scope user`); its
//!   `~/.claude.json` is large and rewritten often, so AmpSync never writes it. The status is read
//!   from that file (read-only): the top-level `mcpServers.ampsync` is exactly where the CLI puts a
//!   user-scope server. Without `claude` on PATH the card shows the command to copy ([`Status::Manual`]).
//! - **Codex**: `codex mcp add/remove` when the CLI is on PATH, else a text edit of
//!   `~/.codex/config.toml` ([`edit_codex_toml`]) that touches only the `[mcp_servers.ampsync]`
//!   table and its subtables and leaves every other byte alone (no `toml_edit` is available).
//! - **Claude Desktop**: the `mcpServers.ampsync` key of `claude_desktop_config.json`
//!   ([`edit_desktop_json`]); every other key keeps its value and order (serde_json
//!   `preserve_order`), though the file is re-indented to two spaces.
//!
//! Every file edit saves the original once as `<file>.ampsync-bak` (never overwritten, so the
//! user's own version survives repeated edits) and writes atomically (temp file, then rename).
//! Programs run without a console window, with a timeout, through the injectable [`Runner`].
//!
//! Everything takes an [`Env`] (home, config locations, PATH, the exe), so tests use temp
//! directories and never touch the real configuration.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Map, Value, json};

/// The server's name in every client's configuration.
pub const SERVER_NAME: &str = "ampsync";
/// The only argument of the registered command.
pub const SERVER_ARG: &str = "--mcp";
/// How long a client's CLI may take.
pub const CLI_TIMEOUT: Duration = Duration::from_secs(20);
/// Suffix of the saved copy made before an edit.
pub const BACKUP_SUFFIX: &str = ".ampsync-bak";

// ----- clients and status -----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Client {
    ClaudeCode,
    Codex,
    ClaudeDesktop,
}

impl Client {
    pub const ALL: [Client; 3] = [Client::ClaudeCode, Client::Codex, Client::ClaudeDesktop];

    pub fn id(self) -> &'static str {
        match self {
            Client::ClaudeCode => "claude-code",
            Client::Codex => "codex",
            Client::ClaudeDesktop => "claude-desktop",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Client::ClaudeCode => "Claude Code",
            Client::Codex => "Codex",
            Client::ClaudeDesktop => "Claude Desktop",
        }
    }

    pub fn from_id(id: &str) -> Option<Client> {
        Client::ALL.into_iter().find(|c| c.id() == id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    NotInstalled,
    NotConnected,
    Connected,
    /// An entry exists but does not start this copy of AmpSync (moved, deleted, other arguments).
    NeedsRepair,
    /// Claude Code is installed but `claude` is not on PATH: the user runs the command by hand.
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ClientStatus {
    pub id: &'static str,
    pub name: &'static str,
    pub status: Status,
    /// Why, in plain words (what the entry points to, what was not found). May be empty.
    pub detail: String,
    /// A command for the user to run themselves, when AmpSync cannot (`claude` not on PATH).
    pub manual_command: Option<String>,
}

// ----- environment -----

/// Where everything lives. [`Env::from_system`] reads the real machine; tests build their own.
#[derive(Debug, Clone)]
pub struct Env {
    pub home: PathBuf,
    /// `~/.claude.json` (or `$CLAUDE_CONFIG_DIR/.claude.json`). Only ever read.
    pub claude_json: PathBuf,
    /// `~/.codex/config.toml` (or `$CODEX_HOME/config.toml`).
    pub codex_config: PathBuf,
    /// Candidate folders of Claude Desktop's settings, best guess first.
    pub desktop_dirs: Vec<PathBuf>,
    /// Folders searched for the CLIs, in order.
    pub path_dirs: Vec<PathBuf>,
    /// Extensions tried after a bare name (`""` first on Unix; `.exe .cmd .bat .ps1` on Windows).
    pub pathext: Vec<String>,
    /// The program the clients are told to start.
    pub exe: PathBuf,
}

/// The program to register: `$APPIMAGE` when set (the mounted path of an AppImage disappears with
/// the process), else this executable.
pub fn registered_exe() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(p));
    }
    std::env::current_exe().ok().map(strip_verbatim)
}

fn strip_verbatim(p: PathBuf) -> PathBuf {
    let s = p.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => p,
    }
}

impl Env {
    /// The real machine, with `exe` as the program to register.
    pub fn from_system(exe: PathBuf) -> Option<Env> {
        let dirs = directories::BaseDirs::new()?;
        let home = dirs.home_dir().to_path_buf();
        let env_dir = |name: &str| {
            std::env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };

        let claude_json = env_dir("CLAUDE_CONFIG_DIR")
            .map_or_else(|| home.join(".claude.json"), |d| d.join(".claude.json"));
        let codex_config = env_dir("CODEX_HOME")
            .unwrap_or_else(|| home.join(".codex"))
            .join("config.toml");

        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut desktop_dirs = vec![dirs.config_dir().join("Claude")];
        #[cfg(windows)]
        if let Some(local) = env_dir("LOCALAPPDATA")
            && let Ok(rd) = std::fs::read_dir(local.join("Packages"))
        {
            // The Microsoft Store build keeps its settings inside the package's virtual AppData.
            for e in rd.flatten() {
                if e.file_name().to_string_lossy().starts_with("Claude_") {
                    desktop_dirs.push(e.path().join("LocalCache").join("Roaming").join("Claude"));
                }
            }
        }

        let mut path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
            .map(|p| {
                std::env::split_paths(&p)
                    .filter(|d| !d.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        // Where the installers put the CLIs, for a GUI app started with a short PATH.
        path_dirs.push(home.join(".local").join("bin"));
        path_dirs.push(home.join(".claude").join("local"));
        path_dirs.push(home.join(".npm-global").join("bin"));
        if let Some(appdata) = env_dir("APPDATA") {
            path_dirs.push(appdata.join("npm"));
        }

        let pathext = if cfg!(windows) {
            [".exe", ".cmd", ".bat", ".ps1"].map(String::from).to_vec()
        } else {
            vec![String::new()]
        };
        Some(Env {
            home,
            claude_json,
            codex_config,
            desktop_dirs,
            path_dirs,
            pathext,
            exe,
        })
    }

    /// An environment rooted in one directory (tests): nothing on PATH, no extensions.
    pub fn rooted(home: &Path, exe: PathBuf) -> Env {
        Env {
            home: home.to_path_buf(),
            claude_json: home.join(".claude.json"),
            codex_config: home.join(".codex").join("config.toml"),
            desktop_dirs: vec![home.join(".config").join("Claude")],
            path_dirs: Vec::new(),
            pathext: if cfg!(windows) {
                vec![".exe".into(), ".cmd".into()]
            } else {
                vec![String::new()]
            },
            exe,
        }
    }

    /// A CLI on PATH, by bare name.
    pub fn which(&self, name: &str) -> Option<PathBuf> {
        for dir in &self.path_dirs {
            for ext in &self.pathext {
                let candidate = dir.join(format!("{name}{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    fn codex_dir(&self) -> Option<&Path> {
        self.codex_config.parent()
    }

    /// Claude Desktop's settings folder: the one that holds the file, else one that exists, else
    /// the first guess.
    pub fn desktop_dir(&self) -> PathBuf {
        let file = |d: &&PathBuf| d.join(DESKTOP_FILE).is_file();
        self.desktop_dirs
            .iter()
            .find(file)
            .or_else(|| self.desktop_dirs.iter().find(|d| d.is_dir()))
            .or_else(|| self.desktop_dirs.first())
            .cloned()
            .unwrap_or_else(|| self.home.join(".config").join("Claude"))
    }

    pub fn desktop_config(&self) -> PathBuf {
        self.desktop_dir().join(DESKTOP_FILE)
    }

    fn desktop_installed(&self) -> bool {
        self.desktop_dirs.iter().any(|d| d.is_dir())
    }

    /// `<exe> --mcp` as the user would type it.
    pub fn command_line(&self) -> String {
        format!("{} {SERVER_ARG}", quote(&self.exe.to_string_lossy()))
    }

    /// The command to run by hand when `claude` is not on PATH.
    pub fn claude_add_command(&self) -> String {
        format!(
            "claude mcp add --scope user {SERVER_NAME} -- {}",
            self.command_line()
        )
    }
}

const DESKTOP_FILE: &str = "claude_desktop_config.json";

fn quote(s: &str) -> String {
    if s.contains(' ') || s.contains('\t') {
        format!("\"{s}\"")
    } else {
        s.to_string()
    }
}

// ----- running programs -----

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

/// Runs a client's CLI. [`SystemRunner`] is the real one; tests inject a fake.
pub trait Runner: Send + Sync {
    fn run(&self, program: &Path, args: &[String]) -> Result<Output, String>;
}

/// Runs the program with no console window and no stdin, killed after [`CLI_TIMEOUT`].
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, program: &Path, args: &[String]) -> Result<Output, String> {
        let is_ps1 = program.extension().is_some_and(|e| e.eq_ignore_ascii_case("ps1"));
        let mut cmd = if is_ps1 {
            let mut c = Command::new("powershell.exe");
            c.args(["-NoProfile", "-NonInteractive", "-File"]).arg(program);
            c
        } else {
            Command::new(program)
        };
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not start {}: {e}", program.display()))?;
        let drain = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut p) = pipe {
                    let _ = p.read_to_end(&mut buf);
                }
                String::from_utf8_lossy(&buf).into_owned()
            })
        };
        let out = drain(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let err = drain(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let deadline = Instant::now() + CLI_TIMEOUT;
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "{} did not finish within {} seconds",
                        program.display(),
                        CLI_TIMEOUT.as_secs()
                    ));
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(40)),
                Err(e) => return Err(e.to_string()),
            }
        };
        Ok(Output {
            ok: status.success(),
            stdout: out.join().unwrap_or_default(),
            stderr: err.join().unwrap_or_default(),
        })
    }
}

fn failure(what: &str, out: &Output) -> String {
    let text = if out.stderr.trim().is_empty() {
        &out.stdout
    } else {
        &out.stderr
    };
    let text: String = text.trim().chars().take(400).collect();
    if text.is_empty() {
        format!("{what} failed.")
    } else {
        format!("{what} failed: {text}")
    }
}

// ----- entries -----

/// What a client's configuration holds under the name `ampsync`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Entry {
    Absent,
    /// Starts this copy of AmpSync.
    Ours,
    /// Present but not usable as is; the text says why.
    Stale(String),
}

fn same_path(a: &str, b: &Path) -> bool {
    let norm = |s: &str| {
        let s = s.trim().trim_matches('"').replace('/', "\\");
        if cfg!(windows) {
            s.to_lowercase()
        } else {
            s.replace('\\', "/")
        }
    };
    norm(a) == norm(&b.to_string_lossy())
}

fn judge(env: &Env, command: Option<&str>, args: &[String]) -> Entry {
    let Some(command) = command.filter(|c| !c.is_empty()) else {
        return Entry::Stale("The entry has no command.".into());
    };
    if !Path::new(command).exists() {
        return Entry::Stale(format!("Points to {command}, which no longer exists."));
    }
    if !same_path(command, &env.exe) {
        return Entry::Stale(format!(
            "Points to {command}, not this copy of AmpSync ({}).",
            env.exe.display()
        ));
    }
    if args != [SERVER_ARG] {
        return Entry::Stale(format!("Started with different arguments than {SERVER_ARG}."));
    }
    Entry::Ours
}

fn json_entry(env: &Env, server: Option<&Value>) -> Entry {
    let Some(server) = server else {
        return Entry::Absent;
    };
    let command = server.get("command").and_then(Value::as_str);
    let args: Vec<String> = server
        .get("args")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default();
    judge(env, command, &args)
}

fn read_json(path: &Path) -> Result<Option<Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let text = text.trim_start_matches('\u{feff}');
            if text.trim().is_empty() {
                return Ok(Some(Value::Object(Map::new())));
            }
            serde_json::from_str(text)
                .map(Some)
                .map_err(|e| format!("{} is not valid JSON ({e}).", path.display()))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn claude_code_entry(env: &Env) -> Result<Entry, String> {
    // Read-only: the top-level `mcpServers` is where `--scope user` entries live.
    let Some(root) = read_json(&env.claude_json)? else {
        return Ok(Entry::Absent);
    };
    Ok(json_entry(
        env,
        root.get("mcpServers").and_then(|m| m.get(SERVER_NAME)),
    ))
}

fn desktop_entry(env: &Env) -> Result<Entry, String> {
    let Some(root) = read_json(&env.desktop_config())? else {
        return Ok(Entry::Absent);
    };
    Ok(json_entry(
        env,
        root.get("mcpServers").and_then(|m| m.get(SERVER_NAME)),
    ))
}

fn codex_entry(env: &Env) -> Result<Entry, String> {
    let text = match std::fs::read_to_string(&env.codex_config) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Entry::Absent),
        Err(e) => return Err(format!("{}: {e}", env.codex_config.display())),
    };
    let table: toml::Table =
        toml::from_str(&text).map_err(|_| format!("{} is not valid TOML.", env.codex_config.display()))?;
    let Some(server) = table
        .get("mcp_servers")
        .and_then(|m| m.get(SERVER_NAME))
        .and_then(|s| s.as_table())
    else {
        return Ok(Entry::Absent);
    };
    let command = server.get("command").and_then(|v| v.as_str());
    let args: Vec<String> = server
        .get("args")
        .and_then(|a| a.as_array())
        .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
        .unwrap_or_default();
    Ok(judge(env, command, &args))
}

fn entry_of(env: &Env, client: Client) -> Result<Entry, String> {
    match client {
        Client::ClaudeCode => claude_code_entry(env),
        Client::Codex => codex_entry(env),
        Client::ClaudeDesktop => desktop_entry(env),
    }
}

// ----- status -----

/// The state of one client. Read-only: runs nothing and writes nothing.
pub fn status(env: &Env, client: Client) -> ClientStatus {
    let make = |status, detail: String, manual_command| ClientStatus {
        id: client.id(),
        name: client.name(),
        status,
        detail,
        manual_command,
    };
    let (installed, cli_missing) = match client {
        Client::ClaudeCode => {
            let cli = env.which("claude").is_some();
            (cli || env.claude_json.exists(), !cli)
        }
        Client::Codex => (
            env.which("codex").is_some() || env.codex_dir().is_some_and(Path::is_dir),
            false,
        ),
        Client::ClaudeDesktop => (env.desktop_installed(), false),
    };
    if !installed {
        return make(
            Status::NotInstalled,
            format!("{} was not found on this computer.", client.name()),
            None,
        );
    }
    // Without the `claude` command, Claude Code cannot be set up by AmpSync: show the command.
    let manual = (client == Client::ClaudeCode && cli_missing).then(|| env.claude_add_command());
    match entry_of(env, client) {
        Ok(Entry::Ours) => make(Status::Connected, String::new(), None),
        Ok(Entry::Stale(why)) => make(Status::NeedsRepair, why, manual),
        Ok(Entry::Absent) if manual.is_some() => make(
            Status::Manual,
            "AmpSync could not find the claude command.".into(),
            manual,
        ),
        Ok(Entry::Absent) => make(Status::NotConnected, String::new(), None),
        Err(e) => make(Status::NotConnected, e, manual),
    }
}

pub fn status_all(env: &Env) -> Vec<ClientStatus> {
    Client::ALL.into_iter().map(|c| status(env, c)).collect()
}

// ----- connect and disconnect -----

fn exe_arg(env: &Env) -> String {
    env.exe.to_string_lossy().into_owned()
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_string()).collect()
}

/// Register AmpSync with `client` (also repairs a stale entry). Returns the new status.
pub fn connect(env: &Env, runner: &dyn Runner, client: Client) -> Result<ClientStatus, String> {
    let before = entry_of(env, client).unwrap_or(Entry::Absent);
    if before == Entry::Ours {
        return Ok(status(env, client));
    }
    match client {
        Client::ClaudeCode => {
            let Some(cli) = env.which("claude") else {
                return Err(format!(
                    "AmpSync could not find the claude command. Run this in a terminal instead: {}",
                    env.claude_add_command()
                ));
            };
            if before != Entry::Absent {
                // Repair: the CLI refuses to add over an existing entry.
                let _ = runner.run(&cli, &args(&["mcp", "remove", "--scope", "user", SERVER_NAME]));
            }
            let mut a = args(&["mcp", "add", "--scope", "user", SERVER_NAME, "--"]);
            a.extend([exe_arg(env), SERVER_ARG.to_string()]);
            let out = runner.run(&cli, &a)?;
            if !out.ok {
                return Err(failure("claude mcp add", &out));
            }
        }
        Client::Codex => {
            if let Some(cli) = env.which("codex") {
                if before != Entry::Absent {
                    let _ = runner.run(&cli, &args(&["mcp", "remove", SERVER_NAME]));
                }
                let mut a = args(&["mcp", "add", SERVER_NAME, "--"]);
                a.extend([exe_arg(env), SERVER_ARG.to_string()]);
                let out = runner.run(&cli, &a)?;
                if !out.ok {
                    return Err(failure("codex mcp add", &out));
                }
            } else {
                let old = read_text(&env.codex_config)?;
                let new = edit_codex_toml(&old, Some(&exe_arg(env)))?;
                write_with_backup(&env.codex_config, &old, &new)?;
            }
        }
        Client::ClaudeDesktop => {
            let path = env.desktop_config();
            let old = read_text(&path)?;
            let new = edit_desktop_json(&old, Some(&exe_arg(env)))?;
            write_with_backup(&path, &old, &new)?;
        }
    }
    let after = status(env, client);
    if after.status == Status::Connected {
        Ok(after)
    } else {
        Err(format!(
            "{} was asked to add AmpSync, but the entry is not there afterwards. {}",
            client.name(),
            after.detail
        )
        .trim()
        .to_string())
    }
}

/// Remove AmpSync's entry from `client`. A client that has no entry is left alone.
pub fn disconnect(env: &Env, runner: &dyn Runner, client: Client) -> Result<ClientStatus, String> {
    if matches!(entry_of(env, client), Ok(Entry::Absent)) {
        return Ok(status(env, client));
    }
    match client {
        Client::ClaudeCode => {
            let Some(cli) = env.which("claude") else {
                return Err(format!(
                    "AmpSync could not find the claude command. Run this in a terminal instead: claude mcp remove --scope user {SERVER_NAME}"
                ));
            };
            let out = runner.run(&cli, &args(&["mcp", "remove", "--scope", "user", SERVER_NAME]))?;
            if !out.ok {
                return Err(failure("claude mcp remove", &out));
            }
        }
        Client::Codex => {
            if let Some(cli) = env.which("codex") {
                let out = runner.run(&cli, &args(&["mcp", "remove", SERVER_NAME]))?;
                if !out.ok {
                    return Err(failure("codex mcp remove", &out));
                }
            } else {
                let old = read_text(&env.codex_config)?;
                let new = edit_codex_toml(&old, None)?;
                write_with_backup(&env.codex_config, &old, &new)?;
            }
        }
        Client::ClaudeDesktop => {
            let path = env.desktop_config();
            let old = read_text(&path)?;
            let new = edit_desktop_json(&old, None)?;
            write_with_backup(&path, &old, &new)?;
        }
    }
    Ok(status(env, client))
}

/// Remove AmpSync from every client that has an entry (uninstall, "remove all data"). Best
/// effort: returns what could not be done, as readable text.
pub fn remove_all(env: &Env, runner: &dyn Runner) -> Vec<String> {
    let mut errors = Vec::new();
    for client in Client::ALL {
        match entry_of(env, client) {
            Ok(Entry::Absent) => {}
            // Unreadable configuration (invalid JSON or TOML): leave it alone, say so.
            Err(e) => errors.push(format!("{}: {e}", client.name())),
            Ok(_) => {
                if let Err(e) = disconnect(env, runner, client) {
                    errors.push(format!("{}: {e}", client.name()));
                }
            }
        }
    }
    errors
}

// ----- file edits -----

fn read_text(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Write `new` over `path` atomically, after saving `old` as `<path>.ampsync-bak` (only when no
/// such copy exists yet). Does nothing when nothing changed.
pub fn write_with_backup(path: &Path, old: &str, new: &str) -> Result<(), String> {
    if old == new {
        return Ok(());
    }
    let ctx = |e: io::Error| format!("{}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(ctx)?;
    }
    if path.exists() {
        let mut bak = path.as_os_str().to_owned();
        bak.push(BACKUP_SUFFIX);
        let bak = PathBuf::from(bak);
        if !bak.exists() {
            std::fs::copy(path, &bak).map_err(|e| format!("could not save {}: {e}", bak.display()))?;
        }
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".ampsync-tmp");
    let tmp = PathBuf::from(tmp);
    let result = std::fs::write(&tmp, new).and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(ctx(e));
    }
    Ok(())
}

/// Set (`Some(command)`) or remove (`None`) `mcpServers.ampsync` in a Claude Desktop config text.
/// An empty text counts as `{}`. Other keys keep their values and order.
pub fn edit_desktop_json(text: &str, command: Option<&str>) -> Result<String, String> {
    let body = text.trim_start_matches('\u{feff}');
    let mut root: Value = if body.trim().is_empty() {
        Value::Object(Map::new())
    } else {
        serde_json::from_str(body).map_err(|e| {
            format!("Claude Desktop's settings file is not valid JSON ({e}); fix or delete it first.")
        })?
    };
    let Some(obj) = root.as_object_mut() else {
        return Err("Claude Desktop's settings file is not a JSON object.".into());
    };
    match command {
        Some(cmd) => {
            let servers = obj
                .entry("mcpServers")
                .or_insert_with(|| Value::Object(Map::new()));
            if servers.is_null() {
                *servers = Value::Object(Map::new());
            }
            let Some(servers) = servers.as_object_mut() else {
                return Err("`mcpServers` in Claude Desktop's settings file is not an object.".into());
            };
            servers.insert(
                SERVER_NAME.into(),
                json!({ "command": cmd, "args": [SERVER_ARG] }),
            );
        }
        None => {
            if let Some(servers) = obj.get_mut("mcpServers").and_then(Value::as_object_mut) {
                servers.shift_remove(SERVER_NAME);
            }
        }
    }
    let mut out = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    out.push('\n');
    Ok(out)
}

// ----- Codex config.toml: a text edit of one table -----

struct Line<'a> {
    raw: &'a str,
    /// The key path when this line is a `[table]` or `[[array]]` header.
    header: Option<Vec<String>>,
}

/// Split into lines and find the table headers, ignoring anything that only looks like one
/// (inside multi-line strings or arrays).
fn scan(text: &str) -> Vec<Line<'_>> {
    let mut lines = Vec::new();
    let mut ml: Option<&'static str> = None;
    let mut depth = 0i32;
    for raw in text.split_inclusive('\n') {
        let body = raw.trim_end_matches(['\r', '\n']);
        let mut header = None;
        if ml.is_none() && depth == 0 {
            let t = body.trim_start_matches('\u{feff}').trim_start();
            if t.starts_with('[') {
                header = parse_header(t);
            }
        }
        if header.is_none() {
            track_values(body, &mut ml, &mut depth);
        }
        lines.push(Line { raw, header });
    }
    lines
}

fn track_values(body: &str, ml: &mut Option<&'static str>, depth: &mut i32) {
    let b: Vec<char> = body.chars().collect();
    let at = |i: usize, s: &str| s.chars().enumerate().all(|(k, c)| b.get(i + k) == Some(&c));
    let mut i = 0;
    while i < b.len() {
        if let Some(d) = *ml {
            if at(i, d) {
                *ml = None;
                i += 3;
            } else if d == "\"\"\"" && b[i] == '\\' {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        match b[i] {
            '#' => break,
            '"' if at(i, "\"\"\"") => {
                *ml = Some("\"\"\"");
                i += 3;
            }
            '\'' if at(i, "'''") => {
                *ml = Some("'''");
                i += 3;
            }
            '"' => {
                i += 1;
                while i < b.len() && b[i] != '"' {
                    i += if b[i] == '\\' { 2 } else { 1 };
                }
                i += 1;
            }
            '\'' => {
                i += 1;
                while i < b.len() && b[i] != '\'' {
                    i += 1;
                }
                i += 1;
            }
            '[' | '{' => {
                *depth += 1;
                i += 1;
            }
            ']' | '}' => {
                *depth = (*depth - 1).max(0);
                i += 1;
            }
            _ => i += 1,
        }
    }
}

/// `[a.b."c d"]` or `[[a.b]]` (nothing but a comment after it) as its key parts.
fn parse_header(t: &str) -> Option<Vec<String>> {
    let b: Vec<char> = t.chars().collect();
    let double = b.get(1) == Some(&'[');
    let mut i = if double { 2 } else { 1 };
    let mut parts = Vec::new();
    loop {
        while b.get(i).is_some_and(|c| *c == ' ' || *c == '\t') {
            i += 1;
        }
        let mut part = String::new();
        match b.get(i)? {
            '"' => {
                i += 1;
                loop {
                    match *b.get(i)? {
                        '"' => break,
                        '\\' => {
                            part.push(*b.get(i + 1)?);
                            i += 2;
                        }
                        c => {
                            part.push(c);
                            i += 1;
                        }
                    }
                }
                i += 1;
            }
            '\'' => {
                i += 1;
                while *b.get(i)? != '\'' {
                    part.push(b[i]);
                    i += 1;
                }
                i += 1;
            }
            c if c.is_ascii_alphanumeric() || *c == '_' || *c == '-' => {
                while b
                    .get(i)
                    .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                {
                    part.push(b[i]);
                    i += 1;
                }
            }
            _ => return None,
        }
        parts.push(part);
        while b.get(i).is_some_and(|c| *c == ' ' || *c == '\t') {
            i += 1;
        }
        match b.get(i)? {
            '.' => i += 1,
            ']' => {
                i += 1;
                if double {
                    if b.get(i) != Some(&']') {
                        return None;
                    }
                    i += 1;
                }
                break;
            }
            _ => return None,
        }
    }
    let rest: String = b[i..].iter().collect();
    let rest = rest.trim();
    (rest.is_empty() || rest.starts_with('#')).then_some(parts)
}

fn toml_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn is_ours(path: &[String]) -> bool {
    path.len() >= 2 && path[0] == "mcp_servers" && path[1] == SERVER_NAME
}

/// Add or replace (`Some(command)`) or remove (`None`) the `[mcp_servers.ampsync]` table of a
/// Codex `config.toml`, with its subtables. Every other byte stays as it is. The result is parsed
/// to check that exactly that entry changed; anything unexpected returns an error and the caller
/// writes nothing.
pub fn edit_codex_toml(text: &str, command: Option<&str>) -> Result<String, String> {
    let before: toml::Table = toml::from_str(text)
        .map_err(|_| "Codex's config.toml is not valid TOML; fix it first.".to_string())?;
    let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let section = command.map(|cmd| {
        format!(
            "[mcp_servers.{SERVER_NAME}]{eol}command = {}{eol}args = [{}]{eol}",
            toml_string(cmd),
            toml_string(SERVER_ARG)
        )
    });

    let lines = scan(text);
    let mut out = String::with_capacity(text.len() + 128);
    let mut replaced = false;
    let mut i = 0;
    while i < lines.len() {
        if let Some(h) = lines[i].header.as_deref().filter(|h| is_ours(h)) {
            let mut end = i + 1;
            while end < lines.len() && lines[end].header.is_none() {
                end += 1;
            }
            // The tail of a section (blank lines, comments) usually belongs to what follows it:
            // comments are always kept, blank lines only where the new section takes the place.
            let mut tail = end;
            while tail > i + 1 && {
                let t = lines[tail - 1].raw.trim();
                t.is_empty() || t.starts_with('#')
            } {
                tail -= 1;
            }
            let first_comment = (tail..end).find(|k| lines[*k].raw.trim().starts_with('#'));
            let replacing = section.is_some() && !replaced && h.len() == 2;
            if replacing {
                if i > 0 && !out.ends_with('\n') {
                    out.push_str(eol);
                }
                out.push_str(section.as_deref().unwrap_or_default());
                replaced = true;
            }
            let keep_from = match first_comment {
                Some(k) => Some(k),
                None if replacing => Some(tail),
                None => None,
            };
            if let Some(k) = keep_from {
                for l in &lines[k..end] {
                    out.push_str(l.raw);
                }
            }
            i = end;
            continue;
        }
        out.push_str(lines[i].raw);
        i += 1;
    }
    if let Some(s) = &section
        && !replaced
    {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(eol);
        }
        if !out.is_empty() && !out.ends_with("\n\n") && !out.ends_with("\r\n\r\n") {
            out.push_str(eol);
        }
        out.push_str(s);
    }

    // Safety net: only the ampsync entry may differ, and it must be exactly what was asked for.
    let unusual = || {
        "Codex's config.toml has an unusual layout around [mcp_servers.ampsync]; AmpSync did not change it. Use `codex mcp add` instead."
            .to_string()
    };
    let after: toml::Table = toml::from_str(&out).map_err(|_| unusual())?;
    let strip = |t: &toml::Table| {
        let mut t = t.clone();
        let mut emptied = false;
        if let Some(toml::Value::Table(m)) = t.get_mut("mcp_servers") {
            m.remove(SERVER_NAME);
            emptied = m.is_empty();
        }
        if emptied {
            t.remove("mcp_servers");
        }
        t
    };
    if strip(&before) != strip(&after) {
        return Err(unusual());
    }
    let ours = after.get("mcp_servers").and_then(|m| m.get(SERVER_NAME));
    match command {
        Some(cmd) => {
            let ok = ours.and_then(|s| s.as_table()).is_some_and(|t| {
                t.len() == 2
                    && t.get("command").and_then(|v| v.as_str()) == Some(cmd)
                    && t.get("args")
                        .and_then(|v| v.as_array())
                        .is_some_and(|a| a.len() == 1 && a[0].as_str() == Some(SERVER_ARG))
            });
            if !ok {
                return Err(unusual());
            }
        }
        None if ours.is_some() => return Err(unusual()),
        None => {}
    }
    Ok(out)
}

// ----- tests -----

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    type Handler = Box<dyn Fn(&Path, &[String]) -> Result<Output, String> + Send + Sync>;

    /// Records every call and lets the test simulate the CLI's effect.
    struct Fake {
        calls: Mutex<Vec<Vec<String>>>,
        handler: Handler,
    }

    impl Fake {
        fn new(handler: impl Fn(&Path, &[String]) -> Result<Output, String> + Send + Sync + 'static) -> Fake {
            Fake {
                calls: Mutex::default(),
                handler: Box::new(handler),
            }
        }
        fn ok() -> Fake {
            Fake::new(|_, _| {
                Ok(Output {
                    ok: true,
                    ..Output::default()
                })
            })
        }
        fn calls(&self) -> Vec<Vec<String>> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl Runner for Fake {
        fn run(&self, program: &Path, args: &[String]) -> Result<Output, String> {
            let mut call = vec![program.file_stem().unwrap().to_string_lossy().into_owned()];
            call.extend(args.iter().cloned());
            self.calls.lock().unwrap().push(call);
            (self.handler)(program, args)
        }
    }

    struct Rig {
        _dir: tempfile::TempDir,
        env: Env,
    }

    /// A fake machine: a home, an "AmpSync exe" that exists, and optional CLIs on PATH.
    fn rig(clis: &[&str]) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let bin = dir.path().join("bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let exe = dir.path().join("AmpSync App").join("ampsync-desktop.exe");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"x").unwrap();
        let mut env = Env::rooted(&home, exe);
        env.path_dirs = vec![bin.clone()];
        for c in clis {
            let name = if cfg!(windows) {
                format!("{c}.cmd")
            } else {
                (*c).to_string()
            };
            std::fs::write(bin.join(name), b"x").unwrap();
        }
        Rig { _dir: dir, env }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn claude_json_with(env: &Env, command: &str) {
        let v = json!({
            "numStartups": 3,
            "mcpServers": { "other": { "command": "x" }, "ampsync": { "type": "stdio", "command": command, "args": ["--mcp"], "env": {} } }
        });
        write(&env.claude_json, &v.to_string());
    }

    #[test]
    fn nothing_installed_reports_not_installed() {
        let r = rig(&[]);
        for s in status_all(&r.env) {
            assert_eq!(s.status, Status::NotInstalled, "{}", s.id);
            assert!(s.manual_command.is_none());
        }
    }

    #[test]
    fn claude_code_statuses() {
        let r = rig(&["claude"]);
        let mut st = status(&r.env, Client::ClaudeCode);
        assert_eq!(st.status, Status::NotConnected);

        claude_json_with(&r.env, &r.env.exe.to_string_lossy());
        st = status(&r.env, Client::ClaudeCode);
        assert_eq!(st.status, Status::Connected, "{st:?}");

        claude_json_with(&r.env, "Z:\\gone\\ampsync.exe");
        st = status(&r.env, Client::ClaudeCode);
        assert_eq!(st.status, Status::NeedsRepair);
        assert!(st.detail.contains("no longer exists"), "{}", st.detail);

        // The file exists but the entry points at another existing program.
        let other = r.env.exe.with_file_name("other.exe");
        std::fs::write(&other, b"x").unwrap();
        claude_json_with(&r.env, &other.to_string_lossy());
        assert_eq!(status(&r.env, Client::ClaudeCode).status, Status::NeedsRepair);
    }

    #[test]
    fn claude_code_without_the_cli_is_manual_with_a_command_to_copy() {
        let r = rig(&[]);
        write(&r.env.claude_json, "{}");
        let st = status(&r.env, Client::ClaudeCode);
        assert_eq!(st.status, Status::Manual);
        let cmd = st.manual_command.unwrap();
        assert!(
            cmd.starts_with("claude mcp add --scope user ampsync -- \""),
            "{cmd}"
        );
        assert!(cmd.ends_with("\" --mcp"), "{cmd}");

        let err = connect(&r.env, &Fake::ok(), Client::ClaudeCode).unwrap_err();
        assert!(err.contains("claude mcp add --scope user ampsync"), "{err}");
        // Even connected entries are reported as such without the CLI.
        claude_json_with(&r.env, &r.env.exe.to_string_lossy());
        assert_eq!(status(&r.env, Client::ClaudeCode).status, Status::Connected);
    }

    #[test]
    fn claude_code_connect_runs_the_cli_and_never_writes_its_file() {
        let r = rig(&["claude"]);
        let original = r#"{"numStartups":3}"#;
        write(&r.env.claude_json, original);
        let exe = r.env.exe.to_string_lossy().into_owned();
        let path = r.env.claude_json.clone();
        let exe2 = exe.clone();
        // The fake plays the CLI: it adds the entry the way `claude mcp add` would.
        let fake = Fake::new(move |_, a| {
            if a.get(1).map(String::as_str) == Some("add") {
                claude_json_text(&path, &exe2);
            }
            Ok(Output {
                ok: true,
                ..Output::default()
            })
        });
        let st = connect(&r.env, &fake, Client::ClaudeCode).unwrap();
        assert_eq!(st.status, Status::Connected);
        assert_eq!(
            fake.calls(),
            vec![vec![
                "claude".to_string(),
                "mcp".into(),
                "add".into(),
                "--scope".into(),
                "user".into(),
                "ampsync".into(),
                "--".into(),
                exe,
                "--mcp".into()
            ]]
        );
        // AmpSync itself made no backup and no temp file next to the client's file.
        assert!(
            !r.env
                .claude_json
                .with_file_name(".claude.json.ampsync-bak")
                .exists()
        );
    }

    fn claude_json_text(path: &Path, exe: &str) {
        let v = json!({ "numStartups": 3, "mcpServers": { "ampsync": { "type": "stdio", "command": exe, "args": ["--mcp"] } } });
        std::fs::write(path, v.to_string()).unwrap();
    }

    #[test]
    fn repairing_claude_code_removes_the_stale_entry_first() {
        let r = rig(&["claude"]);
        claude_json_with(&r.env, "Z:\\gone\\ampsync.exe");
        let (path, exe) = (
            r.env.claude_json.clone(),
            r.env.exe.to_string_lossy().into_owned(),
        );
        let fake = Fake::new(move |_, a| {
            match a.get(1).map(String::as_str) {
                Some("remove") => std::fs::write(&path, "{}").unwrap(),
                Some("add") => claude_json_text(&path, &exe),
                _ => {}
            }
            Ok(Output {
                ok: true,
                ..Output::default()
            })
        });
        let st = connect(&r.env, &fake, Client::ClaudeCode).unwrap();
        assert_eq!(st.status, Status::Connected);
        let verbs: Vec<String> = fake.calls().iter().map(|c| c[2].clone()).collect();
        assert_eq!(verbs, ["remove", "add"]);
    }

    #[test]
    fn a_failing_cli_reports_its_stderr() {
        let r = rig(&["claude"]);
        write(&r.env.claude_json, "{}");
        let fake = Fake::new(|_, _| {
            Ok(Output {
                ok: false,
                stdout: String::new(),
                stderr: "boom: not logged in\n".into(),
            })
        });
        let err = connect(&r.env, &fake, Client::ClaudeCode).unwrap_err();
        assert!(
            err.contains("claude mcp add failed: boom: not logged in"),
            "{err}"
        );
        // A CLI that claims success but changed nothing is an error too.
        let err = connect(&r.env, &Fake::ok(), Client::ClaudeCode).unwrap_err();
        assert!(err.contains("not there afterwards"), "{err}");
    }

    #[test]
    fn claude_code_disconnect_uses_the_cli() {
        let r = rig(&["claude"]);
        claude_json_with(&r.env, &r.env.exe.to_string_lossy());
        let path = r.env.claude_json.clone();
        let fake = Fake::new(move |_, _| {
            std::fs::write(&path, "{}").unwrap();
            Ok(Output {
                ok: true,
                ..Output::default()
            })
        });
        let st = disconnect(&r.env, &fake, Client::ClaudeCode).unwrap();
        assert_eq!(st.status, Status::NotConnected);
        assert_eq!(
            fake.calls(),
            vec![args_vec(&[
                "claude", "mcp", "remove", "--scope", "user", "ampsync"
            ])]
        );
    }

    fn args_vec(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| (*s).to_string()).collect()
    }

    #[test]
    fn codex_through_the_cli_when_it_is_on_path() {
        let r = rig(&["codex"]);
        std::fs::create_dir_all(r.env.codex_dir().unwrap()).unwrap();
        let (cfg, exe) = (
            r.env.codex_config.clone(),
            r.env.exe.to_string_lossy().into_owned(),
        );
        let fake = Fake::new(move |_, a| {
            if a.get(1).map(String::as_str) == Some("add") {
                let text = format!(
                    "[mcp_servers.ampsync]\ncommand = {}\nargs = [\"--mcp\"]\n",
                    toml_string(&exe)
                );
                std::fs::write(&cfg, text).unwrap();
            }
            Ok(Output {
                ok: true,
                ..Output::default()
            })
        });
        assert_eq!(status(&r.env, Client::Codex).status, Status::NotConnected);
        assert_eq!(
            connect(&r.env, &fake, Client::Codex).unwrap().status,
            Status::Connected
        );
        assert_eq!(fake.calls()[0][1..4], ["mcp", "add", "ampsync"]);
    }

    #[test]
    fn codex_without_the_cli_edits_the_file_keeping_everything_else() {
        let r = rig(&[]);
        let original = "# my settings\nmodel = \"o3\"\n\n[projects.\"C:\\\\x\"]\ntrust = true\n";
        write(&r.env.codex_config, original);
        assert_eq!(status(&r.env, Client::Codex).status, Status::NotConnected);

        let fake = Fake::ok();
        let st = connect(&r.env, &fake, Client::Codex).unwrap();
        assert_eq!(st.status, Status::Connected);
        assert!(fake.calls().is_empty());
        let text = std::fs::read_to_string(&r.env.codex_config).unwrap();
        assert!(text.starts_with(original), "{text}");
        assert!(text.contains("[mcp_servers.ampsync]"));
        let bak = r.env.codex_config.with_file_name("config.toml.ampsync-bak");
        assert_eq!(std::fs::read_to_string(bak).unwrap(), original);

        let st = disconnect(&r.env, &fake, Client::Codex).unwrap();
        assert_eq!(st.status, Status::NotConnected);
        let text = std::fs::read_to_string(&r.env.codex_config).unwrap();
        assert_eq!(text.trim_end(), original.trim_end());
    }

    #[test]
    fn claude_desktop_edit_preserves_keys_and_order_and_backs_up() {
        let r = rig(&[]);
        let dir = r.env.desktop_dirs[0].clone();
        let file = dir.join(DESKTOP_FILE);
        let original = "{\n  \"zeta\": 1,\n  \"mcpServers\": {\n    \"files\": { \"command\": \"npx\", \"args\": [\"-y\", \"x\"] }\n  },\n  \"alpha\": { \"b\": 2, \"a\": 1 }\n}\n";
        write(&file, original);
        assert_eq!(status(&r.env, Client::ClaudeDesktop).status, Status::NotConnected);

        let st = connect(&r.env, &Fake::ok(), Client::ClaudeDesktop).unwrap();
        assert_eq!(st.status, Status::Connected);
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["zeta", "mcpServers", "alpha"]);
        let akeys: Vec<&String> = v["alpha"].as_object().unwrap().keys().collect();
        assert_eq!(akeys, ["b", "a"]);
        assert_eq!(v["mcpServers"]["files"]["command"], "npx");
        assert_eq!(
            std::fs::read_to_string(dir.join("claude_desktop_config.json.ampsync-bak")).unwrap(),
            original
        );

        disconnect(&r.env, &Fake::ok(), Client::ClaudeDesktop).unwrap();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert!(v["mcpServers"].get("ampsync").is_none());
        assert_eq!(v["mcpServers"]["files"]["command"], "npx");
    }

    #[test]
    fn claude_desktop_file_and_folder_are_created_when_missing() {
        let r = rig(&[]);
        // The folder does not exist: Claude Desktop is not installed.
        assert_eq!(status(&r.env, Client::ClaudeDesktop).status, Status::NotInstalled);
        std::fs::create_dir_all(&r.env.desktop_dirs[0]).unwrap();
        assert_eq!(status(&r.env, Client::ClaudeDesktop).status, Status::NotConnected);
        connect(&r.env, &Fake::ok(), Client::ClaudeDesktop).unwrap();
        assert!(r.env.desktop_config().is_file());
        // A broken file is never overwritten.
        write(&r.env.desktop_config(), "{ not json");
        let err = connect(&r.env, &Fake::ok(), Client::ClaudeDesktop).unwrap_err();
        assert!(err.contains("not valid JSON"), "{err}");
        assert_eq!(
            std::fs::read_to_string(r.env.desktop_config()).unwrap(),
            "{ not json"
        );
    }

    #[test]
    fn desktop_json_rejects_odd_shapes() {
        assert!(edit_desktop_json("[1]", Some("x")).is_err());
        assert!(edit_desktop_json("{\"mcpServers\": 3}", Some("x")).is_err());
        let out = edit_desktop_json("{\"mcpServers\": null}", Some("x")).unwrap();
        assert!(out.contains("ampsync"));
        // Removing from a file without the entry changes nothing but formatting.
        let out = edit_desktop_json("{\"a\":1}", None).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), json!({"a": 1}));
    }

    // ----- TOML edit -----

    const CMD: &str = r"C:\Program Files\AmpSync\ampsync-desktop.exe";

    #[test]
    fn toml_add_to_empty_and_to_existing() {
        let out = edit_codex_toml("", Some(CMD)).unwrap();
        assert_eq!(
            out,
            "[mcp_servers.ampsync]\ncommand = \"C:\\\\Program Files\\\\AmpSync\\\\ampsync-desktop.exe\"\nargs = [\"--mcp\"]\n"
        );
        let src = "model = \"o3\"\n# keep me\n[mcp_servers.other]\ncommand = \"npx\"\n";
        let out = edit_codex_toml(src, Some(CMD)).unwrap();
        assert!(out.starts_with(src));
        assert!(out.contains("\n\n[mcp_servers.ampsync]\n"));
        // No trailing newline in the source.
        let out = edit_codex_toml("a = 1", Some(CMD)).unwrap();
        assert!(out.starts_with("a = 1\n\n[mcp_servers.ampsync]"), "{out}");
    }

    #[test]
    fn toml_replace_in_place_with_subtables_and_other_content_intact() {
        let src = "# top\nx = 1\n\n[mcp_servers.ampsync]\ncommand = \"old\"\nargs = [\"--old\"]\n\n[mcp_servers.ampsync.env]\nK = \"v\"\n\n# between\n[mcp_servers.keep]\ncommand = \"k\"\n  # trailing\n";
        let out = edit_codex_toml(src, Some(CMD)).unwrap();
        assert!(
            out.starts_with("# top\nx = 1\n\n[mcp_servers.ampsync]\ncommand = \"C:"),
            "{out}"
        );
        assert!(!out.contains("old") && !out.contains("K = \"v\""), "{out}");
        assert!(
            out.ends_with("# between\n[mcp_servers.keep]\ncommand = \"k\"\n  # trailing\n"),
            "{out}"
        );
        let after: toml::Table = toml::from_str(&out).unwrap();
        assert_eq!(after["mcp_servers"]["keep"]["command"].as_str(), Some("k"));
    }

    #[test]
    fn toml_remove_takes_subtables_and_nothing_else() {
        let src = "a = 1\n\n[mcp_servers.ampsync]\ncommand = \"x\"\n\n[mcp_servers.ampsync.env]\nK = \"v\"\n\n[other]\nb = 2\n";
        let out = edit_codex_toml(src, None).unwrap();
        assert_eq!(out, "a = 1\n\n[other]\nb = 2\n");
        // Removing what is not there changes nothing.
        assert_eq!(edit_codex_toml("a = 1\n", None).unwrap(), "a = 1\n");
    }

    #[test]
    fn toml_lookalike_headers_inside_values_are_not_touched() {
        let src = "notes = \"\"\"\n[mcp_servers.ampsync]\nnot a table\n\"\"\"\nlist = [\n  [1, 2],\n  [3],\n]\n\n[mcp_servers.ampsync]\ncommand = \"x\"\nargs = [\"--mcp\"]\n";
        let out = edit_codex_toml(src, None).unwrap();
        assert!(out.contains("not a table"), "{out}");
        assert!(out.contains("[3],"), "{out}");
        assert!(!out.contains("command = \"x\""), "{out}");
        let out = edit_codex_toml(src, Some(CMD)).unwrap();
        assert!(out.contains("not a table"));
    }

    #[test]
    fn toml_quoted_header_and_crlf_files() {
        let src = "a = 1\r\n\r\n[ \"mcp_servers\" . 'ampsync' ] # ours\r\ncommand = \"x\"\r\n";
        let out = edit_codex_toml(src, Some(CMD)).unwrap();
        assert!(
            out.starts_with("a = 1\r\n\r\n[mcp_servers.ampsync]\r\ncommand = "),
            "{out:?}"
        );
        assert!(out.contains("\r\nargs = [\"--mcp\"]\r\n"));
        assert!(!out.contains("# ours"));
        let out = edit_codex_toml("a = 1\r\n", Some(CMD)).unwrap();
        assert!(out.contains("\r\n\r\n[mcp_servers.ampsync]\r\n"), "{out:?}");
    }

    #[test]
    fn toml_unusual_layouts_are_refused_not_mangled() {
        // The entry is defined inline: not something a header edit can replace.
        let src = "[mcp_servers]\nampsync = { command = \"x\", args = [\"--mcp\"] }\n";
        let err = edit_codex_toml(src, Some(CMD)).unwrap_err();
        assert!(err.contains("unusual layout"), "{err}");
        assert!(
            edit_codex_toml("a = = 1", Some(CMD))
                .unwrap_err()
                .contains("not valid TOML")
        );
    }

    #[test]
    fn toml_round_trip_keeps_the_user_content() {
        let src = "model = \"o3\"\n\n[mcp_servers.a]\ncommand = \"a\"\n";
        let added = edit_codex_toml(src, Some(CMD)).unwrap();
        let removed = edit_codex_toml(&added, None).unwrap();
        assert_eq!(removed.trim_end(), src.trim_end());
    }

    #[test]
    fn path_lookup_uses_extensions() {
        let r = rig(&["claude"]);
        assert!(r.env.which("claude").is_some());
        assert!(r.env.which("codex").is_none());
    }

    #[test]
    fn remove_all_cleans_every_client_and_reports_problems() {
        let r = rig(&["claude", "codex"]);
        let exe = r.env.exe.to_string_lossy().into_owned();
        claude_json_with(&r.env, &exe);
        write(
            &r.env.codex_config,
            &format!(
                "[mcp_servers.ampsync]\ncommand = {}\nargs = [\"--mcp\"]\n",
                toml_string(&exe)
            ),
        );
        let dfile = r.env.desktop_config();
        write(&dfile, &edit_desktop_json("{}", Some(&exe)).unwrap());

        let (cj, cc) = (r.env.claude_json.clone(), r.env.codex_config.clone());
        let fake = Fake::new(move |program, _| {
            if program.file_stem().unwrap() == "claude" {
                std::fs::write(&cj, "{}").unwrap();
            } else {
                std::fs::write(&cc, "").unwrap();
            }
            Ok(Output {
                ok: true,
                ..Output::default()
            })
        });
        let errors = remove_all(&r.env, &fake);
        assert!(errors.is_empty(), "{errors:?}");
        assert_eq!(fake.calls().len(), 2);
        for s in status_all(&r.env) {
            assert!(matches!(s.status, Status::NotConnected), "{s:?}");
        }

        // Without the claude CLI the leftover is reported, not hidden, and nothing fails.
        let r = rig(&[]);
        claude_json_with(&r.env, "x");
        let errors = remove_all(&r.env, &Fake::ok());
        assert_eq!(errors.len(), 1);
        assert!(
            errors[0].contains("Claude Code") && errors[0].contains("claude mcp remove"),
            "{errors:?}"
        );
    }

    /// Read-only look at this machine's real configuration. Run by hand:
    /// `cargo test -p ampsync-core --offline real_machine -- --ignored --nocapture`
    #[test]
    #[ignore = "reads the real machine; run by hand"]
    fn real_machine_status() {
        let exe = registered_exe().expect("exe");
        let env = Env::from_system(exe).expect("env");
        println!("exe to register: {}", env.exe.display());
        println!("claude on PATH: {:?}", env.which("claude"));
        println!("codex on PATH: {:?}", env.which("codex"));
        println!(
            "claude.json: {} (exists: {})",
            env.claude_json.display(),
            env.claude_json.exists()
        );
        println!(
            "codex config: {} (exists: {})",
            env.codex_config.display(),
            env.codex_config.exists()
        );
        println!(
            "desktop dir: {} (candidates: {:?})",
            env.desktop_dir().display(),
            env.desktop_dirs
        );
        for s in status_all(&env) {
            println!("{s:#?}");
        }
    }
}
