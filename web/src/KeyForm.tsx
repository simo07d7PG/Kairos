import { useState, type FormEvent } from "react";
import { api } from "./api";
import type { Info } from "./types";

interface Props {
  info: Info;
  /** Called after the key was saved or deleted, so the caller can refresh. */
  onChanged: () => void;
  /** Settings panel: replace or delete an existing key. */
  compact?: boolean;
}

const CONSOLE_URL = "https://console.anthropic.com/settings/keys";

export function KeyForm({ info, onChanged, compact = false }: Props) {
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);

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

  if (!info.can_save_key) {
    return (
      <p className="banner warn" role="alert">
        이 PC에서는 앱에서 키를 저장할 수 없습니다. <code>ANTHROPIC_API_KEY</code> 환경 변수를 설정한 뒤 Kairos를 다시 시작하세요.
      </p>
    );
  }

  const envWins = info.key_source === "env";
  const stored = info.key_source === "store";

  return (
    <form className="key-form" onSubmit={save}>
      {envWins && (
        <p className="banner warn">
          환경 변수 <code>ANTHROPIC_API_KEY</code>가 설정되어 있어 그 키를 먼저 씁니다. 여기에 저장한 키는 환경 변수를 지운 뒤에 쓰입니다.
        </p>
      )}
      <label className="field">
        <span className="label">{compact ? "새 API 키" : "Claude API 키"}</span>
        <input
          type="password"
          value={key}
          onChange={(event) => setKey(event.target.value)}
          placeholder="sk-ant-..."
          autoComplete="off"
          spellCheck={false}
          autoFocus={!compact}
          aria-label="Claude API 키"
        />
      </label>
      {error && (
        <p className="banner bad" role="alert">
          {error}
        </p>
      )}
      {saved && compact && (
        <p className="banner good" role="status">
          키를 저장했습니다.
        </p>
      )}
      <div className="actions">
        <span className="hint">Windows 자격 증명 관리자에 저장하며 파일에는 쓰지 않습니다.</span>
        <span className="button-row">
          {compact && stored && (
            <button type="button" className="danger" onClick={() => void remove()} disabled={busy}>
              저장된 키 삭제
            </button>
          )}
          <button type="submit" className="primary" disabled={!key.trim() || busy}>
            {busy ? "저장하는 중…" : compact ? "키 바꾸기" : "저장하고 시작"}
          </button>
        </span>
      </div>
    </form>
  );
}

/** Shown in place of the composer while there is no API key. */
export function KeyGate({ info, onChanged }: Omit<Props, "compact">) {
  return (
    <div className="composer key-gate">
      <h1>API 키를 입력하세요</h1>
      <p className="hint">
        Kairos는 Claude API로 일합니다. <a href={CONSOLE_URL} target="_blank" rel="noreferrer">Anthropic 콘솔</a>(console.anthropic.com)에서 API 키(<code>sk-ant-</code>로 시작)를 만들어 {info.can_save_key ? "아래에 붙여 넣으세요." : "환경 변수로 설정하세요."}
        {info.can_save_key && " 키는 이 PC의 Windows 자격 증명 관리자에만 저장되고, 설정 파일이나 로그에는 남지 않습니다."}
      </p>
      <KeyForm info={info} onChanged={onChanged} />
    </div>
  );
}
