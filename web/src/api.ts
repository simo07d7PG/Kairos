// Talks to the Kairos server. Every request carries the access token that
// `kairos serve` prints in its link (`#token=...`).

import type {
  ConfigChanges,
  ConfigView,
  CreateTaskBody,
  DeletedSkills,
  EditBody,
  FileText,
  FolderDialogResult,
  HistoryItem,
  Info,
  MemoryList,
  MessageBody,
  OpenBody,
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
  Upload,
  Usage,
  VersionText,
} from "./types";

const TOKEN_KEY = "kairos.token";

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
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

function writeStorage(key: string, value: string | null): void {
  try {
    if (value === null) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    // Storage can be unavailable (private windows); the token then lasts for this page only.
  }
}

let token: string | null = null;

/** Takes the token from the link, stores it, and removes it from the address bar. */
export function initToken(): string | null {
  const match = /(?:^#|&)token=([0-9a-f]+)/i.exec(window.location.hash);
  if (match?.[1]) {
    token = match[1];
    writeStorage(TOKEN_KEY, token);
    history.replaceState(null, "", window.location.pathname + window.location.search);
  } else {
    token = readStorage(TOKEN_KEY);
  }
  return token;
}

export function clearToken(): void {
  token = null;
  writeStorage(TOKEN_KEY, null);
}

async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = { Authorization: `Bearer ${token ?? ""}` };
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

export const api = {
  info: () => request<Info>("GET", "/api/info"),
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
  deletedSkills: () => request<DeletedSkills>("GET", "/api/deleted-skills"),
  usage: (days: number) => request<Usage>("GET", `/api/usage?days=${days}`),
  rules: () => request<StoredRule[]>("GET", "/api/rules"),
  deleteRule: (id: string) => request<void>("DELETE", `/api/rules/${encodeURIComponent(id)}`),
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
    xhr.setRequestHeader("Authorization", `Bearer ${token ?? ""}`);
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
    url = fetch(path, { headers: { Authorization: `Bearer ${token ?? ""}` } }).then(async (response) => {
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
    headers: { Authorization: `Bearer ${token ?? ""}` },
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
 * Follows a task's server-sent events until `signal` aborts. Reconnects
 * after network errors or a `resync`; each connection starts with a full
 * snapshot, so nothing is lost or shown twice.
 */
export async function followTask(id: string, handlers: StreamHandlers, signal: AbortSignal): Promise<void> {
  let delay = 500;
  while (!signal.aborted) {
    try {
      const response = await fetch(`/api/tasks/${encodeURIComponent(id)}/events`, {
        headers: { Authorization: `Bearer ${token ?? ""}`, Accept: "text/event-stream" },
        signal,
      });
      if (response.status === 401) throw new AuthError("접근 토큰이 없거나 맞지 않습니다.");
      if (!response.ok || !response.body) throw new Error(`stream failed (${response.status})`);
      delay = 500;
      const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
      let buffer = "";
      let resync = false;
      while (!resync) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += value;
        let boundary: number;
        while ((boundary = buffer.indexOf("\n\n")) >= 0) {
          const block = buffer.slice(0, boundary);
          buffer = buffer.slice(boundary + 2);
          let name = "message";
          const data: string[] = [];
          for (const line of block.split("\n")) {
            if (line.startsWith("event:")) name = line.slice(6).trim();
            else if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /, ""));
          }
          if (name === "snapshot") handlers.onSnapshot(JSON.parse(data.join("\n")) as TaskSnapshot);
          else if (name === "event") handlers.onEvent(JSON.parse(data.join("\n")) as TaskEvent);
          else if (name === "resync") resync = true;
        }
      }
      await reader.cancel().catch(() => undefined);
    } catch (error) {
      if (signal.aborted) return;
      if (error instanceof AuthError) throw error;
    }
    if (signal.aborted) return;
    await new Promise((resolve) => setTimeout(resolve, delay));
    delay = Math.min(delay * 2, 8000);
  }
}
