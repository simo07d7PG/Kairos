// Notifications in a plain browser tab (`kairos serve`): the server decides what is worth
// announcing; this turns those events into web Notifications once the user allowed them.
// In the desktop app the app shows toasts itself and this stays idle.

import { followNotable } from "./api";
import type { Notable } from "./types";

export type WebPermission = NotificationPermission | "unsupported";

export function webPermission(): WebPermission {
  return typeof Notification === "undefined" ? "unsupported" : Notification.permission;
}

/** Asks the browser for permission; must be called from a click. */
export async function askWebPermission(): Promise<WebPermission> {
  if (typeof Notification === "undefined") return "unsupported";
  try {
    return await Notification.requestPermission();
  } catch {
    return Notification.permission;
  }
}

const KIND_LABEL: Record<string, string> = {
  approval: "승인 필요",
  question: "질문",
  finished: "완료",
  failed: "실패",
  notice: "알림",
  proactive: "제안",
};

export function notificationTitle(event: Notable): string {
  return `${KIND_LABEL[event.kind] ?? "알림"} · ${event.title}`;
}

/** Shows one notification. Clicking it brings the tab forward and opens the conversation. */
export function showWebNotification(event: Notable, onOpen: (taskId: string) => void): void {
  if (webPermission() !== "granted") return;
  try {
    const note = new Notification(notificationTitle(event), {
      body: event.text,
      tag: `${event.task_id}:${event.kind}`,
    });
    note.onclick = () => {
      window.focus();
      onOpen(event.task_id);
      note.close();
    };
  } catch {
    // Some browsers refuse to construct one (for example on mobile); nothing else to do.
  }
}

/** Follows the server's events and shows the ones marked `show`, until `signal` aborts. */
export function followWebNotifications(onOpen: (taskId: string) => void, signal: AbortSignal): Promise<void> {
  return followNotable((event) => {
    if (event.show) showWebNotification(event, onOpen);
  }, signal);
}
