// The page's theme: light, dark, or the system's, kept per viewer.

import { KEYS, readStored, writeStored } from "./storage";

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
