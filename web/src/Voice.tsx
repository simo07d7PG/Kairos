// Speaking a task instead of typing it. In the desktop app the button opens Windows voice
// typing (it types into the focused box, in Korean too); in a browser it uses the browser's
// speech recognition and shows the words live. Nothing is sent: the user reads the text and
// presses Enter.

import { useCallback, useEffect, useReducer, useRef, useState, type KeyboardEvent, type RefObject } from "react";
import { AuthError, api } from "./api";
import { Icon } from "./icons";
import type { Info } from "./types";
import {
  SILENCE_MS,
  VOICE_IDLE,
  WINDOWS_PANEL_NOTE,
  chooseRoute,
  isActive,
  isVoiceShortcut,
  mergeTranscript,
  recognitionConstructor,
  resolveLanguage,
  speechErrorMessage,
  transcriptFrom,
  voiceReducer,
  type Anchor,
  type Recognition,
  type VoiceRoute,
  type VoiceState,
} from "./voiceLogic";

const WINDOWS_NOTE_MS = 8000;

export interface Voice {
  route: VoiceRoute | null;
  state: VoiceState;
  active: boolean;
  toggle: () => void;
  stop: () => void;
  dismiss: () => void;
  /** Handles Ctrl+Shift+M and Esc in the text box; true when the key was used. */
  onKey: (event: KeyboardEvent<HTMLTextAreaElement>) => boolean;
}

interface Session {
  recognition: Recognition;
  anchor: Anchor;
  /** Results before this index are already in the text. */
  from: number;
  /** The text this session last wrote, to notice edits made meanwhile. */
  written: string | null;
  composing: boolean;
  silence: number | null;
  cleanup: () => void;
}

interface Options {
  info: Info | null;
  input: RefObject<HTMLTextAreaElement | null>;
  /** Replaces the whole text of the box. */
  setText: (text: string) => void;
  /** Called just before voice input starts (the quick window keeps itself open). */
  beforeStart?: () => void;
}

export function useVoice({ info, input, setText, beforeStart }: Options): Voice {
  const [state, dispatch] = useReducer(voiceReducer, VOICE_IDLE);
  const session = useRef<Session | null>(null);
  const timer = useRef<number | null>(null);
  const setTextRef = useRef(setText);
  setTextRef.current = setText;
  const beforeRef = useRef(beforeStart);
  beforeRef.current = beforeStart;

  const route = chooseRoute(info?.voice, info?.app.host ?? "browser", recognitionConstructor() !== null);
  const language = resolveLanguage(info?.voice.language ?? "auto", navigator.language || "ko-KR");

  const clearTimer = useCallback(() => {
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = null;
  }, []);

  const stop = useCallback(() => {
    clearTimer();
    const current = session.current;
    if (current) {
      try {
        current.recognition.stop();
      } catch {
        // Already stopped.
      }
    }
    dispatch({ type: "stop" });
  }, [clearTimer]);

  useEffect(
    () => () => {
      clearTimer();
      const current = session.current;
      session.current = null;
      if (!current) return;
      current.cleanup();
      try {
        current.recognition.abort();
      } catch {
        // Already stopped.
      }
    },
    [clearTimer],
  );

  const startBrowser = useCallback(() => {
    const Ctor = recognitionConstructor();
    const element = input.current;
    if (!Ctor || !element) return;
    beforeRef.current?.();
    element.focus();
    const recognition = new Ctor();
    recognition.lang = language;
    recognition.continuous = true;
    recognition.interimResults = true;
    const current: Session = {
      recognition,
      anchor: { text: element.value, start: element.selectionStart, end: element.selectionEnd },
      from: 0,
      written: null,
      composing: false,
      silence: null,
      cleanup: () => undefined,
    };
    const onStartComposing = () => {
      current.composing = true;
    };
    const onEndComposing = () => {
      current.composing = false;
    };
    element.addEventListener("compositionstart", onStartComposing);
    element.addEventListener("compositionend", onEndComposing);
    current.cleanup = () => {
      element.removeEventListener("compositionstart", onStartComposing);
      element.removeEventListener("compositionend", onEndComposing);
    };
    const armSilence = () => {
      if (timer.current !== null) window.clearTimeout(timer.current);
      timer.current = window.setTimeout(stop, SILENCE_MS);
    };
    recognition.onstart = () => {
      dispatch({ type: "started" });
      armSilence();
    };
    recognition.onresult = (event) => {
      dispatch({ type: "started" });
      armSilence();
      // Text that is being composed (Korean IME) is left alone; the next result picks up.
      if (current.composing || element.isConnected === false) return;
      if (current.written !== null && element.value !== current.written) {
        // The user typed or moved the caret meanwhile: continue from what is there now.
        current.anchor = { text: element.value, start: element.selectionStart, end: element.selectionEnd };
        current.from = event.results.length;
        current.written = null;
        return;
      }
      const merged = mergeTranscript(current.anchor, transcriptFrom(event.results, current.from));
      current.written = merged.text;
      setTextRef.current(merged.text);
      window.requestAnimationFrame(() => {
        if (element.value === merged.text) element.setSelectionRange(merged.caret, merged.caret);
      });
    };
    recognition.onerror = (event) => {
      const message = speechErrorMessage(event.error);
      if (message) dispatch({ type: "fail", message });
    };
    recognition.onend = () => {
      clearTimer();
      current.cleanup();
      if (session.current === current) session.current = null;
      dispatch({ type: "end" });
    };
    session.current = current;
    dispatch({ type: "start" });
    try {
      recognition.start();
    } catch {
      current.cleanup();
      session.current = null;
      dispatch({ type: "fail", message: speechErrorMessage("other") ?? "" });
    }
  }, [input, language, stop, clearTimer]);

  const startWindows = useCallback(async () => {
    const element = input.current;
    beforeRef.current?.();
    element?.focus();
    dispatch({ type: "start" });
    try {
      await api.startDictation();
      dispatch({ type: "started" });
      clearTimer();
      timer.current = window.setTimeout(() => dispatch({ type: "end" }), WINDOWS_NOTE_MS);
    } catch (error) {
      if (error instanceof AuthError) throw error;
      dispatch({ type: "fail", message: error instanceof Error ? error.message : String(error) });
    }
  }, [input, clearTimer]);

  const toggle = useCallback(() => {
    if (route === null) return;
    if (route === "browser") {
      if (isActive(state)) stop();
      else startBrowser();
      return;
    }
    // Win+H opens and closes the panel, so a second press closes it.
    if (state.phase === "listening") {
      clearTimer();
      api.startDictation().catch(() => undefined);
      dispatch({ type: "stop" });
    } else if (state.phase !== "starting") {
      void startWindows().catch(() => undefined);
    }
  }, [route, state, stop, startBrowser, startWindows, clearTimer]);

  const dismiss = useCallback(() => dispatch({ type: "dismiss" }), []);

  const onKey = useCallback(
    (event: KeyboardEvent<HTMLTextAreaElement>): boolean => {
      if (route === null) return false;
      if (isVoiceShortcut(event.nativeEvent)) {
        event.preventDefault();
        toggle();
        return true;
      }
      if (event.key === "Escape" && route === "browser" && isActive(state)) {
        // Stops listening first; the quick window stays open for this key press.
        event.preventDefault();
        event.stopPropagation();
        stop();
        return true;
      }
      return false;
    },
    [route, state, toggle, stop],
  );

  return { route, state, active: isActive(state), toggle, stop, dismiss, onKey };
}

/** The microphone button; renders nothing where this page has no way to listen. */
export function VoiceButton({ voice, disabled }: { voice: Voice; disabled?: boolean }) {
  if (voice.route === null) return null;
  const label = voice.active ? "음성 입력 멈추기" : "음성으로 입력";
  const how =
    voice.route === "windows" ? "Windows 음성 입력을 열어요" : "브라우저 음성 인식을 써요";
  return (
    <button
      type="button"
      className={`attach-button voice-button ${voice.active ? "listening" : ""} ${voice.state.phase === "error" ? "failed" : ""}`}
      aria-pressed={voice.active}
      aria-label={label}
      title={`${label} (Ctrl+Shift+M) · ${how}`}
      disabled={disabled}
      onClick={voice.toggle}
    >
      <Icon name="mic" size={18} />
    </button>
  );
}

/** "0:04": how long it has been listening. */
function elapsed(ms: number): string {
  const seconds = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, "0")}`;
}

/** Seconds since listening began, ticking while it lasts. */
function useListeningTime(listening: boolean): number {
  const [since, setSince] = useState<number | null>(null);
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!listening) {
      setSince(null);
      return;
    }
    const start = Date.now();
    setSince(start);
    setNow(start);
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [listening]);
  return since === null ? 0 : now - since;
}

/** What voice input is doing, or why it stopped: while listening, a red dot and the time. */
export function VoiceStatus({ voice }: { voice: Voice }) {
  const listening = voice.route !== null && voice.state.phase === "listening";
  const time = useListeningTime(listening);
  if (voice.route === null) return null;
  const { phase, error } = voice.state;
  if (phase === "error" && error) {
    return (
      <p className="voice-status bad" role="alert">
        <span>{error}</span>
        <button type="button" className="link" onClick={voice.dismiss}>
          닫기
        </button>
      </p>
    );
  }
  if (phase === "starting") {
    return (
      <p className="voice-status" role="status">
        <span className="voice-dot" aria-hidden="true" />
        마이크를 준비하는 중…
      </p>
    );
  }
  if (phase === "listening") {
    return (
      <p className="voice-status is-listening" role="status">
        <span className="voice-dot on" aria-hidden="true" />
        <b>듣는 중</b>
        <span className="num" aria-label={`${Math.floor(time / 1000)}초`}>
          {elapsed(time)}
        </span>
        <span className="voice-how" title={voice.route === "windows" ? WINDOWS_PANEL_NOTE : undefined}>
          {voice.route === "windows" ? "Windows 음성 입력 · Win+H로 닫아요" : "Esc로 멈추고 Enter로 보내요"}
        </span>
      </p>
    );
  }
  return null;
}
