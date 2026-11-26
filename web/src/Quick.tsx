// The quick-entry window: a small always-on-top window the desktop app opens from a global
// shortcut. It is the same page as the main window (`#quick`), reduced to the composer:
// Enter writes in the thread (the desk answers there) and closes the window, Esc closes it.

import { useCallback, useEffect, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import { AuthError, api, clearToken, initToken } from "./api";
import { AttachButton, StagedChips, blockedReason, pasteImages, useAttachments, useDropZone } from "./Attachments";
import { Icon } from "./icons";
import { VoiceButton, VoiceStatus, useVoice } from "./Voice";
import type { Info } from "./types";
import { isSendKey } from "./useAutoGrow";

/** True when the page was opened as the quick-entry window; decided before the token is taken from the link. */
export function isQuickWindow(): boolean {
  return /(?:^#|&)quick(?:&|$)/.test(window.location.hash);
}

export function Quick() {
  const [token] = useState(() => initToken());
  const [info, setInfo] = useState<Info | null>(null);
  const [prompt, setPrompt] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const holding = useRef(false);
  const attachments = useAttachments();
  const drop = useDropZone(attachments.add, !busy);

  const hold = useCallback((value: boolean) => {
    if (holding.current === value) return;
    holding.current = value;
    api.quickHold(value).catch(() => undefined);
  }, []);

  const voice = useVoice({ info, input, setText: setPrompt, beforeStart: () => hold(true) });

  const close = useCallback(() => {
    hold(false);
    api.quickClose().catch(() => undefined);
  }, [hold]);

  const stopVoice = voice.stop;
  const reset = useCallback(() => {
    stopVoice();
    setPrompt("");
    setError(null);
    setBusy(false);
    attachments.clear();
    window.setTimeout(() => input.current?.focus(), 30);
  }, [attachments, stopVoice]);

  useEffect(() => {
    if (!token) return;
    api
      .info()
      .then(setInfo)
      .catch((failure: unknown) => {
        if (failure instanceof AuthError) clearToken();
        setError(failure instanceof Error ? failure.message : String(failure));
      });
  }, [token]);

  // The app shows this window again for each shortcut press; start from an empty box.
  useEffect(() => {
    const again = () => reset();
    window.addEventListener("kairos-quick-open", again);
    return () => window.removeEventListener("kairos-quick-open", again);
  }, [reset]);

  // Esc closes the window. Menus inside it close first and stop the key themselves.
  useEffect(() => {
    function onKey(event: globalThis.KeyboardEvent) {
      if (event.key === "Escape") {
        event.preventDefault();
        close();
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [close]);

  // After a file dialog the window has the focus again, so it no longer needs to be held open.
  useEffect(() => {
    const regained = () => window.setTimeout(() => hold(false), 250);
    window.addEventListener("focus", regained);
    return () => window.removeEventListener("focus", regained);
  }, [hold]);

  async function submit(event?: FormEvent) {
    event?.preventDefault();
    if (!prompt.trim() || busy || attachments.uploading || attachments.failed) return;
    voice.stop();
    setBusy(true);
    setError(null);
    try {
      await api.post(prompt, attachments.ids);
      setPrompt("");
      attachments.clear();
      close();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  }

  function onKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (voice.onKey(event)) return;
    if (isSendKey(event)) {
      event.preventDefault();
      void submit();
    }
  }

  if (!token) {
    return (
      <main className="quick quick-gate">
        <p>접근 토큰이 없어요. Kairos 앱을 다시 시작해 주세요.</p>
      </main>
    );
  }

  const noKey = info !== null && !info.api_key;
  const blocked = blockedReason(attachments);
  return (
    <main className="quick">
      <form className={`quick-card ${drop.dragging ? "dragging" : ""}`} onSubmit={submit} {...drop.handlers}>
        <label className="sr-only" htmlFor="quick-prompt">
          Kairos에게 할 말
        </label>
        <textarea
          id="quick-prompt"
          ref={input}
          value={prompt}
          onChange={(event) => setPrompt(event.target.value)}
          onKeyDown={onKeyDown}
          onPaste={(event) => pasteImages(event, attachments.add)}
          placeholder="Kairos에게 할 말을 적고 Enter"
          rows={2}
          autoFocus
        />
        <StagedChips attachments={attachments} />
        <VoiceStatus voice={voice} />
        {noKey && (
          <p className="banner warn" role="alert">
            API 키가 없어요. Kairos 창의 서랍 › 고급 › API 키에서 넣어 주세요.
          </p>
        )}
        {error && (
          <p className="banner bad" role="alert">
            {error}
          </p>
        )}
        <div className="prompt-bar quick-bar">
          <AttachButton onFiles={attachments.add} disabled={busy} onPicking={hold} />
          <VoiceButton voice={voice} disabled={busy} />
          <span className="grow" />
          <span className="quick-keys" aria-hidden="true">
            <kbd>Enter</kbd> 보내기 · <kbd>Esc</kbd> 닫기
          </span>
          <button
            type="submit"
            className="send-button"
            disabled={!prompt.trim() || busy || blocked !== null || noKey}
            aria-label={busy ? "보내는 중" : "보내기"}
            title={blocked ?? "보내기 (Enter)"}
          >
            <Icon name="send" size={18} />
          </button>
        </div>
      </form>
    </main>
  );
}
