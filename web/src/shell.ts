// Which shell the page shows. The new one is the default; the old one stays reachable with
// `#classic` (or the switch in the drawer) until the server's conversation model changes.

import { KEYS, readStored, writeStored } from "./storage";

/** Reads `#classic` / `#v2` from the link (and keeps the choice), then answers. */
export function wantsClassic(): boolean {
  const parts = window.location.hash.replace(/^#/, "").split("&").filter(Boolean);
  if (parts.includes("classic")) writeStored(KEYS.shell, "classic");
  if (parts.includes("v2")) writeStored(KEYS.shell, null);
  const rest = parts.filter((part) => part !== "classic" && part !== "v2");
  if (rest.length !== parts.length) {
    const { pathname, search } = window.location;
    history.replaceState(null, "", pathname + search + (rest.length > 0 ? `#${rest.join("&")}` : ""));
  }
  return readStored(KEYS.shell) === "classic";
}

export function switchShell(to: "classic" | "new"): void {
  writeStored(KEYS.shell, to === "classic" ? "classic" : null);
  window.location.reload();
}

export type Theme = "light" | "dark";

export function storedTheme(): Theme | null {
  const value = readStored(KEYS.theme);
  return value === "light" || value === "dark" ? value : null;
}

/** Writes the theme on <html>, so it wins over the system setting both ways. */
export function applyTheme(theme: Theme | null): void {
  const root = document.documentElement;
  if (theme) root.dataset.theme = theme;
  else delete root.dataset.theme;
}

export function effectiveTheme(): Theme {
  const set = document.documentElement.dataset.theme;
  if (set === "light" || set === "dark") return set;
  return window.matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light";
}

export function toggleTheme(): Theme {
  const next: Theme = effectiveTheme() === "dark" ? "light" : "dark";
  const root = document.documentElement;
  // One frame without transitions, so nothing fades halfway between the two themes.
  root.classList.add("k-swap");
  applyTheme(next);
  writeStored(KEYS.theme, next);
  requestAnimationFrame(() => requestAnimationFrame(() => root.classList.remove("k-swap")));
  return next;
}
