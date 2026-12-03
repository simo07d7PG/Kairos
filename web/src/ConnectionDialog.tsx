// Dialog to add or change a connected service. Secret values are written into
// the form but never read back: the server only says whether one is stored.

import { useEffect, useRef, useState, type FormEvent } from "react";
import { josa, useAddress } from "./address";
import { ApiError, AuthError, api } from "./api";
import { Icon } from "./icons";
import type { ConnectionBody, ConnectionView, ConnectionsView, RecommendedView, VarBody } from "./types";

export const APPROVAL_LABEL: Record<string, string> = {
  read_only: "읽기 전용 도구만 바로 실행, 나머지는 묻기",
  ask: "매번 묻기",
  auto: "묻지 않고 실행",
};

/** What the form starts from: a stored server, a recommendation, or nothing. */
export type Preset =
  | { kind: "edit"; server: ConnectionView }
  | { kind: "recommended"; entry: RecommendedView }
  | { kind: "blank" };

interface Row {
  key: number;
  name: string;
  value: string;
  secret: boolean;
  /** A secret that is stored already; an empty value keeps it. */
  stored: boolean;
}

let rowKey = 0;
const newRow = (name = "", value = "", secret = false, stored = false): Row => ({ key: ++rowKey, name, value, secret, stored });

function rowsOf(list: ConnectionView["env"]): Row[] {
  return list.map((v) => newRow(v.name, v.value ?? "", v.secret, v.secret && v.set));
}

interface Props {
  preset: Preset;
  secretsSupported: boolean;
  onSaved: (view: ConnectionsView) => void;
  onAuthError: () => void;
  onClose: () => void;
}

export function ConnectionDialog({ preset, secretsSupported, onSaved, onAuthError, onClose }: Props) {
  const address = useAddress();
  const editing = preset.kind === "edit" ? preset.server : null;
  const entry = preset.kind === "recommended" ? preset.entry : null;
  const [kind, setKind] = useState<"stdio" | "http">(editing?.transport ?? (entry?.kind === "http" ? "http" : "stdio"));
  const [name, setName] = useState(editing?.name ?? entry?.id ?? "");
  const [command, setCommand] = useState(editing?.command ?? entry?.command ?? "");
  const [args, setArgs] = useState((editing?.args ?? entry?.args ?? []).join("\n"));
  const [url, setUrl] = useState(editing?.url ?? entry?.url ?? "");
  const [env, setEnv] = useState<Row[]>(editing ? rowsOf(editing.env) : []);
  const [headers, setHeaders] = useState<Row[]>(editing ? rowsOf(editing.headers) : []);
  const [oauth, setOauth] = useState(editing?.oauth ?? entry?.oauth ?? false);
  const [approval, setApproval] = useState(editing?.approval ?? entry?.approval ?? "read_only");
  // His own OAuth client, for servers whose sign-in registers none (Google).
  const [ownClient, setOwnClient] = useState(Boolean(editing?.oauth_client_id) || (entry?.own_client ?? false));
  const [clientId, setClientId] = useState(editing?.oauth_client_id ?? "");
  const [clientSecret, setClientSecret] = useState("");
  const [scopes, setScopes] = useState((editing?.oauth_scopes ?? entry?.oauth_scopes ?? []).join("\n"));
  const secretStored = editing?.oauth_client_secret_set ?? false;
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [fields, setFields] = useState<Record<string, string>>({});
  const dialog = useRef<HTMLFormElement>(null);

  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    }
    window.addEventListener("keydown", onKey, true);
    dialog.current?.querySelector<HTMLInputElement>("input:not([disabled])")?.focus();
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    setError(null);
    setFields({});
    const toBody = (rows: Row[]): VarBody[] =>
      rows.filter((r) => r.name.trim()).map((r) => ({ name: r.name.trim(), value: r.value, secret: r.secret }));
    const body: ConnectionBody = {
      name: name.trim(),
      kind,
      command: kind === "stdio" ? command.trim() : "",
      args: kind === "stdio" ? args.split("\n").filter((line) => line.trim()) : [],
      url: kind === "http" ? url.trim() : "",
      env: kind === "stdio" ? toBody(env) : [],
      headers: kind === "http" ? toBody(headers) : [],
      oauth: kind === "http" && oauth,
      oauth_client_id: kind === "http" && oauth && ownClient ? clientId.trim() : "",
      oauth_client_secret: kind === "http" && oauth && ownClient ? clientSecret : "",
      oauth_scopes: kind === "http" && oauth && ownClient ? scopes.split(/\s+/).filter(Boolean) : [],
      approval,
    };
    try {
      const view = editing ? await api.editConnection(editing.name, body) : await api.addConnection(body);
      onSaved(view);
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else {
        setError(err instanceof Error ? err.message : String(err));
        if (err instanceof ApiError) setFields(err.fields);
      }
      setBusy(false);
    }
  }

  const rows = kind === "stdio" ? env : headers;
  const setRows = kind === "stdio" ? setEnv : setHeaders;
  const prefix = kind === "stdio" ? "env" : "headers";

  function update(index: number, patch: Partial<Row>) {
    setRows(rows.map((row, i) => (i === index ? { ...row, ...patch } : row)));
  }

  return (
    <div className="overlay" onMouseDown={(event) => event.target === event.currentTarget && onClose()}>
      <form
        className="dialog conn-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="conn-title"
        ref={dialog}
        onSubmit={(event) => void submit(event)}
      >
        <h2 id="conn-title">{editing ? `${editing.name} 설정` : entry ? `${entry.title} 추가` : "연결 추가"}</h2>
        {entry && <p className="hint">{entry.description} 내용을 확인하고 &lsquo;추가&rsquo;를 누르시면 연결돼요. 아무것도 저절로 설치되지 않아요.</p>}

        <fieldset className="field conn-kind" disabled={editing !== null}>
          <legend className="label">연결 방식</legend>
          <label className={`kind-choice ${kind === "stdio" ? "on" : ""}`}>
            <input type="radio" name="kind" checked={kind === "stdio"} onChange={() => setKind("stdio")} />
            <span className="kind-name">이 PC의 프로그램</span>
            <span className="kind-hint">npx나 uvx 같은 명령으로 서버를 실행해요.</span>
          </label>
          <label className={`kind-choice ${kind === "http" ? "on" : ""}`}>
            <input type="radio" name="kind" checked={kind === "http"} onChange={() => setKind("http")} />
            <span className="kind-name">원격 서버</span>
            <span className="kind-hint">웹 주소로 연결해요. 로그인이 필요한 서버도 돼요.</span>
          </label>
        </fieldset>

        <label className="field">
          <span className="label">이름</span>
          <input
            value={name}
            maxLength={32}
            disabled={editing !== null}
            aria-invalid={fields.name ? true : undefined}
            onChange={(event) => setName(event.target.value)}
            placeholder="예: notion"
            spellCheck={false}
          />
          {fields.name ? <span className="field-error">{fields.name}</span> : <span className="hint">도구 이름에 쓰여요 (mcp__이름__도구). 영문, 숫자, - _ 만 돼요.</span>}
        </label>

        {kind === "stdio" ? (
          <>
            <label className="field">
              <span className="label">실행할 프로그램</span>
              <input
                value={command}
                aria-invalid={fields.command ? true : undefined}
                onChange={(event) => setCommand(event.target.value)}
                placeholder="예: npx"
                spellCheck={false}
              />
              {fields.command && <span className="field-error">{fields.command}</span>}
            </label>
            <label className="field">
              <span className="label">인수 (한 줄에 하나)</span>
              <textarea
                value={args}
                rows={3}
                aria-invalid={fields.args ? true : undefined}
                onChange={(event) => setArgs(event.target.value)}
                placeholder={"-y\n@playwright/mcp@latest"}
                spellCheck={false}
              />
              {fields.args && <span className="field-error">{fields.args}</span>}
            </label>
          </>
        ) : (
          <>
            <label className="field">
              <span className="label">서버 주소</span>
              <input
                value={url}
                aria-invalid={fields.url ? true : undefined}
                onChange={(event) => setUrl(event.target.value)}
                placeholder="https://example.com/mcp"
                spellCheck={false}
              />
              {fields.url && <span className="field-error">{fields.url}</span>}
            </label>
            <label className="switch-row">
              <input type="checkbox" role="switch" checked={oauth} onChange={(event) => setOauth(event.target.checked)} />
              <span className="switch-text">
                <span className="switch-name">로그인이 필요한 서버</span>
                <span className="switch-hint">추가한 뒤 &lsquo;로그인&rsquo;을 누르시면 브라우저가 열려요. 로그인 정보는 자격 증명 관리자에 저장돼요.</span>
              </span>
            </label>
            {oauth && (
              <label className="switch-row">
                <input type="checkbox" role="switch" checked={ownClient} onChange={(event) => setOwnClient(event.target.checked)} />
                <span className="switch-text">
                  <span className="switch-name">직접 만든 OAuth 클라이언트로 로그인</span>
                  <span className="switch-hint">Google처럼 Kairos를 스스로 등록할 수 없는 서버는 {josa(address, "이/가")} 만든 클라이언트(데스크톱 앱)가 있어야 로그인돼요.</span>
                </span>
              </label>
            )}
            {oauth && ownClient && (
              <>
                <label className="field">
                  <span className="label">클라이언트 ID</span>
                  <input
                    value={clientId}
                    aria-invalid={fields.oauth_client_id ? true : undefined}
                    onChange={(event) => setClientId(event.target.value)}
                    placeholder="1234567890-abc.apps.googleusercontent.com"
                    spellCheck={false}
                  />
                  {fields.oauth_client_id && <span className="field-error">{fields.oauth_client_id}</span>}
                </label>
                <label className="field">
                  <span className="label">클라이언트 보안 비밀</span>
                  <input
                    type="password"
                    value={clientSecret}
                    autoComplete="off"
                    disabled={!secretsSupported}
                    aria-invalid={fields.oauth_client_secret ? true : undefined}
                    onChange={(event) => setClientSecret(event.target.value)}
                    placeholder={secretStored ? "저장됨 · 비워 두면 유지" : "보안 비밀"}
                    spellCheck={false}
                  />
                  {fields.oauth_client_secret ? (
                    <span className="field-error">{fields.oauth_client_secret}</span>
                  ) : (
                    <span className="hint">
                      {secretsSupported ? "설정 파일이 아니라 Windows 자격 증명 관리자에 저장해요. 화면에 다시 보이지 않아요." : "이 PC에는 비밀 값을 둘 곳이 없어서 저장할 수 없어요."}
                    </span>
                  )}
                </label>
                <label className="field">
                  <span className="label">권한 범위 (한 줄에 하나)</span>
                  <textarea value={scopes} rows={2} onChange={(event) => setScopes(event.target.value)} spellCheck={false} />
                  <span className="hint">읽기와, 카드로 여쭌 뒤 하는 일에 필요한 만큼만 적혀 있어요.</span>
                </label>
              </>
            )}
          </>
        )}

        <div className="field">
          <span className="label">{kind === "stdio" ? "환경 변수" : "요청 헤더"} (선택)</span>
          {rows.length === 0 && <span className="hint">{kind === "stdio" ? "서버 프로그램에 넘길 값이 없어요." : "늘 보낼 헤더가 없어요."}</span>}
          {rows.map((row, index) => {
            const message = fields[`${prefix}.${index}`];
            return (
              <div key={row.key} className="var-row">
                <input
                  className="var-name"
                  value={row.name}
                  aria-label="이름"
                  aria-invalid={message ? true : undefined}
                  onChange={(event) => update(index, { name: event.target.value })}
                  placeholder={kind === "stdio" ? "API_TOKEN" : "Authorization"}
                  spellCheck={false}
                />
                <input
                  className="var-value"
                  type={row.secret ? "password" : "text"}
                  value={row.value}
                  aria-label="값"
                  aria-invalid={message ? true : undefined}
                  autoComplete="off"
                  onChange={(event) => update(index, { value: event.target.value })}
                  placeholder={row.secret && row.stored ? "저장됨 · 비워 두면 유지" : "값"}
                  spellCheck={false}
                />
                <label className="var-secret" title={secretsSupported ? "설정 파일 대신 자격 증명 관리자에 저장해요" : "이 PC에서는 비밀 값을 저장할 수 없어요"}>
                  <input
                    type="checkbox"
                    checked={row.secret}
                    disabled={!secretsSupported && !row.secret}
                    onChange={(event) => update(index, { secret: event.target.checked, stored: false })}
                  />
                  비밀
                </label>
                <button type="button" className="icon-button" aria-label="이 줄 지우기" onClick={() => setRows(rows.filter((_, i) => i !== index))}>
                  <Icon name="x" size={16} />
                </button>
                {message && <span className="field-error var-error">{message}</span>}
              </div>
            );
          })}
          <div className="var-actions">
            <button type="button" className="secondary compact" onClick={() => setRows([...rows, newRow()])}>
              <Icon name="plus" size={14} /> {kind === "stdio" ? "환경 변수 추가" : "헤더 추가"}
            </button>
          </div>
          <span className="hint">
            {secretsSupported
              ? "토큰이나 키는 ‘비밀’을 켜 주세요. 설정 파일에는 이름만 적히고 값은 Windows 자격 증명 관리자에 저장돼요. 화면에 다시 보이지 않아요."
              : "이 PC에는 비밀 값을 안전하게 둘 곳(Windows 자격 증명 관리자)이 없어서 토큰이나 키는 저장하지 않아요."}
          </span>
        </div>

        <label className="field">
          <span className="label">승인 방식</span>
          <select value={approval} onChange={(event) => setApproval(event.target.value)} aria-invalid={fields.approval ? true : undefined}>
            {Object.entries(APPROVAL_LABEL).map(([value, label]) => (
              <option key={value} value={value}>
                {label}
              </option>
            ))}
          </select>
        </label>

        {error && (
          <p className="banner bad" role="alert">
            {error}
          </p>
        )}
        <div className="dialog-actions">
          <span className="grow" />
          <button type="button" className="secondary" onClick={onClose}>
            취소
          </button>
          <button type="submit" className="primary" disabled={busy}>
            {editing ? "저장" : "추가"}
          </button>
        </div>
      </form>
    </div>
  );
}
