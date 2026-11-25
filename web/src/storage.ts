// Small per-viewer conveniences kept in localStorage. Storage can be blocked
// or throw (private windows), so every access is wrapped and optional.

export const KEYS = {
  selected: "kairos.selected",
  project: "kairos.project",
  sidebarCollapsed: "kairos.sidebarCollapsed",
  workdir: "kairos.workdir",
  askEveryCommand: "kairos.askEveryCommand",
  recentFolders: "kairos.recentFolders",
  /** The new shell: the pinned thread's id, as a fallback when it could not be marked. */
  thread: "kairos.thread",
  /** `light` or `dark`; absent follows the system. */
  theme: "kairos.theme",
  /** `classic` keeps the old shell. */
  shell: "kairos.shell",
  /** Prefix of the times this device saw a task's items arrive. */
  seen: "kairos.seen.",
  /** Reviews the owner marked as looked at. */
  acknowledged: "kairos.acknowledged",
} as const;

export function readStored(key: string): string | null {
  try {
    return localStorage.getItem(key);
  } catch {
    return null;
  }
}

export function writeStored(key: string, value: string | null): void {
  try {
    if (value === null) localStorage.removeItem(key);
    else localStorage.setItem(key, value);
  } catch {
    // Not essential.
  }
}

const RECENT_LIMIT = 5;

/** The last folders a task was started in, newest first. */
export function readRecentFolders(): string[] {
  try {
    const parsed: unknown = JSON.parse(readStored(KEYS.recentFolders) ?? "[]");
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((item): item is string => typeof item === "string" && item !== "").slice(0, RECENT_LIMIT);
  } catch {
    return [];
  }
}

export function rememberFolder(path: string): string[] {
  const clean = path.trim();
  if (!clean) return readRecentFolders();
  const same = (a: string, b: string) => a.replace(/[\\/]+$/, "").toLowerCase() === b.replace(/[\\/]+$/, "").toLowerCase();
  const next = [clean, ...readRecentFolders().filter((item) => !same(item, clean))].slice(0, RECENT_LIMIT);
  writeStored(KEYS.recentFolders, JSON.stringify(next));
  return next;
}
