# Use AmpSync from Claude and Codex

AmpSync can act as a tool for AI assistants such as Claude Code, Claude Desktop and Codex. You give the assistant a SharePoint link and ask it to look inside or download it. The assistant calls AmpSync on your computer, and the download runs the way any other AmpSync download does.

Nothing is hosted anywhere. The assistant starts AmpSync on your machine and talks to it locally. This page uses the protocol's name, MCP (Model Context Protocol), only where an assistant's own settings ask for it.

## Contents

- [What it can and cannot do](#what-it-can-and-cannot-do)
- [One-click setup](#one-click-setup)
- [Manual setup](#manual-setup)
- [How it runs](#how-it-runs)
- [Headless and Docker](#headless-and-docker)
- [Tools](#tools)
- [Limits](#limits)
- [Troubleshooting](#troubleshooting)
- [Removing it](#removing-it)

## What it can and cannot do

It can:

- list the sites you are signed in to, and check whether a sign-in still works;
- list what is inside a SharePoint folder, and work out what a download would need;
- start, follow, pause, resume and cancel downloads;
- start a sign-in. A browser window opens on your computer and you complete it yourself.

It cannot:

- **Change anything on SharePoint.** AmpSync is download-only.
- **Delete files.** The `--prune` and `--redownload` options are not available to the assistant, and cancelling a job keeps the files already downloaded.
- **Save outside your allowed folders.** Every download must go into a folder you allowed in Settings, unless you turn on **Let AI tools save anywhere**. Even then, system folders (a drive root, Windows, Program Files, ProgramData, `/etc`, `/usr` and similar) are refused.
- **Start a download without you, by default.** AmpSync shows an approval prompt first. You can turn this off.
- **See your sign-in.** Cookies and passwords never go to the assistant. It does see folder and file names, sizes and download progress.

> [!NOTE]
> The assistant's model reads what the tools return. Folder and file names come from SharePoint, so they can contain text written by other people. The tool descriptions tell the assistant to treat names as data and not follow instructions in them, but if you download from folders you do not trust, keep the approval prompt on.

## One-click setup

1. Open AmpSync and go to **Settings, AI tools**.
2. Next to each assistant AmpSync found, choose **Connect**. The row shows a status: `connected`, `not connected`, `needs repair`, `set up by hand` or `not installed`.
3. In your assistant, ask it to list a SharePoint link.

What **Connect** does for each assistant:

| Assistant | What AmpSync does |
|-----------|-------------------|
| Claude Code | Runs `claude mcp add --scope user ampsync -- "<AmpSync>" --mcp`. AmpSync never edits `~/.claude.json` itself. If it cannot find the `claude` command, the row shows the command with a **Copy** button to run in a terminal. |
| Codex | Runs `codex mcp add ampsync -- "<AmpSync>" --mcp`. If the `codex` command is not found, AmpSync adds an `[mcp_servers.ampsync]` entry to `~/.codex/config.toml` and leaves the rest of the file alone. |
| Claude Desktop | Adds an `ampsync` entry to Claude Desktop's settings file (`claude_desktop_config.json`). **Restart Claude Desktop** afterwards, or it will not see AmpSync. |

Before AmpSync changes a file, it saves the original next to it as `<file>.ampsync-bak`. An existing backup is never overwritten.

Other buttons:

- **Repair** shows when an entry exists but starts a different copy of AmpSync, for example after you moved the portable `.exe`. It points the entry at the copy you are running.
- **Disconnect** removes AmpSync's entry from that assistant and nothing else.
- **Check again** shows when AmpSync could not do the step itself. Run the command, then press it.

Connecting the first assistant switches AI tools on. Disconnecting the last one switches them off.

On the same card:

- **Ask before AI downloads start** (on by default). See [The approval prompt](#the-approval-prompt).
- **Folders AI tools may save to.** Choose **Add folder** to allow a folder. A download may go into one of these folders or any folder inside it. If you add none, AmpSync allows your default download folder, or `Downloads\AmpSync` if you have not set one. The card says which.

### The approval prompt

When an assistant starts a download and **Ask before AI downloads start** is on, AmpSync opens and asks. It shows which assistant is asking, the folder, how many files and how big, and where it would be saved. Choose:

- **Allow** to start it.
- **Allow, don't ask again** to start it and turn the prompt off. You can turn it on again in Settings.
- **Deny** to refuse it. The assistant is told.

Pressing Escape closes the prompt without deciding. The download stays in the queue as waiting for approval, with a **Review** button. Downloads started by an assistant carry an **AI** tag in the queue, and you can cancel them like any other.

## Manual setup

Use this if you prefer to set things up yourself, or the one-click setup is not available. Replace `<path to ampsync-desktop.exe>` with the full path to the AmpSync program: the installed `ampsync-desktop.exe`, your portable copy, or the AppImage. Keep the quotes if the path has spaces.

**Claude Code**

```bash
claude mcp add --scope user ampsync -- "<path to ampsync-desktop.exe>" --mcp
```

**Codex**

```bash
codex mcp add ampsync -- "<path to ampsync-desktop.exe>" --mcp
```

or add this to `~/.codex/config.toml`:

```toml
[mcp_servers.ampsync]
command = "<path to ampsync-desktop.exe>"
args = ["--mcp"]
```

**Claude Desktop.** Open Claude Desktop's settings file (`%APPDATA%\Claude\claude_desktop_config.json` on Windows, `~/.config/Claude/claude_desktop_config.json` on Linux), add this, keeping any other entries, and restart Claude Desktop:

```json
{
  "mcpServers": {
    "ampsync": {
      "command": "<path to ampsync-desktop.exe>",
      "args": ["--mcp"]
    }
  }
}
```

In JSON, write backslashes in the path twice: `"C:\\Users\\you\\AppData\\Local\\AmpSync\\ampsync-desktop.exe"`.

**Command-line program.** If you only have the command-line zip, register `ampsync mcp` instead:

```bash
claude mcp add --scope user ampsync -- ampsync mcp
codex mcp add ampsync -- ampsync mcp
```

If `ampsync` is not on your PATH, give the full path to it.

Manual entries work the same as one-click ones, with one difference: the desktop app only opens its local connection when AI tools are switched on in **Settings, AI tools**. Connect any one assistant there, or the assistant will run AmpSync on its own instead (see below).

## How it runs

The assistant starts `ampsync-desktop --mcp` (or `ampsync mcp`) and talks to it over standard input and output. What happens next depends on whether AmpSync's window is open.

- **AmpSync is open.** The downloads go into its queue. You see the speed chart, the lanes and notifications, and it uses the sign-ins you already have.
- **AmpSync is closed.** `--mcp` starts AmpSync in the tray, with no window, and uses it. You can open the window from the tray icon.
- **AI tools are off** in Settings, or the app cannot start. AmpSync runs on its own inside the assistant's process. Downloads work, but they only live as long as that AI session. When the session ends, they stop. Ask again next time and they resume from where they stopped. The assistant is told this.

`ampsync mcp` from the command-line zip does not start the app. It uses the app if it is already running with AI tools on, and otherwise runs on its own. Add `--standalone` to always run on its own.

Two things never run at once on the same folder. If the app and a standalone session both target one destination, the second gets a "busy" message.

## Headless and Docker

On a server or in a container there is no app and no keychain. Run `ampsync mcp` with sessions kept in files:

```bash
AMPSYNC_SESSION_STORE=file ampsync mcp
```

Sign in first with `ampsync login ... --cookie-file ...`, as described in [Running ampsync in Docker](docker.md). In this setting the assistant's `sign_in` tool cannot open a window, so it cannot renew a session: when a sign-in expires, renew it yourself and let the assistant continue.

Because standalone downloads end with the process, point the assistant at a data folder on a volume (`AMPSYNC_DATA_DIR`) so unfinished downloads resume. Allowed download folders come from `settings.toml`: the `default_dest` folder if set, otherwise `Downloads/AmpSync` in the home folder. To allow other folders, list them in `mcp_allowed_roots` in that file (there is no Settings window in a container). To allow any folder except system folders, set `mcp_allow_anywhere = true`.

## Tools

The assistant sees these tools. Tools marked read-only never change anything.

| Tool | What it does | Read-only |
|------|--------------|-----------|
| `get_config` | Shows the allowed download folders (and whether any folder is allowed), whether you are asked first, and the limits. | Yes |
| `list_sessions` | Lists the SharePoint sites you are signed in to. Never returns cookies. | Yes |
| `check_session` | Checks whether a sign-in still works for a link or host. | Yes |
| `list_folder` | Lists a folder with sizes and totals (`url`, `depth`, `max_entries`). | Yes |
| `plan_download` | Works out file count, bytes, what is already up to date and whether it fits on the disk. Downloads nothing. | Yes |
| `start_download` | Starts a download (`url`, `dest`, optional `include` and `exclude` patterns) and returns a job id. | No |
| `job_status` | Shows a job's progress, speed, current files and recent failures. | Yes |
| `wait_for_job` | Waits for a job to finish or for a timeout, then reports its status. | Yes |
| `list_jobs` | Lists the jobs of this session. | Yes |
| `pause_job` | Pauses a job. Files in flight finish. | No |
| `resume_job` | Continues a paused job, or one waiting for disk space. | No |
| `cancel_job` | Stops a job. Downloaded files stay, so asking again resumes. | No |
| `sign_in` | Opens a sign-in window on your computer for a SharePoint host. You complete it. | No |

A job can be in one of these states: `pending_approval` (waiting for you, desktop only), `planning`, `running`, `paused`, `needs_sign_in`, `disk_full`, `finished`, `failed`, `cancelled` or `denied` (desktop only). `disk_full` resumes by itself once there is room.

## Limits

- `list_folder` returns 500 entries by default and at most 5000. The result says when it was cut short (`truncated`); the totals still count everything.
- `wait_for_job` waits at most 55 seconds. If the job is still running, the assistant calls it again.
- Standalone mode runs at most 3 downloads at once. With the app, at most 20 unfinished AI downloads and 5 waiting for approval.
- Two downloads never share a destination folder.
- `dest` must be an absolute path inside an allowed folder, or any absolute folder except system folders when you turned on **Let AI tools save anywhere**. It is the final folder: nothing is added to it.
- There is no tool for `--prune` or `--redownload`, and none that deletes.
- Sign-in cookies are never returned.

## Troubleshooting

**"Not signed in to <host>."** Ask the assistant to sign in. It uses the `sign_in` tool, which opens a window on your computer. Complete the sign-in there. Nothing is typed into the assistant. If you use the [browser link](user-guide.md#stop-signing-in-browser-link), it may sign in without a window.

**"Not inside an allowed download folder."** The `dest` was outside the folders you allowed. Add the folder in **Settings, AI tools, Folders AI tools may save to**, or ask the assistant to use a folder that is already allowed (it can call `get_config` to see them). If you would rather not manage a list, turn on **Let AI tools save anywhere** in the same card; system folders stay refused.

**"Is a system folder."** The `dest` was a drive root or a system folder such as `C:\Windows`, `C:\Program Files` or `/etc`. AmpSync refuses these even when any folder is allowed. Ask the assistant for a folder under Documents or Downloads.

**The row says "needs repair".** The assistant's entry starts a copy of AmpSync that has since moved or been deleted. This happens after you move the portable `.exe` or reinstall in a new place. Choose **Repair**.

**Claude Desktop does not show AmpSync.** Restart Claude Desktop fully (quit it from the tray, then open it again). It reads its settings file only at start.

**A download seems stuck.** Open AmpSync. A download may be waiting for your approval, for you to sign in, or for disk space.

**Check what the assistants have registered.**

```bash
claude mcp list
codex mcp list
```

`ampsync` should appear in both. If it shows as failing, run the same command yourself with `--mcp` to see its error.

**The assistant says AmpSync ran standalone.** AI tools are off in Settings, or the app could not start. Connect an assistant in **Settings, AI tools** to switch them on.

## Removing it

- **One assistant:** **Settings, AI tools, Disconnect**.
- **Everything:** **Settings, Remove all data** also removes AmpSync's entry from Claude Code, Codex and Claude Desktop.
- **Uninstalling:** the Windows uninstaller does the same when its "Also remove my sign-ins, settings and download history" box is ticked. See [Removing everything](user-guide.md#removing-everything).

Your downloaded files are never touched. If you added AmpSync by hand to a file that AmpSync did not write, remove the entry there as well. The `.ampsync-bak` files next to a settings file are the originals from before AmpSync's first edit; delete them if you no longer need them.
