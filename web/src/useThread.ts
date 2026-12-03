// Follows the server's thread: its entries, with the time each happened, and the live state of
// the desk, the job lane and the cards. Older pages load on request. Nothing is kept in the
// browser: a reload, another window or a phone sees the same thread.

import { useCallback, useEffect, useRef, useState } from "react";
import { AuthError, api, followThread } from "./api";
import type { ThreadEntry, ThreadState } from "./types";

export interface ThreadData {
  /** Oldest first. Streamed text grows the entry it belongs to. */
  entries: ThreadEntry[];
  /** Older entries remain on the server. */
  hasMore: boolean;
  state: ThreadState | null;
  /** The first snapshot arrived. */
  loaded: boolean;
  /** The connection is down; it is being retried. */
  offline: boolean;
  loadingOlder: boolean;
  loadOlder: () => void;
  /** Drops the current try and connects again at once, instead of waiting for the next retry. */
  reconnect: () => void;
}

/** Adds an entry, or grows the entry a piece of streamed text belongs to. */
export function merge(entries: readonly ThreadEntry[], entry: ThreadEntry): ThreadEntry[] {
  const last = entries[entries.length - 1];
  if (last && last.seq === entry.seq) {
    const grown = grow(last, entry);
    return [...entries.slice(0, -1), grown];
  }
  if (last && entry.seq < last.seq) {
    const index = entries.findIndex((item) => item.seq === entry.seq);
    if (index >= 0) {
      const next = entries.slice();
      next[index] = grow(entries[index]!, entry);
      return next;
    }
    return [...entries, entry].sort((a, b) => a.seq - b.seq);
  }
  return [...entries, entry];
}

function grow(current: ThreadEntry, piece: ThreadEntry): ThreadEntry {
  const a = current.event;
  const b = piece.event;
  if ((a.type === "text" && b.type === "text") || (a.type === "thinking" && b.type === "thinking")) {
    return { ...current, event: { ...a, text: a.text + b.text } };
  }
  return piece;
}

export function useThread(onAuthError: () => void): ThreadData {
  const [entries, setEntries] = useState<ThreadEntry[]>([]);
  const [hasMore, setHasMore] = useState(false);
  const [state, setState] = useState<ThreadState | null>(null);
  const [loaded, setLoaded] = useState(false);
  const [offline, setOffline] = useState(false);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const authError = useRef(onAuthError);
  authError.current = onAuthError;
  const current = useRef<ThreadEntry[]>([]);
  current.current = entries;
  // The thread's epoch at the last snapshot: another one means entries were erased or brought
  // back, and the pages kept from before are dropped.
  const epoch = useRef<number | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    let alive = true;
    followThread(
      {
        onSnapshot: (snapshot) => {
          setOffline(false);
          setLoaded(true);
          setState(snapshot.state);
          const same = epoch.current === null || epoch.current === snapshot.epoch;
          epoch.current = snapshot.epoch;
          setEntries((before) => {
            const first = snapshot.entries[0]?.seq ?? Number.POSITIVE_INFINITY;
            // Pages loaded earlier stay when the connection comes back, unless the thread changed.
            const older = same ? before.filter((entry) => entry.seq < first) : [];
            if (older.length === 0) setHasMore(snapshot.has_more);
            return [...older, ...snapshot.entries];
          });
        },
        onEntry: (entry) => setEntries((before) => merge(before, entry)),
        onState: (next) => setState(next),
      },
      controller.signal,
    ).catch((error: unknown) => {
      if (error instanceof AuthError) authError.current();
    });
    // The follower retries by itself; a failed state request says the server is away.
    const check = () =>
      api.threadState().then(
        () => alive && setOffline(false),
        (error: unknown) => {
          if (!alive) return;
          if (error instanceof AuthError) authError.current();
          else setOffline(true);
        },
      );
    if (attempt > 0) void check();
    const probe = window.setInterval(check, 10_000);
    return () => {
      alive = false;
      controller.abort();
      window.clearInterval(probe);
    };
  }, [attempt]);

  const reconnect = useCallback(() => setAttempt((value) => value + 1), []);

  const loadOlder = useCallback(() => {
    const first = current.current[0];
    if (!first || loadingOlder) return;
    setLoadingOlder(true);
    api
      .thread(first.seq)
      .then((page) => {
        setEntries((before) => {
          const known = new Set(before.map((entry) => entry.seq));
          return [...page.entries.filter((entry) => !known.has(entry.seq)), ...before];
        });
        setHasMore(page.has_more);
      })
      .catch((error: unknown) => {
        if (error instanceof AuthError) authError.current();
      })
      .finally(() => setLoadingOlder(false));
  }, [loadingOlder]);

  return { entries, hasMore, state, loaded, offline, loadingOlder, loadOlder, reconnect };
}
