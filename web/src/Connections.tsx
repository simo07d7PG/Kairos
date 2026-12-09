// 연결: the services Kairos may use (MCP servers) and when Kairos speaks first. The owner adds,
// changes, switches off, signs in to and removes them here; nothing here is reachable by the model.

import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError, AuthError, api } from "./api";
import { APPROVAL_LABEL, ConnectionDialog, type Preset } from "./ConnectionDialog";
import { Icon } from "./icons";
import { ReachSection } from "./Reach";
import { PageSkeleton } from "./Skeleton";
import type { ConnectionView, ConnectionsView, Info, RecommendedView, ToolView } from "./types";

interface Props {
  info: Info;
  onChanged: () => void;
  onAuthError: () => void;
}

const STATE_LABEL: Record<string, { text: string; tone: string }> = {
  connected: { text: "연결됨", tone: "good" },
  connecting: { text: "연결 중…", tone: "attention" },
  failed: { text: "연결 실패", tone: "bad" },
  needs_login: { text: "로그인 필요", tone: "attention" },
  logging_in: { text: "로그인 중", tone: "attention" },
  disabled: { text: "꺼짐", tone: "" },
};

/** The server's reason is English and technical; known ones are said in Korean, others follow a short lead-in. */
function reasonText(state: string, reason: string): string {
  const known: [string, string][] = [
    ["sign-in needed", "아직 로그인하지 않았어요."],
    ["signed out", "로그아웃했어요. 다시 로그인해 주세요."],
    ["asks you to sign in", "서버가 로그인을 요구해요."],
    ["no longer works", "저장된 로그인이 더는 통하지 않아요. 다시 로그인해 주세요."],
    ["cancelled", "로그인을 취소했어요."],
    ["not finished in time", "시간 안에 로그인을 마치지 못했어요. 다시 해 주세요."],
    ["was refused", "로그인이 거절됐어요."],
    ["rejected the configured headers", "서버가 설정한 헤더를 받아들이지 않았어요 (401). 토큰을 확인해 주세요."],
    ["did not answer within", "서버가 제때 답하지 않았어요."],
    ["cannot start", "프로그램을 시작하지 못했어요."],
  ];
  const hit = known.find(([needle]) => reason.includes(needle));
  const detail = hit && state === "failed" ? ` (${reason})` : hit && reason.includes("was refused") ? ` (${reason})` : "";
  if (hit) return hit[1] + detail;
  return state === "failed" ? `연결하지 못했어요: ${reason}` : `로그인하지 못했어요: ${reason}`;
}

const BUSY_STATES = new Set(["connecting", "logging_in"]);

export function Connections({ onChanged, onAuthError }: Props) {
  const [view, setView] = useState<ConnectionsView | null>(null);
  const [recommended, setRecommended] = useState<RecommendedView[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [dialog, setDialog] = useState<Preset | null>(null);
  const [open, setOpen] = useState<string | null>(null);
  const [asking, setAsking] = useState<string | null>(null);
  const [pending, setPending] = useState<string | null>(null);

  const fail = useCallback(
    (err: unknown) => {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    },
    [onAuthError],
  );

  const apply = useCallback(
    (next: ConnectionsView) => {
      setView(next);
      onChanged();
    },
    [onChanged],
  );

  const reload = useCallback(async () => {
    try {
      setView(await api.connections());
    } catch (err) {
      fail(err);
    }
  }, [fail]);

  useEffect(() => {
    void reload();
    api
      .recommendedConnections()
      .then(setRecommended)
      .catch(() => setRecommended([]));
  }, [reload]);

  // While something is starting or signing in, look again until it settles.
  const busy = view?.servers.some((server) => BUSY_STATES.has(server.state)) ?? false;
  useEffect(() => {
    if (!busy) return;
    const timer = window.setInterval(() => void reload(), 1200);
    return () => window.clearInterval(timer);
  }, [busy, reload]);

  async function run(label: string, action: () => Promise<ConnectionsView>) {
    setError(null);
    setPending(label);
    try {
      apply(await action());
    } catch (err) {
      fail(err);
    } finally {
      setPending(null);
    }
  }

  async function setRegistry(values: Record<string, string | boolean>) {
    setError(null);
    try {
      await api.saveConfig(values);
      await reload();
      onChanged();
    } catch (err) {
      fail(err instanceof ApiError || err instanceof Error ? err : new Error(String(err)));
    }
  }

  if (view === null) {
    return (
      <section>
        {error ? (
          <p className="banner bad" role="alert">
            {error}
          </p>
        ) : (
          <PageSkeleton />
        )}
      </section>
    );
  }

  const own = view.servers.filter((server) => server.source === "config");
  const windows = view.servers.filter((server) => server.source === "windows");
  const known = new Set(view.servers.map((server) => server.name));

  return (
    <section className="connections">
      {error && (
        <p className="banner bad" role="alert">
          {error}
        </p>
      )}
      {!view.editable && <p className="banner warn">이렇게 실행하면 설정 파일을 쓸 수 없어서 연결을 바꿀 수 없어요.</p>}

      <ReachSection onAuthError={onAuthError} />

      <div className="conn-group">
        <div className="k-group-head">
          <h3>내 연결</h3>
          <button type="button" className="k-btn is-small" disabled={!view.editable} onClick={() => setDialog({ kind: "blank" })}>
            <Icon name="plus" size={16} /> 연결 추가
          </button>
        </div>

        {own.length === 0 ? (
          <div className="k-group">
            <div className="conn-empty">
              <p>
                <strong>연결된 서비스가 없어요.</strong>
              </p>
              <p className="hint">아래 추천에서 고르거나 ‘연결 추가’로 직접 넣어 주세요.</p>
            </div>
          </div>
        ) : (
          <ul className="conn-list k-group">
            {own.map((server) => (
              <ServerItem
                key={server.name}
                server={server}
                open={open === server.name}
                asking={asking === server.name}
                pending={pending}
                editable={view.editable}
                onToggleOpen={() => setOpen(open === server.name ? null : server.name)}
                onAsk={(value) => setAsking(value ? server.name : null)}
                onEdit={() => setDialog({ kind: "edit", server })}
                run={run}
                onAuthError={onAuthError}
                fail={fail}
              />
            ))}
          </ul>
        )}
        <p className="hint k-group-foot">새 연결은 다음 일부터 써요. 토큰 같은 비밀 값은 자격 증명 관리자에 따로 저장돼요.</p>
      </div>

      {view.registry.available && (
        <div className="conn-group">
          <div className="k-group-head">
            <h3>
              Windows 등록 서버 <span className="chip">읽기 전용</span>
            </h3>
          </div>
          <ul className="conn-list k-group">
            <li className="setting-row is-switch">
              <label className="switch-row">
                <input
                  type="checkbox"
                  role="switch"
                  checked={view.registry.enabled}
                  onChange={(event) => void setRegistry({ "mcp.windows_registry": event.target.checked })}
                />
                <span className="switch-text">
                  <span className="switch-name">Windows에 등록된 도구 서버 사용</span>
                  <span className="switch-hint">파일 탐색기 도구처럼 Windows가 주는 서버예요. 여기서 고치거나 지울 수 없고, 켜고 끌 수만 있어요.</span>
                </span>
              </label>
            </li>
            {view.registry.enabled && (
              <li className="setting-row is-inline">
                <label className="setting-label" htmlFor="conn-registry-approval">
                  승인 방식
                </label>
                <select
                  id="conn-registry-approval"
                  className="k-select"
                  value={view.registry.approval}
                  onChange={(event) => void setRegistry({ "mcp.windows_registry_approval": event.target.value })}
                >
                  {Object.entries(APPROVAL_LABEL).map(([value, label]) => (
                    <option key={value} value={value}>
                      {label}
                    </option>
                  ))}
                </select>
              </li>
            )}
            {windows.map((server) => (
              <ServerItem
                key={server.name}
                server={server}
                open={open === server.name}
                asking={false}
                pending={pending}
                editable={false}
                onToggleOpen={() => setOpen(open === server.name ? null : server.name)}
                onAsk={() => undefined}
                onEdit={() => undefined}
                run={run}
                onAuthError={onAuthError}
                fail={fail}
              />
            ))}
          </ul>
          {view.registry.enabled && windows.length === 0 && <p className="hint k-group-foot">등록된 서버를 찾지 못했어요.</p>}
        </div>
      )}

      <div className="conn-group">
        <div className="k-group-head">
          <h3>추천 연결</h3>
        </div>
        {recommended === null ? (
          <p className="k-group k-group-empty">확인하는 중…</p>
        ) : (
          <ul className="rec-list k-group">
            {recommended.map((entry) => {
              const added = known.has(entry.id);
              return (
                <li key={entry.id} className={`rec-item ${entry.ready ? "" : "blocked"}`}>
                  <div className="rec-main">
                    <div className="rec-title">
                      <strong>{entry.title}</strong>
                      <span className="chip">{entry.kind === "http" ? "원격" : "로컬"}</span>
                      {entry.oauth && <span className="chip attention">로그인 필요</span>}
                      {entry.needs && <span className={`chip ${entry.ready ? "good" : "bad"}`}>{entry.needs}</span>}
                    </div>
                    <p className="rec-text">{entry.description}</p>
                    {entry.problem && <p className="rec-problem">{entry.problem}</p>}
                  </div>
                  <button
                    type="button"
                    className="secondary compact"
                    disabled={!view.editable || !entry.ready || added}
                    onClick={() => setDialog({ kind: "recommended", entry })}
                  >
                    {added ? "추가됨" : "추가…"}
                  </button>
                </li>
              );
            })}
          </ul>
        )}
        <p className="hint k-group-foot">고르면 추가 화면이 채워져요. 내용을 확인하고 직접 ‘추가’를 누르셔야 연결되고, 아무것도 저절로 설치되지 않아요.</p>
      </div>

      {dialog && (
        <ConnectionDialog
          preset={dialog}
          secretsSupported={view.secrets_supported}
          onAuthError={onAuthError}
          onClose={() => setDialog(null)}
          onSaved={(next) => {
            setDialog(null);
            apply(next);
          }}
        />
      )}
    </section>
  );
}

interface ItemProps {
  server: ConnectionView;
  open: boolean;
  asking: boolean;
  pending: string | null;
  editable: boolean;
  onToggleOpen: () => void;
  onAsk: (value: boolean) => void;
  onEdit: () => void;
  run: (label: string, action: () => Promise<ConnectionsView>) => Promise<void>;
  onAuthError: () => void;
  fail: (err: unknown) => void;
}

function ServerItem({ server, open, asking, pending, editable, onToggleOpen, onAsk, onEdit, run, onAuthError, fail }: ItemProps) {
  const state = STATE_LABEL[server.state] ?? { text: server.state, tone: "" };
  const where = server.transport === "http" ? server.url : [server.command, ...server.args].join(" ");
  const working = pending !== null;
  return (
    <li className={`conn-item state-${server.state}`}>
      <div className="conn-row">
        <button type="button" className="conn-expand" aria-expanded={open} onClick={onToggleOpen} aria-label={`${server.name} 자세히`}>
          <Icon name="chevron" size={16} />
        </button>
        <div className="conn-id">
          <div className="conn-name">
            <code>{server.name}</code>
            <span className={`chip ${state.tone}`}>{state.text}</span>
            <span className="chip">{server.transport === "http" ? "원격" : "로컬"}</span>
            {server.signed_in === true && <span className="chip good">로그인됨</span>}
          </div>
          <div className="conn-sub">
            {server.state === "connected" ? (
              <span>
                도구 {server.tools}개 사용 중{server.tools_total > server.tools ? ` (전체 ${server.tools_total}개)` : ""}
              </span>
            ) : server.state === "disabled" ? (
              <span>꺼져 있어서 연결하지 않아요.</span>
            ) : null}
            {server.reason && <span className={server.state === "failed" ? "bad-text" : "muted-text"}>{reasonText(server.state, server.reason)}</span>}
          </div>
        </div>
        <div className="conn-actions">
          {server.state === "needs_login" && (
            <button type="button" className="primary compact" disabled={working} onClick={() => void run("login", () => api.login(server.name))}>
              로그인
            </button>
          )}
          {server.state === "logging_in" && (
            <button type="button" className="secondary compact" onClick={() => void run("cancel", () => api.cancelLogin(server.name))}>
              취소
            </button>
          )}
          {server.signed_in === true && server.state !== "logging_in" && (
            <button type="button" className="secondary compact" disabled={working} onClick={() => void run("logout", () => api.logout(server.name))}>
              로그아웃
            </button>
          )}
          {editable && (
            <label className="switch-row mini-switch" title={server.enabled ? "끄기" : "켜기"}>
              <input
                type="checkbox"
                role="switch"
                checked={server.enabled}
                aria-label={`${server.name} ${server.enabled ? "끄기" : "켜기"}`}
                disabled={working}
                onChange={(event) => void run("enabled", () => api.patchConnection(server.name, { enabled: event.target.checked }))}
              />
            </label>
          )}
        </div>
      </div>

      {server.state === "logging_in" && (
        <div className="conn-login">
          <p>브라우저에서 로그인을 마쳐 주세요. 끝나면 이 화면이 저절로 바뀌어요.</p>
          {server.login_url && (
            <p className="hint">
              브라우저가 열리지 않았다면 이 주소를 직접 여세요: <a href={server.login_url} target="_blank" rel="noreferrer">로그인 페이지</a>
            </p>
          )}
        </div>
      )}

      {open && (
        <div className="conn-detail">
          <dl className="facts">
            <dt>{server.transport === "http" ? "서버 주소" : "실행 명령"}</dt>
            <dd>
              <code className="wrap">{where}</code>
            </dd>
            {server.env.length + server.headers.length > 0 && (
              <>
                <dt>{server.transport === "http" ? "헤더" : "환경 변수"}</dt>
                <dd>
                  <ul className="var-list">
                    {[...server.env, ...server.headers].map((v) => (
                      <li key={v.name}>
                        <code>{v.name}</code>
                        {v.secret ? (
                          <span className={`chip ${v.set ? "good" : "bad"}`}>{v.set ? "비밀 · 저장됨" : "비밀 · 값 없음"}</span>
                        ) : (
                          <span className="var-plain">{v.value}</span>
                        )}
                      </li>
                    ))}
                  </ul>
                </dd>
              </>
            )}
            <dt>승인 방식</dt>
            <dd>
              {editable ? (
                <select
                  value={server.approval}
                  aria-label="승인 방식"
                  onChange={(event) => void run("approval", () => api.patchConnection(server.name, { approval: event.target.value }))}
                >
                  {Object.entries(APPROVAL_LABEL).map(([value, label]) => (
                    <option key={value} value={value}>
                      {label}
                    </option>
                  ))}
                </select>
              ) : (
                APPROVAL_LABEL[server.approval]
              )}
            </dd>
          </dl>

          <ToolList server={server} editable={editable} run={run} onAuthError={onAuthError} fail={fail} />

          <div className="conn-buttons">
            <button type="button" className="secondary compact" disabled={working} onClick={() => void run("reconnect", () => api.reconnect(server.name))}>
              <Icon name="refresh" size={16} /> 다시 연결
            </button>
            {editable && (
              <button type="button" className="secondary compact" onClick={onEdit}>
                <Icon name="pencil" size={16} /> 편집
              </button>
            )}
            <span className="grow" />
            {editable &&
              (asking ? (
                <>
                  <span className="confirm-text">연결과 저장된 비밀 값을 지워요.</span>
                  <button type="button" className="secondary compact" onClick={() => onAsk(false)}>
                    아니요
                  </button>
                  <button type="button" className="secondary danger" onClick={() => void run("remove", () => api.removeConnection(server.name))}>
                    삭제
                  </button>
                </>
              ) : (
                <button type="button" className="secondary compact" onClick={() => onAsk(true)}>
                  <Icon name="trash" size={16} /> 삭제
                </button>
              ))}
          </div>
        </div>
      )}
    </li>
  );
}

function ToolList({
  server,
  editable,
  run,
  fail,
}: {
  server: ConnectionView;
  editable: boolean;
  run: ItemProps["run"];
  onAuthError: () => void;
  fail: (err: unknown) => void;
}) {
  const [tools, setTools] = useState<ToolView[] | null>(null);
  const version = useRef(0);
  const key = `${server.state}:${server.tools_total}:${server.tools}`;

  useEffect(() => {
    const mine = ++version.current;
    api
      .connectionTools(server.name)
      .then((list) => {
        if (mine === version.current) setTools(list);
      })
      .catch(fail);
  }, [server.name, key, fail]);

  if (server.state !== "connected") {
    return <p className="hint">연결되면 이 서비스의 도구 목록이 여기에 나와요.</p>;
  }
  if (tools === null) return <p className="hint">도구 목록을 불러오는 중…</p>;
  if (tools.length === 0) return <p className="hint">이 서비스는 도구를 알려 주지 않았어요.</p>;

  function toggle(tool: ToolView, on: boolean) {
    const off = new Set(tools?.filter((t) => !t.enabled && !t.rejected).map((t) => t.name));
    if (on) off.delete(tool.name);
    else off.add(tool.name);
    void run("tools", () => api.patchConnection(server.name, { disabled_tools: [...off] }));
  }

  return (
    <div className="tool-list">
      <div className="tool-list-head">
        <span className="label">도구 {tools.length}개</span>
        <span className="hint">끈 도구는 제가 쓰지 않아요.</span>
      </div>
      <ul>
        {tools.map((tool) => (
          <li key={tool.name} className={tool.enabled ? "" : "off"}>
            <label className="switch-row">
              <input
                type="checkbox"
                role="switch"
                checked={tool.enabled}
                disabled={!editable || tool.rejected !== null}
                aria-label={`${tool.name} ${tool.enabled ? "끄기" : "켜기"}`}
                onChange={(event) => toggle(tool, event.target.checked)}
              />
              <span className="switch-text">
                <span className="switch-name">
                  <code>{tool.name}</code>
                  {tool.read_only && <span className="chip">읽기 전용</span>}
                  {tool.rejected && <span className="chip bad">쓸 수 없음</span>}
                </span>
                <span className="switch-hint">{tool.rejected ? `이름을 쓸 수 없어요: ${tool.rejected}` : tool.description || "설명이 없어요."}</span>
              </span>
            </label>
          </li>
        ))}
      </ul>
    </div>
  );
}
