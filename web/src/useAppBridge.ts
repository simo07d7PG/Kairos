// How the page cooperates with the app around it: it tells the server what the user is
// looking at, follows commands the app sends as a link fragment (`#task=…`, `#new=…`), and
// shows web notifications when it runs in a plain browser tab.

import { useEffect, useRef } from "react";
import { AuthError, api } from "./api";
import { followWebNotifications, webPermission } from "./notifications";

/** How often the page repeats what it shows; the server forgets reports after a minute. */
const PRESENCE_EVERY_MS = 20_000;

/** Reports the open conversation and whether this page has the focus. */
export function usePresence(active: boolean, taskId: string | null): void {
  const latest = useRef(taskId);
  latest.current = taskId;
  useEffect(() => {
    if (!active) return;
    const send = () => {
      const focused = document.visibilityState === "visible" && document.hasFocus();
      api.presence({ task: latest.current, focused }).catch((error: unknown) => {
        if (error instanceof AuthError) return;
      });
    };
    send();
    const timer = window.setInterval(send, PRESENCE_EVERY_MS);
    window.addEventListener("focus", send);
    window.addEventListener("blur", send);
    document.addEventListener("visibilitychange", send);
    return () => {
      window.clearInterval(timer);
      window.removeEventListener("focus", send);
      window.removeEventListener("blur", send);
      document.removeEventListener("visibilitychange", send);
    };
  }, [active, taskId]);
}

export type HashCommand = { kind: "task"; id: string } | { kind: "new" };

/** Reads a command the app put in the address fragment. */
export function parseHashCommand(hash: string): HashCommand | null {
  const task = /^#task=(.+)$/.exec(hash);
  if (task?.[1]) {
    try {
      return { kind: "task", id: decodeURIComponent(task[1]) };
    } catch {
      return null;
    }
  }
  if (/^#new(=|$)/.test(hash)) return { kind: "new" };
  return null;
}

/** Runs commands from the app (open a conversation, start a new one), then clears the fragment. */
export function useHashCommands(run: (command: HashCommand) => void): void {
  const handler = useRef(run);
  handler.current = run;
  useEffect(() => {
    function check() {
      const command = parseHashCommand(window.location.hash);
      if (!command) return;
      history.replaceState(null, "", window.location.pathname + window.location.search);
      handler.current(command);
    }
    check();
    window.addEventListener("hashchange", check);
    return () => window.removeEventListener("hashchange", check);
  }, []);
}

/** In a browser tab with permission granted, follows the server's events and shows notifications. */
export function useWebNotifications(enabled: boolean, onOpen: (taskId: string) => void): void {
  const open = useRef(onOpen);
  open.current = onOpen;
  useEffect(() => {
    if (!enabled || webPermission() !== "granted") return;
    const stop = new AbortController();
    followWebNotifications((id) => open.current(id), stop.signal).catch(() => undefined);
    return () => stop.abort();
  }, [enabled]);
}

/**
 * On a phone the on-screen keyboard covers part of the page. The layout follows the visible
 * area (`--vvh`), so the composer stays above the keyboard and the page does not scroll
 * behind it. Only touch screens opt in; desktop windows keep plain `100%`.
 */
export function useViewportFit(): void {
  useEffect(() => {
    const viewport = window.visualViewport;
    if (!viewport || !window.matchMedia("(pointer: coarse)").matches) return;
    const root = document.documentElement;
    const fit = () => {
      root.style.setProperty("--vvh", `${Math.round(viewport.height)}px`);
      // Safari scrolls the page to the focused field; the layout already fits, so undo it.
      if (viewport.offsetTop > 0) window.scrollTo(0, 0);
    };
    fit();
    viewport.addEventListener("resize", fit);
    viewport.addEventListener("scroll", fit);
    return () => {
      viewport.removeEventListener("resize", fit);
      viewport.removeEventListener("scroll", fit);
      root.style.removeProperty("--vvh");
    };
  }, []);
}
