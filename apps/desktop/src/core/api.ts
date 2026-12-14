import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import type {
  ApprovalDecision,
  ApprovalRequest,
  AiClientStatus,
  AiSettings,
  AppInfo,
  CmdError,
  ContributorList,
  DiskSpace,
  EnqueueReq,
  LinkBrowser,
  LinkStatus,
  LinkTestResult,
  ParsedLinkInfo,
  PlanTree,
  QueueItem,
  Resolved,
  SessionInfo,
  Settings,
  UpdateInfo,
} from "./types";

/** Backend errors arrive as `{ kind, message }`; anything else becomes a generic error. */
export function toCmdError(e: unknown): CmdError {
  if (e && typeof e === "object" && "kind" in e && "message" in e) return e as CmdError;
  return { kind: "error", message: typeof e === "string" ? e : "Something went wrong." };
}

export const api = {
  resolve: (link: string) => invoke<Resolved>("resolve", { link }),
  plan: (link: string) => invoke<PlanTree>("plan", { link }),
  diskSpace: (dest: string) => invoke<DiskSpace>("disk_space", { dest }),
  parseLink: (text: string) => invoke<ParsedLinkInfo>("parse_link", { text }),
  enqueue: (req: EnqueueReq) => invoke<number>("enqueue", { req }),
  getQueue: () => invoke<QueueItem[]>("get_queue"),
  pause: (job_id: number) => invoke<void>("pause", { job_id }),
  resume: (job_id: number) => invoke<void>("resume", { job_id }),
  cancel: (job_id: number) => invoke<void>("cancel", { job_id }),
  retry: (job_id: number) => invoke<void>("retry", { job_id }),
  clearFinished: () => invoke<void>("clear_finished"),
  sessions: () => invoke<SessionInfo[]>("sessions"),
  checkSessions: () => invoke<void>("check_sessions"),
  signIn: (link: string, method: "webview" | "edge" | "chrome" | "paste" | "auto", cookie_header?: string) =>
    invoke<SessionInfo>("sign_in", { req: { link, method, cookie_header } }),
  cancelSignIn: () => invoke<void>("cancel_sign_in"),
  /** Answer the "how do you want to sign in" dialog; `null` cancels. */
  chooseSignIn: (method: "webview" | "edge" | "chrome" | "browser_link" | null, remember: boolean) =>
    invoke<void>("choose_sign_in", { method, remember }),
  pendingSignInChoice: () => invoke<string | null>("pending_sign_in_choice"),
  signOut: (host: string) => invoke<void>("sign_out", { host }),
  getSettings: () => invoke<Settings>("get_settings"),
  setSettings: (settings: Settings) => invoke<Settings>("set_settings", { settings }),
  markTourSeen: () => invoke<Settings>("mark_tour_seen"),
  appInfo: () => invoke<AppInfo>("app_info"),
  contributors: () => invoke<ContributorList>("contributors"),
  getUpdate: () => invoke<UpdateInfo | null>("get_update"),
  openExternal: (url: string) => invoke<void>("open_external", { url }),
  purgeEverything: () => invoke<void>("purge_everything"),
  linkStatus: () => invoke<LinkStatus>("link_status"),
  /** Extracts and registers the extension; returns its folder. */
  linkPrepare: () => invoke<string>("link_prepare"),
  /** Opens the browser's extensions page; false when it could not be opened. */
  linkOpenExtensions: (browser: LinkBrowser) => invoke<boolean>("link_open_extensions", { browser }),
  linkRevealFolder: () => invoke<void>("link_reveal_folder"),
  linkSaveZip: (dest: string) => invoke<void>("link_save_zip", { dest }),
  linkTest: () => invoke<LinkTestResult>("link_test"),
  linkUnlink: () => invoke<void>("link_unlink"),
  linkDismissNudge: () => invoke<void>("link_dismiss_nudge"),
  /** Downloads an AI tool started that wait for the user's answer. */
  aiApprovalPending: () => invoke<ApprovalRequest[]>("ai_approval_pending"),
  /** Answer an AI download prompt (the `ai-approval` event): allow, allow and stop asking, or deny. */
  aiApprovalAnswer: (id: number, decision: ApprovalDecision) =>
    invoke<void>("ai_approval_answer", { id, decision }),
  aiClientsStatus: () => invoke<AiClientStatus[]>("ai_clients_status"),
  aiClientConnect: (id: string) => invoke<AiClientStatus>("ai_client_connect", { id }),
  aiClientDisconnect: (id: string) => invoke<AiClientStatus>("ai_client_disconnect", { id }),
  aiSettingsGet: () => invoke<AiSettings>("ai_settings_get"),
  aiSettingsSet: (patch: { allowed_roots?: string[]; confirm?: boolean; allow_anywhere?: boolean }) => invoke<AiSettings>("ai_settings_set", { patch }),
  closeDecision: (choice: "tray" | "pause", remember: boolean) =>
    invoke<void>("close_decision", { decision: { choice, remember } }),
};

export async function on<T>(name: string, fn: (payload: T) => void): Promise<UnlistenFn> {
  return listen<T>(name, (e) => fn(e.payload));
}
