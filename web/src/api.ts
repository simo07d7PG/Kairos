// Talks to the Kairos server. Every request carries the access token that the app or
// `kairos serve` puts in the link (`#token=...`).

import type {
  AddressBody,
  AddressView,
  ConfigChanges,
  ConfigView,
  ConnectionBody,
  ConnectionPatch,
  ConnectionsView,
  DeletedSkills,
  EraseBody,
  ErasedView,
  ExtensionsView,
  ExtensionVersionView,
  FileText,
  FolderDialogResult,
  FollowUpPatch,
  FollowUpsView,
  FollowUpView,
  GoalView,
  GrantsView,
  HeldView,
  HistoryItem,
  Info,
  InitiativeView,
  JournalEntryView,
  LineView,
  MemoryView,
  Notable,
  OnboardingView,
  OpenBody,
  PanelCard,
  PermissionsView,
  Posted,
  PresenceBody,
  RecommendedView,
  Remember,
  ResolveBody,
  RestoredView,
  SaveKeyBody,
  SecurityView,
  Skill,
  SkillDetail,
  SnoozeBody,
  TaskEvent,
  TaskSnapshot,
  TaskSummary,
  ThreadEntry,
  ThreadMessageBody,
  ThreadModelBody,
  ThreadModelView,
  ThreadSnapshot,
  ThreadState,
  ThreadWindow,
  ToolView,
  UndoEntries,
  UndoView,
  UpdateStatus,
  Upload,
  Usage,
  VersionText,
  VersionView,
  WindowAction,
  WindowBody,
  WindowState,
} from "./types";

// The token and the guard secret are kept for this window only (session storage), never in
// local storage: that lives on disk, where a command run on this computer could read it.
const TOKEN_KEY = "kairos.token";
const GUARD_KEY = "kairos.guard";

/** His answer to one proposed step: 하기, 나중에, 그만. */
export type SuggestionAnswer = "do" | "later" | "stop";

export class AuthError extends Error {}

/** A refused request; `fields` names the settings the server found fault with. */
export class ApiError extends Error {
  readonly fields: Record<string, string>;

  constructor(message: string, fields: Record<string, string> = {}) {
    super(message);
    this.fields = fields;
  }
}

function readStorage(key: string): string | null {
  try {
    return sessionStorage.getItem(key);
  } catch {
    return null;
  }
}

function writeStorage(key: string, value: string | null): void {
  try {
    if (value === null) sessionStorage.removeItem(key);
    else sessionStorage.setItem(key, value);
  } catch {
    // Storage can be unavailable (private windows); the token then lasts for this page only.
  }
}

/** Older versions kept the token in local storage; it is removed so no copy stays on disk. */
function forgetOldToken(): void {
  try {
    localStorage.removeItem(TOKEN_KEY);
  } catch {
    // Nothing to remove.
  }
}

let token: string | null = null;
/** The second secret `kairos serve` puts in its link; changes need it. */
let guard: string | null = null;

/** Takes the token (and the guard secret) from the link, keeps them for this window, and removes them from the address bar. */
export function initToken(): string | null {
  forgetOldToken();
  const match = /(?:^#|&)token=([0-9a-f]+)/i.exec(window.location.hash);
  if (match?.[1]) {
    token = match[1];
    guard = /(?:^#|&)guard=([0-9a-f]+)/i.exec(window.location.hash)?.[1] ?? null;
    writeStorage(TOKEN_KEY, token);
    writeStorage(GUARD_KEY, guard);
    history.replaceState(null, "", window.location.pathname + window.location.search);
  } else {
    token = readStorage(TOKEN_KEY);
    guard = readStorage(GUARD_KEY);
  }
  return token;
}

export function clearToken(): void {
  token = null;
  guard = null;
  writeStorage(TOKEN_KEY, null);
  writeStorage(GUARD_KEY, null);
}

/** The headers every request carries. */
function authHeaders(extra: Record<string, string> = {}): Record<string, string> {
  const headers: Record<string, string> = { Authorization: `Bearer ${token ?? ""}`, ...extra };
  if (guard) headers["X-Kairos-Guard"] = guard;
  return headers;
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const headers = authHeaders();
  if (body !== undefined) headers["Content-Type"] = "application/json";
  const response = await fetch(path, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (response.status === 401) throw new AuthError("접근 토큰이 없거나 맞지 않음.");
  if (!response.ok) {
    let message = `요청 실패 (${response.status}).`;
    let fields: Record<string, string> = {};
    try {
      const data = (await response.json()) as { error?: string; fields?: Record<string, string> };
      if (data.error) message = data.error;
      if (data.fields) fields = data.fields;
    } catch {
      // Keep the generic message.
    }
    throw new ApiError(message, fields);
  }
  if (response.status === 204) return undefined as T;
  return (await response.json()) as T;
}

export const api = {
  info: () => request<Info>("GET", "/api/info"),
  security: () => request<SecurityView>("GET", "/api/security"),
  changeDiff: (id: number) => request<{ text: string }>("GET", `/api/security/changes/${id}`),
  resolveChange: (id: number, action: "keep" | "restore") =>
    request<void>("POST", `/api/security/changes/${id}/resolve`, { action } satisfies ResolveBody),
  saveKey: (key: string) => request<void>("PUT", "/api/key", { key } satisfies SaveKeyBody),
  deleteKey: () => request<void>("DELETE", "/api/key"),
  /** A page of the thread, oldest first: the newest one, or the one before entry `before`. */
  thread: (before: number | null, limit = 200) =>
    request<ThreadWindow>("GET", `/api/thread?limit=${limit}${before !== null ? `&before=${before}` : ""}`),
  threadState: () => request<ThreadState>("GET", "/api/thread/state"),
  /** The conversation's model and the models the composer's menu offers. */
  threadModel: () => request<ThreadModelView>("GET", "/api/thread/model"),
  /** Picks the conversation's model from the next answer on; `null` goes back to the settings' model. */
  setThreadModel: (model: string | null) => request<ThreadModelView>("PUT", "/api/thread/model", { model } satisfies ThreadModelBody),
  /** Writes in the thread; the desk answers, a job reads it through the desk. */
  post: (text: string, uploads: string[]) =>
    request<Posted>("POST", "/api/thread/messages", { text, uploads } satisfies ThreadMessageBody),
  /** Answers a decision card (or the spending checkpoint) by its number. `grant`: "이런 건 앞으로
   *  묻지 말고"; `remember: "task"`: not again in this job. */
  approve: (id: number, approved: boolean, choice: { grant?: boolean; remember?: Remember | null } = {}) =>
    request<void>("POST", `/api/decisions/${id}/approve`, {
      approved,
      grant: choice.grant ?? false,
      remember: choice.remember ?? null,
    }),
  /** Answers a question card; an empty answer skips it. */
  answer: (id: number, answer: string) => request<void>("POST", `/api/decisions/${id}/answer`, { answer }),
  /** He has seen a report: it leaves 확인 필요. */
  reviewed: (job: string) => request<void>("POST", "/api/thread/reviewed", { job }),
  /** What a report's 되돌리기 would take back. */
  undoInfo: (key: string) => request<UndoEntries>("GET", `/api/undo/${encodeURIComponent(key)}`),
  /** Takes a report's changes back, as far as they can be. */
  undo: (key: string) => request<UndoView>("POST", `/api/undo/${encodeURIComponent(key)}`),
  /** 보관함: what file_hold put aside. */
  held: () => request<HeldView[]>("GET", "/api/held"),
  restoreHeld: (id: string) => request<RestoredView[]>("POST", `/api/held/${encodeURIComponent(id)}/restore`),
  /** Deletes a hold for good: only from his own click on 보관함. */
  emptyHeld: (id: string) => request<{ freed: number }>("POST", `/api/held/${encodeURIComponent(id)}/empty`),
  /** 기록: old conversations and the jobs that ended, newest first. */
  records: () => request<TaskSummary[]>("GET", "/api/records"),
  skills: () => request<Skill[]>("GET", "/api/skills"),
  tasks: () => request<TaskSummary[]>("GET", "/api/tasks"),
  task: (id: string) => request<TaskSnapshot>("GET", `/api/tasks/${encodeURIComponent(id)}`),
  stop: (id: string) => request<void>("POST", `/api/tasks/${encodeURIComponent(id)}/stop`),
  /** The job at work stops at its next step and keeps its place; one in line waits aside. */
  pause: (id: string) => request<void>("POST", `/api/tasks/${encodeURIComponent(id)}/pause`),
  resume: (id: string) => request<TaskSummary>("POST", `/api/tasks/${encodeURIComponent(id)}/resume`),
  /** One place earlier (-1) or later (1) in line. */
  move: (id: string, by: number) => request<void>("POST", `/api/tasks/${encodeURIComponent(id)}/move`, { by }),
  /** Takes back words of his that wait for a job. */
  withdraw: (id: string, message: number) =>
    request<void>("DELETE", `/api/tasks/${encodeURIComponent(id)}/queued/${message}`),
  /** Opens a result in its default app, or shows it in the file manager. No path: the working folder. */
  open: (id: string, path: string | null, reveal: boolean) =>
    request<void>("POST", `/api/tasks/${encodeURIComponent(id)}/open`, { path, reveal } satisfies OpenBody),
  /** Opens the native folder dialog on the PC that runs the server. `path` is null when cancelled. */
  pickFolder: (start: string | null) =>
    request<FolderDialogResult>("POST", "/api/dialogs/folder", { start }),
  /** How Kairos addresses him, with the latest changes. */
  address: () => request<AddressView>("GET", "/api/address"),
  saveAddress: (address: string) => request<AddressView>("PUT", "/api/address", { address } satisfies AddressBody),
  /** Erases messages, ended jobs, or everything; kept aside for a day. */
  eraseHistory: (body: Partial<EraseBody>) =>
    request<ErasedView>("POST", "/api/history/erase", { messages: [], jobs: [], all: false, ...body } satisfies EraseBody),
  /** The erases that can still be brought back, newest first. */
  erased: () => request<ErasedView[]>("GET", "/api/history/erased"),
  restoreErased: (id: string) => request<ErasedView>("POST", `/api/history/erased/${encodeURIComponent(id)}/restore`),
  purgeErased: (id: string) => request<void>("POST", `/api/history/erased/${encodeURIComponent(id)}/purge`),
  config: () => request<ConfigView>("GET", "/api/config"),
  saveConfig: (values: ConfigChanges["values"]) =>
    request<ConfigView>("PUT", "/api/config", { values } satisfies ConfigChanges),
  connections: () => request<ConnectionsView>("GET", "/api/connections"),
  recommendedConnections: () => request<RecommendedView[]>("GET", "/api/connections/recommended"),
  connectionTools: (name: string) =>
    request<ToolView[]>("GET", `/api/connections/${encodeURIComponent(name)}/tools`),
  addConnection: (body: ConnectionBody) => request<ConnectionsView>("POST", "/api/connections", body),
  editConnection: (name: string, body: ConnectionBody) =>
    request<ConnectionsView>("PUT", `/api/connections/${encodeURIComponent(name)}`, body),
  patchConnection: (name: string, patch: ConnectionPatch) =>
    request<ConnectionsView>("PATCH", `/api/connections/${encodeURIComponent(name)}`, patch),
  removeConnection: (name: string) =>
    request<ConnectionsView>("DELETE", `/api/connections/${encodeURIComponent(name)}`),
  reconnect: (name: string) =>
    request<ConnectionsView>("POST", `/api/connections/${encodeURIComponent(name)}/reconnect`),
  login: (name: string) => request<ConnectionsView>("POST", `/api/connections/${encodeURIComponent(name)}/login`),
  cancelLogin: (name: string) =>
    request<ConnectionsView>("POST", `/api/connections/${encodeURIComponent(name)}/login/cancel`),
  logout: (name: string) => request<ConnectionsView>("POST", `/api/connections/${encodeURIComponent(name)}/logout`),
  /** 기억: the profile and notes with where each line came from, proposals, journal days. */
  memory: () => request<MemoryView>("GET", "/api/memory"),
  editLine: (id: string, text: string) => request<LineView>("PATCH", `/api/memory/lines/${encodeURIComponent(id)}`, { text }),
  forgetLine: (id: string) => request<void>("DELETE", `/api/memory/lines/${encodeURIComponent(id)}`),
  cancelLine: (id: string) => request<void>("POST", `/api/memory/lines/${encodeURIComponent(id)}/cancel`),
  lineHistory: (id: string) => request<VersionView[]>("GET", `/api/memory/lines/${encodeURIComponent(id)}/history`),
  restoreLine: (id: string, version: number) =>
    request<LineView>("POST", `/api/memory/lines/${encodeURIComponent(id)}/restore`, { version }),
  answerProposal: (id: number, accept: boolean) => request<void>("POST", `/api/memory/proposals/${id}`, { accept }),
  answerSkillDraft: (id: number, save: boolean) => request<void>("POST", `/api/skill-drafts/${id}`, { save }),
  /** 하기, 나중에 or 그만 on one item of a card of proposed steps. */
  answerSuggestion: (id: number, answer: SuggestionAnswer) => request<void>("POST", `/api/suggestions/${id}`, { answer }),
  /** 추가 or 안 함 on an extension Kairos drafted. */
  answerExtensionDraft: (id: number, answer: "add" | "dismiss") => request<void>("POST", `/api/extension-drafts/${id}`, { answer }),
  /** 고치기 on a draft: his words go to Kairos, which drafts it again. */
  reviseExtensionDraft: (id: number, text: string) => request<{ seq: number }>("POST", `/api/extension-drafts/${id}/revise`, { text }),
  /** The extensions he added, and the deleted ones that can come back. */
  extensions: () => request<ExtensionsView>("GET", "/api/extensions"),
  /** The panels to show, each with the data of the moment. */
  panels: () => request<PanelCard[]>("GET", "/api/extensions/panels"),
  /** 고치기 on an extension he added. */
  reviseExtension: (id: number, text: string) => request<{ seq: number }>("POST", `/api/extensions/${id}/revise`, { text }),
  setExtensionEnabled: (id: number, enabled: boolean) => request<void>("POST", `/api/extensions/${id}/enabled`, { enabled }),
  removeExtension: (id: number) => request<void>("DELETE", `/api/extensions/${id}`),
  restoreExtension: (id: number) => request<void>("POST", `/api/extensions/${id}/restore`),
  extensionHistory: (id: number) => request<ExtensionVersionView[]>("GET", `/api/extensions/${id}/history`),
  revertExtension: (id: number, version: number) => request<void>("POST", `/api/extensions/${id}/revert`, { version }),
  /** 새로 고침 on a panel that asks the model (counts against the day's limit). */
  refreshPanel: (id: number) => request<PanelCard>("POST", `/api/extensions/${id}/refresh`),
  /** His goals and what plan reviews did today. */
  initiative: () => request<InitiativeView>("GET", "/api/initiative"),
  /** Takes back a goal Kairos kept (`cancelled`), or ends one (`done`, `dropped`). */
  closeGoal: (id: number, outcome: "cancelled" | "done" | "dropped") => request<GoalView>("POST", `/api/goals/${id}/close`, { outcome }),
  journal: (day: string) => request<JournalEntryView[]>("GET", `/api/journal?day=${encodeURIComponent(day)}`),
  /** The first run on a fresh data directory. */
  onboarding: () => request<OnboardingView>("GET", "/api/onboarding"),
  startOnboarding: () => request<OnboardingView>("POST", "/api/onboarding/start"),
  skill: (name: string) => request<SkillDetail>("GET", `/api/skills/${encodeURIComponent(name)}`),
  writeSkill: (name: string, description: string, content: string, create: boolean) =>
    request<void>("PUT", `/api/skills/${encodeURIComponent(name)}`, { description, content, create }),
  deleteSkill: (name: string) => request<void>("DELETE", `/api/skills/${encodeURIComponent(name)}`),
  renameSkill: (name: string, to: string) =>
    request<void>("POST", `/api/skills/${encodeURIComponent(name)}/rename`, { to }),
  skillHistory: (name: string) =>
    request<HistoryItem[]>("GET", `/api/skills/${encodeURIComponent(name)}/history`),
  skillVersion: (name: string, version: string) =>
    request<VersionText>(
      "GET",
      `/api/skills/${encodeURIComponent(name)}/version?version=${encodeURIComponent(version)}`,
    ),
  restoreSkill: (name: string, version: string) =>
    request<void>("POST", `/api/skills/${encodeURIComponent(name)}/restore`, { version }),
  skillFile: (name: string, path: string) =>
    request<FileText>("GET", `/api/skills/${encodeURIComponent(name)}/file?path=${encodeURIComponent(path)}`),
  deletedSkills: () => request<DeletedSkills>("GET", "/api/deleted-skills"),
  usage: (days: number) => request<Usage>("GET", `/api/usage?days=${days}`),
  grants: () => request<GrantsView>("GET", "/api/grants"),
  revokeGrant: (id: string) => request<void>("DELETE", `/api/grants/${encodeURIComponent(id)}`),
  permissions: () => request<PermissionsView>("GET", "/api/permissions"),
  /** Moves a kind of act to `allow` (묻지 않기), `ask` (묻기) or out of `granted` (a revoke). */
  movePermission: (flag: string, to: string, mode?: string) =>
    request<PermissionsView>("POST", "/api/permissions/move", { flag, to, mode: mode ?? null }),
  /** Grants one connected tool, for as long as a grant given on a card lasts. */
  grantTool: (server: string, tool: string) =>
    request<PermissionsView>("POST", "/api/permissions/grants", { server, tool }),
  /** Asks the desktop app to exit; a browser tab gets a "not supported" error. */
  quitApp: () => request<void>("POST", "/api/app/quit"),
  /** Hides the quick-entry window (desktop app only). */
  quickClose: () => request<void>("POST", "/api/app/quick/close"),
  /** Keeps the quick-entry window open while it is not focused (during a file dialog). */
  quickHold: (hold: boolean) => request<void>("POST", "/api/app/quick/hold", { hold }),
  /** Shows a test notification the way the app does (desktop app only). */
  testNotification: () => request<void>("POST", "/api/app/test-notification"),
  /** Opens Windows voice typing for the focused text box (desktop app only). */
  startDictation: () => request<void>("POST", "/api/app/dictation"),
  /** The main window's state, for the page's own title bar (desktop app on Windows only). */
  windowState: () => request<WindowState>("GET", "/api/app/window"),
  /** Minimizes, maximizes or restores, closes or starts moving the main window. */
  windowAction: (action: WindowAction) =>
    request<WindowState>("POST", "/api/app/window", { action } satisfies WindowBody),
  /** Where the app's own update stands (a browser tab reads it as unsupported). */
  updateStatus: () => request<UpdateStatus>("GET", "/api/app/update"),
  /** Starts looking for a newer version; follow it with `updateStatus`. */
  checkUpdate: () => request<UpdateStatus>("POST", "/api/app/update/check"),
  /** Downloads the newer version, then the app closes, installs it and starts again. */
  installUpdate: () => request<UpdateStatus>("POST", "/api/app/update/install"),
  /** What the page shows, so the server does not announce what the user is looking at. */
  presence: (body: PresenceBody) => request<void>("PUT", "/api/presence", body),
  /** 약속: the promises Kairos keeps. */
  followups: () => request<FollowUpsView>("GET", "/api/followups"),
  editFollowup: (id: number, body: FollowUpPatch) => request<FollowUpView>("PATCH", `/api/followups/${id}`, body),
  snoozeFollowup: (id: number, body: SnoozeBody) => request<FollowUpView>("POST", `/api/followups/${id}/snooze`, body),
  cancelFollowup: (id: number) => request<FollowUpView>("POST", `/api/followups/${id}/cancel`),
};

export interface UploadHandle {
  result: Promise<Upload>;
  abort: () => void;
}

/** Sends one file as the raw request body. `fetch` cannot report upload progress, so this uses XHR. */
export function uploadFile(file: File, onProgress: (fraction: number) => void): UploadHandle {
  const xhr = new XMLHttpRequest();
  const result = new Promise<Upload>((resolve, reject) => {
    xhr.open("POST", `/api/uploads?name=${encodeURIComponent(file.name)}`);
    for (const [name, value] of Object.entries(authHeaders())) xhr.setRequestHeader(name, value);
    xhr.setRequestHeader("Content-Type", "application/octet-stream");
    xhr.upload.onprogress = (event) => {
      if (event.lengthComputable) onProgress(event.loaded / event.total);
    };
    xhr.onerror = () => reject(new Error("서버 연결 실패."));
    xhr.onabort = () => reject(new Error("취소됨."));
    xhr.onload = () => {
      if (xhr.status >= 200 && xhr.status < 300) {
        resolve(JSON.parse(xhr.responseText) as Upload);
        return;
      }
      let message = `올리기 실패 (${xhr.status}).`;
      try {
        const data = JSON.parse(xhr.responseText) as { error?: string };
        if (data.error) message = data.error;
      } catch {
        // Keep the generic message.
      }
      reject(xhr.status === 401 ? new AuthError(message) : new Error(message));
    };
    xhr.send(file);
  });
  return { result, abort: () => xhr.abort() };
}

const pictures = new Map<string, Promise<string>>();

/**
 * An object URL for a picture the server holds, fetched with the token
 * because `<img src>` cannot send it. Kept for the life of the page.
 */
export function pictureUrl(path: string): Promise<string> {
  let url = pictures.get(path);
  if (!url) {
    url = fetch(path, { headers: authHeaders() }).then(async (response) => {
      if (!response.ok) throw new Error(`picture failed (${response.status})`);
      return URL.createObjectURL(await response.blob());
    });
    url.catch(() => pictures.delete(path));
    pictures.set(path, url);
  }
  return url;
}

export type FetchedFile =
  | { kind: "ok"; contentType: string; blob: Blob }
  | { kind: "too_large"; size: number | null; message: string };

/** The URL of one of a task's saved screenshots (fetch it with [`pictureUrl`], which sends the token). */
export function screenPath(taskId: string, file: string): string {
  return `/api/tasks/${encodeURIComponent(taskId)}/screens/${encodeURIComponent(file)}`;
}

/** A file of the task for the preview panel. Over the server's size cap it comes back as `too_large`. */
export async function fetchTaskFile(taskId: string, path: string, from: "work" | "attachments"): Promise<FetchedFile> {
  const query = new URLSearchParams({ path });
  if (from === "attachments") query.set("from", "attachments");
  const response = await fetch(`/api/tasks/${encodeURIComponent(taskId)}/file?${query.toString()}`, {
    headers: authHeaders(),
  });
  if (response.status === 401) throw new AuthError("접근 토큰이 없거나 맞지 않음.");
  if (response.status === 413) {
    let data: { error?: string; size?: number } = {};
    try {
      data = (await response.json()) as { error?: string; size?: number };
    } catch {
      // Size and message stay unknown.
    }
    return { kind: "too_large", size: data.size ?? null, message: data.error ?? "파일이 커서 미리 보기 불가." };
  }
  if (!response.ok) {
    let message = `파일 불러오기 실패 (${response.status}).`;
    try {
      const data = (await response.json()) as { error?: string };
      if (data.error) message = data.error;
    } catch {
      // Keep the generic message.
    }
    throw new Error(message);
  }
  return { kind: "ok", contentType: response.headers.get("Content-Type") ?? "", blob: await response.blob() };
}

export interface StreamHandlers {
  onSnapshot: (snapshot: TaskSnapshot) => void;
  onEvent: (event: TaskEvent) => void;
}

/**
 * Reads a server-sent event stream until it ends, `onBlock` returns true
 * (reconnect), or `signal` aborts. Throws on a failed connection.
 */
async function readEvents(
  path: string,
  onBlock: (name: string, data: string) => boolean | void,
  signal: AbortSignal,
  opened: () => void,
): Promise<boolean> {
  const response = await fetch(path, {
    headers: authHeaders({ Accept: "text/event-stream" }),
    signal,
  });
  if (response.status === 401) throw new AuthError("접근 토큰이 없거나 맞지 않음.");
  if (!response.ok || !response.body) throw new Error(`stream failed (${response.status})`);
  opened();
  const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
  let buffer = "";
  let stop = false;
  while (!stop) {
    const { value, done } = await reader.read();
    if (done) break;
    buffer += value;
    let boundary: number;
    while (!stop && (boundary = buffer.indexOf("\n\n")) >= 0) {
      const block = buffer.slice(0, boundary);
      buffer = buffer.slice(boundary + 2);
      let name = "message";
      const data: string[] = [];
      for (const line of block.split("\n")) {
        if (line.startsWith("event:")) name = line.slice(6).trim();
        else if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /, ""));
      }
      stop = onBlock(name, data.join("\n")) === true;
    }
  }
  await reader.cancel().catch(() => undefined);
  // The server asked for a fresh start (`resync`, `reset`): reconnect at once.
  return stop;
}

/** Runs `connect` again after errors, with a growing pause, until `signal` aborts. */
async function keepFollowing(connect: (opened: () => void) => Promise<boolean>, signal: AbortSignal): Promise<void> {
  let delay = 500;
  while (!signal.aborted) {
    try {
      const asked = await connect(() => {
        delay = 500; // Connected, so the next pause starts small again.
      });
      if (asked) continue;
    } catch (error) {
      if (signal.aborted) return;
      if (error instanceof AuthError) throw error;
    }
    if (signal.aborted) return;
    await new Promise((resolve) => setTimeout(resolve, delay));
    delay = Math.min(delay * 2, 8000);
  }
}

/**
 * Follows a task's server-sent events until `signal` aborts. Reconnects
 * after network errors or a `resync`; each connection starts with a full
 * snapshot, so nothing is lost or shown twice.
 */
export async function followTask(id: string, handlers: StreamHandlers, signal: AbortSignal): Promise<void> {
  await keepFollowing(
    (opened) =>
      readEvents(
        `/api/tasks/${encodeURIComponent(id)}/events`,
        (name, data) => {
          if (name === "snapshot") handlers.onSnapshot(JSON.parse(data) as TaskSnapshot);
          else if (name === "event") handlers.onEvent(JSON.parse(data) as TaskEvent);
          else if (name === "resync") return true;
        },
        signal,
        opened,
      ),
    signal,
  );
}

export interface ThreadHandlers {
  onSnapshot: (snapshot: ThreadSnapshot) => void;
  onEntry: (entry: ThreadEntry) => void;
  onState: (state: ThreadState) => void;
}

/**
 * Follows the thread until `signal` aborts: a snapshot (the newest page and the state), then
 * each new entry and each change of state. Reconnects after errors, a `resync` or a `reset`
 * (entries were erased or brought back); every connection starts with a snapshot, so nothing
 * is lost, and its `epoch` says whether pages kept from before still hold.
 */
export async function followThread(handlers: ThreadHandlers, signal: AbortSignal): Promise<void> {
  await keepFollowing(
    (opened) =>
      readEvents(
        "/api/thread/events",
        (name, data) => {
          if (name === "snapshot") handlers.onSnapshot(JSON.parse(data) as ThreadSnapshot);
          else if (name === "entry") handlers.onEntry(JSON.parse(data) as ThreadEntry);
          else if (name === "state") handlers.onState(JSON.parse(data) as ThreadState);
          else if (name === "resync" || name === "reset") return true;
        },
        signal,
        opened,
      ),
    signal,
  );
}

/** Follows the events worth telling the user about, from every task, until `signal` aborts. */
export async function followNotable(onNotable: (event: Notable) => void, signal: AbortSignal): Promise<void> {
  await keepFollowing(
    (opened) =>
      readEvents(
        "/api/notable",
        (name, data) => {
          if (name === "notable") onNotable(JSON.parse(data) as Notable);
        },
        signal,
        opened,
      ),
    signal,
  );
}
