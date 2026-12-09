// The Claude API key: the first-run field (one box and 확인) and the settings page (replace or
// delete). The key goes to the server, which keeps it in the credential store; nothing here
// keeps a copy.

import { useEffect, useState, type FormEvent } from "react";
import { api } from "./api";
import { Icon } from "./icons";
import type { Info } from "./types";

interface Props {
  info: Info;
  /** Called after the key was saved or deleted, so the caller can refresh. */
  onChanged: () => void;
  /** `hero`: the first run's single field; `page`: the settings page. */
  variant?: "hero" | "page";
}

export const CONSOLE_URL = "https://console.anthropic.com/settings/keys";

/** How long a save button reads "저장했어요". */
export const SAVED_MS = 1500;

/** A quiet word when the pasted text does not look like a Claude key; it is still sent. */
function shapeNote(key: string): string | null {
  const trimmed = key.trim();
  if (!trimmed) return null;
  if (/\s/.test(trimmed)) return "키 가운데에 공백이 있어요. 콘솔에서 복사한 키만 그대로 붙여 넣어 주세요.";
  if (!trimmed.startsWith("sk-ant-")) return "Claude API 키는 보통 sk-ant-로 시작해요. 맞는 키인지 한 번 봐 주세요.";
  return null;
}

/** Says the key cannot be stored here and how to give it instead. */
export function EnvKeyNote() {
  return (
    <p className="banner warn" role="alert">
      이 PC에서는 앱에 키를 저장할 수 없어요. <code>ANTHROPIC_API_KEY</code> 환경 변수를 설정한 뒤 Kairos를 다시 시작해 주세요.
    </p>
  );
}

export function KeyForm({ info, onChanged, variant = "page" }: Props) {
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);

  useEffect(() => {
    if (!saved) return;
    const timer = window.setTimeout(() => setSaved(false), SAVED_MS);
    return () => window.clearTimeout(timer);
  }, [saved]);

  async function save(event: FormEvent) {
    event.preventDefault();
    if (!key.trim() || busy) return;
    setBusy(true);
    setError(null);
    setSaved(false);
    try {
      await api.saveKey(key);
      setKey("");
      setSaved(true);
      onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  async function remove() {
    if (busy || !window.confirm("저장된 API 키를 삭제할까요?")) return;
    setBusy(true);
    setError(null);
    setSaved(false);
    try {
      await api.deleteKey();
      onChanged();
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  if (!info.can_save_key) return <EnvKeyNote />;

  const envWins = info.key_source === "env";
  const stored = info.key_source === "store";
  const note = error ? null : shapeNote(key);
  const input = (
    <input
      id={`k-key-${variant}`}
      type="password"
      value={key}
      onChange={(event) => {
        setKey(event.target.value);
        setError(null);
      }}
      placeholder={variant === "hero" ? "sk-ant-로 시작하는 키 붙여넣기" : "sk-ant-..."}
      autoComplete="off"
      spellCheck={false}
      autoFocus={variant === "hero"}
      aria-invalid={error ? true : undefined}
      aria-describedby={error || note ? `k-key-${variant}-note` : undefined}
    />
  );
  const problem = (error || note) && (
    <p id={`k-key-${variant}-note`} className={error ? "field-error" : "k-key-note"} role={error ? "alert" : undefined}>
      {error ?? note}
    </p>
  );

  if (variant === "hero") {
    return (
      <form className="k-hero-key" onSubmit={save}>
        <label className="sr-only" htmlFor="k-key-hero">
          Claude API 키
        </label>
        <div className="k-hero-field">
          {input}
          <button type="submit" className="k-btn is-primary" disabled={!key.trim() || busy}>
            {busy ? "확인하는 중…" : "확인"}
          </button>
        </div>
        {problem}
      </form>
    );
  }

  return (
    <form className="key-form k-key-page" onSubmit={save}>
      {envWins && (
        <p className="banner warn">
          환경 변수 <code>ANTHROPIC_API_KEY</code>의 키를 먼저 써요. 여기 저장한 키는 환경 변수를 지운 뒤에 쓰여요.
        </p>
      )}
      <section>
        <div className="k-group">
          <div className="setting-row">
            <label className="setting-label" htmlFor="k-key-page">
              {info.api_key ? "새 API 키" : "Claude API 키"}
            </label>
            {input}
          </div>
        </div>
        {problem}
        <p className="hint">Windows 자격 증명 관리자에만 저장하고 파일에는 쓰지 않아요.</p>
      </section>
      <div className="actions">
        <span className="button-row">
          {stored && (
            <button type="button" className="danger" onClick={() => void remove()} disabled={busy}>
              저장된 키 삭제
            </button>
          )}
          <button type="submit" className={`primary ${saved ? "is-saved" : ""}`} disabled={busy || saved || !key.trim()} aria-live="polite">
            {busy ? (
              "저장하는 중…"
            ) : saved ? (
              <>
                <Icon name="check" size={16} /> 저장했어요
              </>
            ) : info.api_key ? (
              "키 바꾸기"
            ) : (
              "키 저장"
            )}
          </button>
        </span>
      </div>
    </form>
  );
}
