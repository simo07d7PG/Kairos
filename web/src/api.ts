// Talks to the Kairos server. Every request carries the access token that
// `kairos serve` prints in its link (`#token=...`).

import type {
  AnswerItemBody,
  BacklogBody,
  BacklogItem,
  BriefingBody,
  MoveBody,
  ProactiveStatus,
  ScheduleBody,
  ScheduleView,
  TickView,
  WatcherBody,
  WatcherView,
  ConfigChanges,
  ConfigView,
  CreateTaskBody,
  DeletedSkills,
  EditBody,
  FileText,
  FolderDialogResult,
  HistoryItem,
  ImportBody,
  ImportPreview,
  ImportResult,
  Info,
  ConnectionBody,
  ConnectionPatch,
  ConnectionsView,
  RecommendedView,
  ToolView,
  MemoryList,
  MessageBody,
  Notable,
  OpenBody,
  PresenceBody,
  Project,
  ProjectBody,
  Remember,
  SaveKeyBody,
  SearchHit,
  Skill,
  SkillDetail,
  StoredRule,
  TaskEvent,
  TaskOptions,
  TaskPatch,
  TaskSnapshot,
  TaskSummary,
  RemoteSettingsBody,
  RemoteView,
  SessionView,
  DeviceView,
  ResolveBody,
  SecurityView,
  Upload,
  UpdateStatus,
  Usage,
  VersionText,
} from "./types";

// The token and the guard secret are kept for this window only (session storage), never in
// local storage: that lives on disk, where a command run on this computer could read it.
const TOKEN_KEY = "kairos.token";
const GUARD_KEY = "kairos.guard";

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
/**
 * Set when this page was opened on the remote listener by a paired device. That device is
 * identified by an HttpOnly cookie the browser sends by itself; only the CSRF value is kept here.
 */
let remote: { name: string; csrf: string } | null = null;

/** This page is a paired phone (or other device), not the PC's own window. */
export function isRemote(): boolean {
  return remote !== null;
}

/** The name the PC gave this paired device. */
export function remoteName(): string {
  return remote?.name ?? "";
}

/**
 * On the remote listener: whether this browser is paired. `null` when the server has no such
 * route (the PC's own listener), so the page falls back to the access-token flow.
 */
export async function detectSession(): Promise<SessionView | null> {
  try {
    const response = await fetch("/api/session", { headers: { Accept: "application/json" } });
    if (!response.ok) return null;
    const data = (await response.json()) as SessionView;
    if (typeof data.paired !== "boolean") return null;
    if (data.paired && data.csrf) remote = { name: data.name ?? "", csrf: data.csrf };
    return data;
  } catch {
    return null;
  }
}

/** Enters the code shown on the PC. On success the browser holds the device cookie. */
export async function pairDevice(code: string, name: string): Promise<SessionView> {
  const response = await fetch("/api/pair", {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ code, name }),
  });
  let data: { error?: string } & Partial<SessionView> = {};
  try {
    data = (await response.json()) as typeof data;
  } catch {
    // Keep the generic message.
  }
  if (!response.ok || !data.csrf) {
    throw new ApiError(data.error ?? `등록하지 못했습니다 (${response.status}).`);
  }
  remote = { name: data.name ?? name, csrf: data.csrf };
  return data as SessionView;
}

/** Forgets the CSRF value after the server stopped accepting this device. */
export function forgetDevice(): void {
  remote = null;
}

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
  if (remote) return { "X-Kairos-CSRF": remote.csrf, ...extra };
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
  if (response.status === 401) throw new AuthError("접근 토큰이 없거나 맞지 않습니다.");
  if (!response.ok) {
    let message = `요청이 실패했습니다 (${response.status}).`;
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

/** Sends `body` as raw bytes and reads the JSON answer. */
async function rawRequest<T>(path: string, body: Blob): Promise<T> {
  const response = await fetch(path, {
    method: "POST",
    headers: authHeaders({ "Content-Type": "application/octet-stream" }),
    body,
  });
  if (response.status === 401) throw new AuthError("접근 토큰이 없거나 맞지 않습니다.");
  if (!response.ok) {
    let message = `요청이 실패했습니다 (${response.status}).`;
    try {
      const data = (await response.json()) as { error?: string };
      if (data.error) message = data.error;
    } catch {
      // Keep the generic message.
    }
    throw new ApiError(message);
  }
  return (await response.json()) as T;
}

/** Downloads a file the server builds. The name comes from the server's `Content-Disposition`. */
async function fileRequest(path: string): Promise<{ blob: Blob; name: string }> {
  const response = await fetch(path, { headers: authHeaders() });
  if (response.status === 401) throw new AuthError("접근 토큰이 없거나 맞지 않습니다.");
  if (!response.ok) {
    let message = `요청이 실패했습니다 (${response.status}).`;
    try {
      const data = (await response.json()) as { error?: string };
      if (data.error) message = data.error;
    } catch {
      // Keep the generic message.
    }
    throw new ApiError(message);
  }
  const named = /filename="([^"]+)"/.exec(response.headers.get("Content-Disposition") ?? "");
  return { blob: await response.blob(), name: named?.[1] ?? "kairos-skills.zip" };
}

export const api = {
  info: () => request<Info>("GET", "/api/info"),
  remoteView: () => request<RemoteView>("GET", "/api/remote"),
  saveRemote: (body: RemoteSettingsBody) => request<RemoteView>("PUT", "/api/remote/settings", body),
  startPairing: (host: string | null) =>
    request<NonNullable<RemoteView["pairing"]>>("POST", "/api/remote/pairing", { host }),
  cancelPairing: () => request<void>("DELETE", "/api/remote/pairing"),
  renameDevice: (id: string, name: string) =>
    request<DeviceView>("PATCH", `/api/remote/devices/${encodeURIComponent(id)}`, { name }),
  revokeDevice: (id: string) => request<void>("DELETE", `/api/remote/devices/${encodeURIComponent(id)}`),
  revokeAllDevices: () => request<void>("DELETE", "/api/remote/devices"),
  rotateCertificate: () => request<RemoteView>("POST", "/api/remote/certificate/rotate"),
  signOut: () => request<void>("POST", "/api/remote/sign-out"),
  security: () => request<SecurityView>("GET", "/api/security"),
  changeDiff: (id: number) => request<{ text: string }>("GET", `/api/security/changes/${id}`),
  resolveChange: (id: number, action: "keep" | "restore") =>
    request<void>("POST", `/api/security/changes/${id}/resolve`, { action } satisfies ResolveBody),
  saveKey: (key: string) => request<void>("PUT", "/api/key", { key } satisfies SaveKeyBody),
  deleteKey: () => request<void>("DELETE", "/api/key"),
  skills: () => request<Skill[]>("GET", "/api/skills"),
  tasks: () => request<TaskSummary[]>("GET", "/api/tasks"),
  task: (id: string) => request<TaskSnapshot>("GET", `/api/tasks/${encodeURIComponent(id)}`),
  start: (
    prompt: string,
    workdir: string,
    askEveryCommand: boolean,
    uploads: string[],
    projectId: string | null,
    options: TaskOptions | null = null,
  ) =>
    request<TaskSummary>("POST", "/api/tasks", {
      prompt,
      workdir: workdir.trim() || null,
      ask_every_command: askEveryCommand,
      uploads,
      project_id: projectId,
      options,
    } satisfies CreateTaskBody),
  stop: (id: string) => request<void>("POST", `/api/tasks/${encodeURIComponent(id)}/stop`),
  remove: (id: string) => request<void>("DELETE", `/api/tasks/${encodeURIComponent(id)}`),
  resume: (id: string) => request<TaskSummary>("POST", `/api/tasks/${encodeURIComponent(id)}/resume`),
  sendMessage: (id: string, text: string, uploads: string[]) =>
    request<TaskSummary>("POST", `/api/tasks/${encodeURIComponent(id)}/messages`, {
      text,
      uploads,
    } satisfies MessageBody),
  /** A message to a running task is queued; to an ended one it starts a new run. */
  cancelQueued: (id: string, message: number) =>
    request<void>("DELETE", `/api/tasks/${encodeURIComponent(id)}/messages/${message}`),
  regenerate: (id: string) => request<TaskSummary>("POST", `/api/tasks/${encodeURIComponent(id)}/regenerate`),
  editLast: (id: string, text: string) =>
    request<TaskSummary>("POST", `/api/tasks/${encodeURIComponent(id)}/edit`, { text } satisfies EditBody),
  update: (id: string, patch: TaskPatch) =>
    request<TaskSummary>("PATCH", `/api/tasks/${encodeURIComponent(id)}`, patch),
  search: (query: string) => request<SearchHit[]>("GET", `/api/search?q=${encodeURIComponent(query)}`),
  projects: () => request<Project[]>("GET", "/api/projects"),
  createProject: (body: ProjectBody) => request<Project>("POST", "/api/projects", body),
  updateProject: (id: string, body: ProjectBody) =>
    request<Project>("PATCH", `/api/projects/${encodeURIComponent(id)}`, body),
  deleteProject: (id: string) => request<void>("DELETE", `/api/projects/${encodeURIComponent(id)}`),
  /** Opens a result in its default app, or shows it in the file manager. No path: the working folder. */
  open: (id: string, path: string | null, reveal: boolean) =>
    request<void>("POST", `/api/tasks/${encodeURIComponent(id)}/open`, { path, reveal } satisfies OpenBody),
  /** Opens the native folder dialog on the PC that runs the server. `path` is null when cancelled. */
  pickFolder: (start: string | null) =>
    request<FolderDialogResult>("POST", "/api/dialogs/folder", { start }),
  approve: (id: string, requestId: number, approved: boolean, remember: Remember | null = null) =>
    request<void>("POST", `/api/tasks/${encodeURIComponent(id)}/approvals/${requestId}`, { approved, remember }),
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
  memory: () => request<MemoryList>("GET", "/api/memory"),
  memoryFile: (path: string) => request<FileText>("GET", `/api/memory/file?path=${encodeURIComponent(path)}`),
  writeMemory: (path: string, text: string, create: boolean) =>
    request<void>("PUT", "/api/memory/file", { path, text, create }),
  deleteMemory: (path: string) => request<void>("DELETE", `/api/memory/file?path=${encodeURIComponent(path)}`),
  renameMemory: (from: string, to: string) => request<void>("POST", "/api/memory/rename", { from, to }),
  memoryHistory: (path: string) =>
    request<HistoryItem[]>("GET", `/api/memory/history?path=${encodeURIComponent(path)}`),
  memoryVersion: (path: string, version: string) =>
    request<VersionText>(
      "GET",
      `/api/memory/version?path=${encodeURIComponent(path)}&version=${encodeURIComponent(version)}`,
    ),
  restoreMemory: (path: string, version: string) =>
    request<void>("POST", "/api/memory/restore", { path, version }),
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
  exportSkills: (names: string[] | "all") =>
    fileRequest(
      names === "all"
        ? "/api/skill-exchange/export?all=true"
        : `/api/skill-exchange/export?names=${encodeURIComponent(names.join(","))}`,
    ),
  previewSkillImport: (file: File) =>
    rawRequest<ImportPreview>(`/api/skill-exchange/preview?name=${encodeURIComponent(file.name)}`, file),
  importSkills: (body: ImportBody) => request<ImportResult>("POST", "/api/skill-exchange/import", body),
  skillFile: (name: string, path: string) =>
    request<FileText>("GET", `/api/skills/${encodeURIComponent(name)}/file?path=${encodeURIComponent(path)}`),
  deletedSkills: () => request<DeletedSkills>("GET", "/api/deleted-skills"),
  usage: (days: number) => request<Usage>("GET", `/api/usage?days=${days}`),
  rules: () => request<StoredRule[]>("GET", "/api/rules"),
  deleteRule: (id: string) => request<void>("DELETE", `/api/rules/${encodeURIComponent(id)}`),
  /** The new-version notice: off until `app.update_url` is set. */
  updateStatus: () => request<UpdateStatus>("GET", "/api/update"),
  /** Checks the update address now (nothing is requested while none is set). */
  checkUpdate: () => request<UpdateStatus>("POST", "/api/update/check"),
  /** Opens the download page of the version found, in the system browser. */
  openUpdate: () => request<void>("POST", "/api/update/open"),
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
  /** What the page shows, so the server does not announce what the user is looking at. */
  presence: (body: PresenceBody) => request<void>("PUT", "/api/presence", body),
  schedules: () => request<ScheduleView[]>("GET", "/api/schedules"),
  createSchedule: (body: ScheduleBody) => request<ScheduleView>("POST", "/api/schedules", body),
  updateSchedule: (id: string, body: ScheduleBody) =>
    request<ScheduleView>("PATCH", `/api/schedules/${encodeURIComponent(id)}`, body),
  deleteSchedule: (id: string) => request<void>("DELETE", `/api/schedules/${encodeURIComponent(id)}`),
  runSchedule: (id: string) => request<TaskSummary>("POST", `/api/schedules/${encodeURIComponent(id)}/run`),
  backlog: () => request<BacklogItem[]>("GET", "/api/backlog"),
  createBacklog: (body: BacklogBody) => request<BacklogItem>("POST", "/api/backlog", body),
  updateBacklog: (id: string, body: BacklogBody) =>
    request<BacklogItem>("PATCH", `/api/backlog/${encodeURIComponent(id)}`, body),
  deleteBacklog: (id: string) => request<void>("DELETE", `/api/backlog/${encodeURIComponent(id)}`),
  startBacklog: (id: string) => request<TaskSummary>("POST", `/api/backlog/${encodeURIComponent(id)}/start`),
  moveBacklog: (id: string, before: string | null) =>
    request<void>("POST", `/api/backlog/${encodeURIComponent(id)}/move`, { before } satisfies MoveBody),
  answerBacklog: (id: string, answer: string) =>
    request<BacklogItem>("POST", `/api/backlog/${encodeURIComponent(id)}/answer`, { answer } satisfies AnswerItemBody),
  watchers: () => request<WatcherView[]>("GET", "/api/watchers"),
  createWatcher: (body: WatcherBody) => request<WatcherView>("POST", "/api/watchers", body),
  updateWatcher: (id: string, body: WatcherBody) =>
    request<WatcherView>("PATCH", `/api/watchers/${encodeURIComponent(id)}`, body),
  deleteWatcher: (id: string) => request<void>("DELETE", `/api/watchers/${encodeURIComponent(id)}`),
  runWatcher: (id: string) => request<TaskSummary>("POST", `/api/watchers/${encodeURIComponent(id)}/run`),
  watcherRuns: (id: string) => request<TaskSummary[]>("GET", `/api/watchers/${encodeURIComponent(id)}/runs`),
  proactive: () => request<ProactiveStatus>("GET", "/api/proactive"),
  tickNow: () => request<TickView>("POST", "/api/proactive/tick"),
  briefingOffer: (accept: boolean) =>
    request<ScheduleView | undefined>("POST", "/api/proactive/briefing", { accept } satisfies BriefingBody),
  answer: (id: string, requestId: number, answer: string) =>
    request<void>("POST", `/api/tasks/${encodeURIComponent(id)}/answers/${requestId}`, { answer }),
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
    xhr.onerror = () => reject(new Error("서버에 연결하지 못했습니다."));
    xhr.onabort = () => reject(new Error("취소했습니다."));
    xhr.onload = () => {
      if (xhr.status >= 200 && xhr.status < 300) {
        resolve(JSON.parse(xhr.responseText) as Upload);
        return;
      }
      let message = `올리지 못했습니다 (${xhr.status}).`;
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
  if (response.status === 401) throw new AuthError("접근 토큰이 없거나 맞지 않습니다.");
  if (response.status === 413) {
    let data: { error?: string; size?: number } = {};
    try {
      data = (await response.json()) as { error?: string; size?: number };
    } catch {
      // Size and message stay unknown.
    }
    return { kind: "too_large", size: data.size ?? null, message: data.error ?? "파일이 커서 미리 볼 수 없습니다." };
  }
  if (!response.ok) {
    let message = `파일을 불러오지 못했습니다 (${response.status}).`;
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
): Promise<void> {
  const response = await fetch(path, {
    headers: authHeaders({ Accept: "text/event-stream" }),
    signal,
  });
  if (response.status === 401) throw new AuthError("접근 토큰이 없거나 맞지 않습니다.");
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
}

/** Runs `connect` again after errors, with a growing pause, until `signal` aborts. */
async function keepFollowing(connect: (opened: () => void) => Promise<void>, signal: AbortSignal): Promise<void> {
  let delay = 500;
  while (!signal.aborted) {
    try {
      await connect(() => {
        delay = 500; // Connected, so the next pause starts small again.
      });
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
