// Pure rules for the "AI tools" card and the approval prompt, kept free of the DOM so they can be
// tested.
import { num, size } from "./format";
import type { AiClientState, AiClientStatus, ApprovalRequest, Origin } from "./types";

export type StatusLook = { text: string; cls: "s-ok" | "s-skip" | "s-bad" | "s-wait" };

/** The chip next to a client's name. */
export function statusLook(status: AiClientState): StatusLook {
  switch (status) {
    case "connected":
      return { text: "connected", cls: "s-ok" };
    case "not_connected":
      return { text: "not connected", cls: "s-skip" };
    case "needs_repair":
      return { text: "needs repair", cls: "s-bad" };
    case "manual":
      return { text: "set up by hand", cls: "s-wait" };
    case "not_installed":
      return { text: "not installed", cls: "s-skip" };
  }
}

export type ClientAction = "connect" | "disconnect" | "recheck";
export interface ActionButton {
  action: ClientAction;
  label: string;
  look: "primary" | "ghost" | "plain";
}

/** The buttons of a client's row. The command box has its own Copy button, see [`showsCommand`]. */
export function buttonsFor(c: Pick<AiClientStatus, "status" | "manual_command">): ActionButton[] {
  switch (c.status) {
    case "connected":
      return [{ action: "disconnect", label: "Disconnect", look: "ghost" }];
    case "not_connected":
      return [{ action: "connect", label: "Connect", look: "primary" }];
    case "needs_repair":
      // Without the claude command there is nothing for AmpSync to run: the user does it by hand.
      return c.manual_command
        ? [{ action: "recheck", label: "Check again", look: "plain" }]
        : [
            { action: "connect", label: "Repair", look: "primary" },
            { action: "disconnect", label: "Disconnect", look: "ghost" },
          ];
    case "manual":
      return [{ action: "recheck", label: "Check again", look: "plain" }];
    case "not_installed":
      return [];
  }
}

/** Whether the row shows the copyable command. */
export function showsCommand(c: Pick<AiClientStatus, "manual_command">): boolean {
  return !!c.manual_command;
}

/** What AmpSync does for each client, in one line. */
export function howText(id: string): string {
  switch (id) {
    case "claude-code":
      return "Registered with the claude command.";
    case "codex":
      return "Registered with the codex command, or an entry in ~/.codex/config.toml.";
    case "claude-desktop":
      return "Adds an entry to Claude Desktop's settings file. Restart Claude Desktop afterwards.";
    default:
      return "";
  }
}

/** The line under a client's name: what AmpSync does, or what to do by hand. */
export function rowText(c: Pick<AiClientStatus, "id" | "status" | "manual_command">): string {
  if (c.status === "not_installed") return "AmpSync did not find it on this computer.";
  if (c.manual_command) {
    return c.status === "needs_repair"
      ? "AmpSync couldn't find the claude command. In a terminal, run claude mcp remove --scope user ampsync, then:"
      : "AmpSync couldn't find the claude command. Run this once in a terminal:";
  }
  return howText(c.id);
}

export function connectedCount(list: readonly Pick<AiClientStatus, "status">[]): number {
  return list.filter((c) => c.status === "connected").length;
}

export function summary(list: readonly Pick<AiClientStatus, "status">[] | null): string {
  return list ? `${connectedCount(list)} connected` : "checking";
}

/** The toast after a successful connect. */
export function connectedMessage(c: Pick<AiClientStatus, "id" | "name">): string {
  return c.id === "claude-desktop"
    ? `${c.name} connected. Restart Claude Desktop to finish.`
    : `${c.name} connected. Ask it to list a SharePoint link.`;
}

/** The text under the folder list. With no folders chosen the default applies; say where. */
export function rootsHint(allowed: readonly string[], effective: readonly string[], anywhere = false): string {
  if (anywhere) return "AI tools may save anywhere, so these folders are only suggestions.";
  if (allowed.length > 0) return "";
  if (effective.length === 0) return "No folders yet, so AI downloads are refused until you add one.";
  return `No folders added yet. Until you add one, AI downloads may go to ${effective.join(", ")}.`;
}

/** The line under "Folders AI tools may save to". */
export function rootsText(anywhere: boolean): string {
  return anywhere
    ? "AI tools may save to any folder except system folders. These are the folders AmpSync suggests to them."
    : "An AI tool can only download into these folders or folders inside them. Anything else is refused.";
}

/** A warning when anything-goes is on and the approval prompt is off; `null` otherwise. */
export function anywhereWarning(anywhere: boolean, confirm: boolean): string | null {
  return anywhere && !confirm
    ? "AI tools can save to any folder and start without asking. Consider turning the approval prompt back on."
    : null;
}

function rootKey(p: string, windows: boolean): string {
  const t = p.replace(/[\\/]+$/, "");
  return windows ? t.toLowerCase() : t;
}

/** `list` with `path` added, unless it is already there. */
export function withRoot(list: readonly string[], path: string): string[] {
  const windows = /^[A-Za-z]:|^\\\\/.test(path);
  const key = rootKey(path, windows);
  return list.some((r) => rootKey(r, windows) === key) ? [...list] : [...list, path];
}

export function withoutRoot(list: readonly string[], index: number): string[] {
  return list.filter((_, i) => i !== index);
}

// ----- the queue's "AI" tag -----

/** The tooltip of the "AI" tag, or `null` for a download the user started. */
export function aiTagTitle(origin: Origin | undefined): string | null {
  return origin && origin.kind === "ai" ? `Started by ${origin.client || "an AI assistant"}` : null;
}

// ----- approval prompts, one at a time -----

/** The list with `req` added (or replaced, when the same download asks again). */
export function addApproval(list: readonly ApprovalRequest[], req: ApprovalRequest): ApprovalRequest[] {
  return list.some((a) => a.id === req.id) ? list.map((a) => (a.id === req.id ? req : a)) : [...list, req];
}

export function removeApproval(list: readonly ApprovalRequest[], id: number): ApprovalRequest[] {
  return list.filter((a) => a.id !== id);
}

/** The prompt to show now: the oldest one the user has not dismissed with Escape. */
export function visibleApproval(list: readonly ApprovalRequest[], dismissed: readonly number[]): ApprovalRequest | undefined {
  return list.find((a) => !dismissed.includes(a.id));
}

/** How many other prompts wait behind the visible one. */
export function othersWaiting(list: readonly ApprovalRequest[], dismissed: readonly number[]): number {
  const v = visibleApproval(list, dismissed);
  return v ? list.filter((a) => a.id !== v.id && !dismissed.includes(a.id)).length : 0;
}

export function approvalTitle(client: string): string {
  return `${client || "An AI assistant"} wants to start a download`;
}

function driveOf(dest: string): string {
  const m = /^([A-Za-z]:)/.exec(dest);
  return m ? m[1].toUpperCase() : "that drive";
}

/** The facts the prompt lists, as label and value. */
export function approvalFacts(a: ApprovalRequest): [string, string][] {
  const amount =
    a.est_files === 0 && a.est_bytes === 0
      ? "not counted yet"
      : `${num(a.est_files)} ${a.est_files === 1 ? "file" : "files"} · ${size(a.est_bytes)}`;
  const facts: [string, string][] = [
    ["Folder", a.title],
    ["Site", a.host],
    ["Files", amount],
    ["Save to", a.dest],
  ];
  if (a.free_bytes !== null) facts.push(["Free space", `${size(a.free_bytes)} on ${driveOf(a.dest)}`]);
  return facts;
}

export type ApprovalAnswer = "allow" | "always" | "deny";

/** The toast after answering. */
export function answerMessage(answer: ApprovalAnswer, client: string): string {
  const who = client || "The AI assistant";
  switch (answer) {
    case "allow":
      return "Download added to the queue";
    case "always":
      return "Added. AI downloads now start without asking";
    case "deny":
      return `Download refused. ${who} was told you said no.`;
  }
}
