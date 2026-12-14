import { describe, expect, it } from "vitest";
import {
  addApproval,
  aiTagTitle,
  answerMessage,
  approvalFacts,
  approvalTitle,
  buttonsFor,
  connectedCount,
  connectedMessage,
  othersWaiting,
  removeApproval,
  rootsHint,
  rootsText,
  anywhereWarning,
  rowText,
  showsCommand,
  statusLook,
  summary,
  visibleApproval,
  withRoot,
  withoutRoot,
} from "./aiclients";
import type { AiClientStatus, ApprovalRequest } from "./types";

const client = (over: Partial<AiClientStatus>): AiClientStatus => ({
  id: "codex",
  name: "Codex",
  status: "not_connected",
  detail: "",
  manual_command: null,
  ...over,
});

const req = (id: number, over: Partial<ApprovalRequest> = {}): ApprovalRequest => ({
  id,
  title: "Test Reports",
  host: "contoso.sharepoint.com",
  source: "https://contoso.sharepoint.com/x",
  dest: "D:\\AmpSync\\Test Reports",
  est_files: 3412,
  est_bytes: 46.8 * 1024 ** 3,
  free_bytes: 612 * 1024 ** 3,
  client: "Claude Code",
  ...over,
});

describe("client rows", () => {
  it("labels every state", () => {
    expect(statusLook("connected")).toEqual({ text: "connected", cls: "s-ok" });
    expect(statusLook("not_connected").cls).toBe("s-skip");
    expect(statusLook("needs_repair").cls).toBe("s-bad");
    expect(statusLook("manual").cls).toBe("s-wait");
    expect(statusLook("not_installed").text).toBe("not installed");
  });

  it("offers the buttons of the prototype", () => {
    const labels = (c: Partial<AiClientStatus>) => buttonsFor(client(c)).map((b) => b.label);
    expect(labels({ status: "connected" })).toEqual(["Disconnect"]);
    expect(labels({ status: "not_connected" })).toEqual(["Connect"]);
    expect(labels({ status: "needs_repair" })).toEqual(["Repair", "Disconnect"]);
    expect(labels({ status: "manual", manual_command: "claude mcp add" })).toEqual(["Check again"]);
    expect(labels({ status: "not_installed" })).toEqual([]);
    expect(buttonsFor(client({ status: "not_connected" }))[0].look).toBe("primary");
  });

  it("cannot repair Claude Code by itself without the claude command", () => {
    const c = client({ id: "claude-code", status: "needs_repair", manual_command: "claude mcp add --scope user ampsync -- x --mcp" });
    expect(buttonsFor(c).map((b) => b.label)).toEqual(["Check again"]);
    expect(showsCommand(c)).toBe(true);
    expect(rowText(c)).toContain("claude mcp remove --scope user ampsync");
    expect(showsCommand(client({}))).toBe(false);
  });

  it("explains each client in a line", () => {
    expect(rowText(client({ id: "claude-desktop" }))).toContain("Restart Claude Desktop");
    expect(rowText(client({ id: "claude-code", status: "manual", manual_command: "x" }))).toContain("Run this once in a terminal");
    expect(rowText(client({ status: "not_installed" }))).toContain("did not find it");
  });

  it("summarises and congratulates", () => {
    const list = [client({ status: "connected" }), client({ status: "needs_repair" }), client({ status: "connected" })];
    expect(connectedCount(list)).toBe(2);
    expect(summary(list)).toBe("2 connected");
    expect(summary(null)).toBe("checking");
    expect(connectedMessage({ id: "codex", name: "Codex" })).toBe("Codex connected. Ask it to list a SharePoint link.");
    expect(connectedMessage({ id: "claude-desktop", name: "Claude Desktop" })).toContain("Restart Claude Desktop");
  });
});

describe("allowed folders", () => {
  it("explains the fallback only when nothing was chosen", () => {
    expect(rootsHint(["D:\\x"], ["D:\\x"])).toBe("");
    expect(rootsHint([], ["C:\\Users\\me\\Downloads\\AmpSync"])).toContain("C:\\Users\\me\\Downloads\\AmpSync");
    expect(rootsHint([], [])).toContain("refused");
  });

  it("treats folders as suggestions when saving anywhere is on", () => {
    expect(rootsHint(["/data/x"], ["/data/x"], true)).toContain("suggestions");
    expect(rootsHint([], [], true)).toContain("suggestions");
    expect(rootsHint([], [], false)).toContain("refused");
    expect(rootsText(true)).toContain("except system folders");
    expect(rootsText(false)).toContain("Anything else is refused");
  });

  it("warns only when anywhere is on and the approval prompt is off", () => {
    expect(anywhereWarning(true, false)).toContain("approval prompt");
    expect(anywhereWarning(true, true)).toBeNull();
    expect(anywhereWarning(false, false)).toBeNull();
    expect(anywhereWarning(false, true)).toBeNull();
  });

  it("adds a folder once, ignoring case and a trailing slash on Windows paths", () => {
    expect(withRoot(["D:\\AmpSync"], "D:\\ampsync\\")).toEqual(["D:\\AmpSync"]);
    expect(withRoot(["D:\\AmpSync"], "E:\\Data")).toEqual(["D:\\AmpSync", "E:\\Data"]);
    expect(withRoot(["/data/a"], "/data/A")).toEqual(["/data/a", "/data/A"]);
    expect(withRoot(["/data/a"], "/data/a/")).toEqual(["/data/a"]);
  });

  it("removes by position", () => {
    expect(withoutRoot(["a", "b", "c"], 1)).toEqual(["a", "c"]);
  });
});

describe("queue tag", () => {
  it("tags only AI downloads", () => {
    expect(aiTagTitle({ kind: "ai", client: "Claude Code" })).toBe("Started by Claude Code");
    expect(aiTagTitle({ kind: "ai", client: "" })).toBe("Started by an AI assistant");
    expect(aiTagTitle({ kind: "user" })).toBeNull();
    expect(aiTagTitle(undefined)).toBeNull();
  });
});

describe("approval prompts", () => {
  it("shows one at a time, oldest first, and counts the rest", () => {
    let list = addApproval([], req(5));
    list = addApproval(list, req(7));
    list = addApproval(list, req(5, { title: "Again" }));
    expect(list.map((a) => a.id)).toEqual([5, 7]);
    expect(list[0].title).toBe("Again");
    expect(visibleApproval(list, [])?.id).toBe(5);
    expect(othersWaiting(list, [])).toBe(1);
    list = removeApproval(list, 5);
    expect(visibleApproval(list, [])?.id).toBe(7);
    expect(othersWaiting(list, [])).toBe(0);
  });

  it("skips a prompt that was dismissed with Escape, which stays pending", () => {
    const list = [req(1), req(2)];
    expect(visibleApproval(list, [1])?.id).toBe(2);
    expect(visibleApproval(list, [1, 2])).toBeUndefined();
    expect(othersWaiting(list, [1, 2])).toBe(0);
    expect(list).toHaveLength(2);
  });

  it("titles and lists the facts like the prototype", () => {
    expect(approvalTitle("Claude Code")).toBe("Claude Code wants to start a download");
    expect(approvalTitle("")).toBe("An AI assistant wants to start a download");
    const facts = approvalFacts(req(1));
    expect(facts.map((f) => f[0])).toEqual(["Folder", "Site", "Files", "Save to", "Free space"]);
    expect(facts[2][1]).toBe("3,412 files · 46.80 GB");
    expect(facts[4][1]).toBe("612.00 GB on D:");
  });

  it("copes with an unknown size and free space", () => {
    const facts = approvalFacts(req(1, { est_files: 0, est_bytes: 0, free_bytes: null, dest: "/data/x" }));
    expect(facts.find((f) => f[0] === "Files")?.[1]).toBe("not counted yet");
    expect(facts.some((f) => f[0] === "Free space")).toBe(false);
    expect(approvalFacts(req(1, { est_files: 1, est_bytes: 10 })).find((f) => f[0] === "Files")?.[1]).toBe("1 file · 10 B");
    expect(approvalFacts(req(1, { dest: "/data/x" })).find((f) => f[0] === "Free space")?.[1]).toContain("on that drive");
  });

  it("words the answers", () => {
    expect(answerMessage("allow", "Codex")).toBe("Download added to the queue");
    expect(answerMessage("always", "Codex")).toContain("without asking");
    expect(answerMessage("deny", "Codex")).toBe("Download refused. Codex was told you said no.");
    expect(answerMessage("deny", "")).toContain("The AI assistant");
  });
});
