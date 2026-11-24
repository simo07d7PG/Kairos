// Talks to the Kairos server. Every request carries the access token that
// `kairos serve` prints in its link (`#token=...`).

import type {
  CreateTaskBody,
  Info,
  SaveKeyBody,
  Skill,
  TaskEvent,
  TaskSnapshot,
  TaskSummary,
} from "./types";

const TOKEN_KEY = "kairos.token";

export class AuthError extends Error {}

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
    try {
      const data = (await response.json()) as { error?: string };
      if (data.error) message = data.error;
    } catch {
      // Keep the generic message.
    }
    throw new Error(message);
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
  start: (prompt: string, workdir: string, askEveryCommand: boolean) =>
    request<TaskSummary>("POST", "/api/tasks", {
      prompt,
      workdir: workdir.trim() || null,
      ask_every_command: askEveryCommand,
    } satisfies CreateTaskBody),
  stop: (id: string) => request<void>("POST", `/api/tasks/${encodeURIComponent(id)}/stop`),
  remove: (id: string) => request<void>("DELETE", `/api/tasks/${encodeURIComponent(id)}`),
  resume: (id: string) => request<TaskSummary>("POST", `/api/tasks/${encodeURIComponent(id)}/resume`),
  sendMessage: (id: string, text: string) =>
    request<TaskSummary>("POST", `/api/tasks/${encodeURIComponent(id)}/messages`, { text }),
  approve: (id: string, requestId: number, approved: boolean) =>
    request<void>("POST", `/api/tasks/${encodeURIComponent(id)}/approvals/${requestId}`, { approved }),
  answer: (id: string, requestId: number, answer: string) =>
    request<void>("POST", `/api/tasks/${encodeURIComponent(id)}/answers/${requestId}`, { answer }),
};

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
