// Voice input, pure parts: which route a page has, the listening state machine, language and
// error mapping, and how a transcript is merged into a text box at the caret. Kairos handles
// no audio: Windows voice typing (the app) or the browser's speech recognition does.

export type VoiceRoute = "windows" | "browser";

export interface VoiceSettings {
  enabled: boolean;
  language: string;
  /** The app can open Windows voice typing (`/api/info` `voice.windows`). */
  windows: boolean;
}

/** The recognition object of the Web Speech API, as far as this page uses it. */
export interface Recognition {
  lang: string;
  continuous: boolean;
  interimResults: boolean;
  onstart: (() => void) | null;
  onresult: ((event: RecognitionEvent) => void) | null;
  onerror: ((event: { error: string }) => void) | null;
  onend: (() => void) | null;
  start(): void;
  stop(): void;
  abort(): void;
}

export interface RecognitionEvent {
  results: ArrayLike<ArrayLike<{ transcript: string }> & { isFinal: boolean }>;
}

export type RecognitionConstructor = new () => Recognition;

export function recognitionConstructor(scope: object = window): RecognitionConstructor | null {
  const holder = scope as { SpeechRecognition?: RecognitionConstructor; webkitSpeechRecognition?: RecognitionConstructor };
  return holder.SpeechRecognition ?? holder.webkitSpeechRecognition ?? null;
}

/** Windows voice typing in the app; the browser's recognition in a tab; otherwise no button. */
export function chooseRoute(
  settings: VoiceSettings | null | undefined,
  host: string,
  browserSupport: boolean,
): VoiceRoute | null {
  if (!settings?.enabled) return null;
  if (host === "desktop") return settings.windows ? "windows" : null;
  return browserSupport ? "browser" : null;
}

/** `auto` follows the system language (Korean unless the system says English). */
export function resolveLanguage(setting: string, systemLanguage: string): string {
  if (setting === "ko-KR" || setting === "en-US") return setting;
  return systemLanguage.toLowerCase().startsWith("en") ? "en-US" : "ko-KR";
}

/** A message for the user, or `null` for a stop the user asked for. */
export function speechErrorMessage(code: string): string | null {
  switch (code) {
    case "aborted":
      return null;
    case "not-allowed":
    case "service-not-allowed":
      return "마이크를 쓸 수 없어요. 브라우저의 사이트 설정에서 마이크를 허용해 주세요.";
    case "no-speech":
      return "음성이 들리지 않았어요. 마이크가 켜져 있는지 확인하고 다시 눌러 주세요.";
    case "audio-capture":
      return "마이크를 찾지 못했어요. 마이크가 연결되어 있는지 확인해 주세요.";
    case "network":
      return "음성 인식 서비스에 연결하지 못했어요. 인터넷 연결을 확인해 주세요.";
    case "language-not-supported":
      return "이 브라우저는 고르신 언어의 음성 인식을 지원하지 않아요.";
    default:
      return "음성 인식이 멈췄어요. 다시 해 주세요.";
  }
}

// ---- the listening state ----

export type VoicePhase = "idle" | "starting" | "listening" | "error";

export interface VoiceState {
  phase: VoicePhase;
  error: string | null;
}

export type VoiceEvent =
  | { type: "start" }
  | { type: "started" }
  | { type: "stop" }
  | { type: "end" }
  | { type: "fail"; message: string }
  | { type: "dismiss" };

export const VOICE_IDLE: VoiceState = { phase: "idle", error: null };

export function voiceReducer(state: VoiceState, event: VoiceEvent): VoiceState {
  switch (event.type) {
    case "start":
      return state.phase === "starting" || state.phase === "listening" ? state : { phase: "starting", error: null };
    case "started":
      return state.phase === "starting" ? { phase: "listening", error: null } : state;
    case "stop":
    case "end":
      // The end that follows an error keeps the error on screen.
      return state.phase === "error" ? state : VOICE_IDLE;
    case "fail":
      return { phase: "error", error: event.message };
    case "dismiss":
      return state.phase === "error" ? VOICE_IDLE : state;
  }
}

export function isActive(state: VoiceState): boolean {
  return state.phase === "starting" || state.phase === "listening";
}

// ---- merging into the text box ----

export interface Anchor {
  text: string;
  start: number;
  end: number;
}

export interface Merged {
  text: string;
  /** Caret position after the inserted words. */
  caret: number;
}

/** Puts `spoken` at the selection of `anchor` (replacing a selected range), spaced from its neighbours. */
export function mergeTranscript(anchor: Anchor, spoken: string): Merged {
  const start = Math.max(0, Math.min(anchor.start, anchor.text.length));
  const end = Math.max(start, Math.min(anchor.end, anchor.text.length));
  const before = anchor.text.slice(0, start);
  const after = anchor.text.slice(end);
  const words = spoken.trim();
  if (!words) return { text: before + after, caret: before.length };
  const lead = before !== "" && !/\s$/.test(before) ? " " : "";
  const tail = after !== "" && !/^\s/.test(after) ? " " : "";
  const text = before + lead + words + tail + after;
  return { text, caret: before.length + lead.length + words.length };
}

/** The words of the results from index `from` on, interim ones included, as one line. */
export function transcriptFrom(results: ArrayLike<ArrayLike<{ transcript: string }>>, from: number): string {
  const parts: string[] = [];
  for (let index = from; index < results.length; index += 1) {
    const best = results[index]?.[0]?.transcript?.trim();
    if (best) parts.push(best);
  }
  return parts.join(" ");
}

/** Ctrl+Shift+M (Cmd+Shift+M on a Mac) toggles voice input in a text box. */
export function isVoiceShortcut(event: { key: string; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean; altKey: boolean }): boolean {
  return event.key.toLowerCase() === "m" && event.shiftKey && !event.altKey && (event.ctrlKey || event.metaKey);
}

export const SILENCE_MS = 6000;

export const WINDOWS_PANEL_NOTE = "Windows 음성 입력 창이 열렸어요. 말씀하세요. 닫으시려면 다시 누르거나 Win+H를 눌러 주세요.";
