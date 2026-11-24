// 능동성: what Kairos may do on its own. The heartbeat's mode and limits, its status with a
// "지금 점검" button, and the watchers (folders and quiet checks).

import { useCallback, useEffect, useState, type FormEvent } from "react";
import { ApiError, AuthError, api } from "./api";
import { statusTone, STATUS_LABEL } from "./format";
import { Icon } from "./icons";
import { MODE_TEXT, intervalText, tickText, whenText } from "./proactiveFormat";
import type { ConfigField, ConfigView, ProactiveStatus, TaskSummary, WatcherView } from "./types";

type Draft = Record<string, string>;

const NUMBERS: { key: string; label: string; help: string; unit: string; money?: boolean; actOnly?: boolean }[] = [
  { key: "proactive.interval_minutes", label: "점검 간격", help: "15분 이상. 간격이 짧을수록 빨리 알아채지만 점검 횟수가 늘어납니다.", unit: "분" },
  { key: "proactive.daily_usd", label: "점검이 쓰는 하루 한도", help: "점검 자체가 하루에 쓸 수 있는 금액입니다. 다른 업무의 하루 예산과는 따로 세지만, 합계에는 들어갑니다.", unit: "달러", money: true },
  { key: "proactive.max_per_day", label: "하루 제안·질문 수", help: "점검이 하루에 목록에 올릴 수 있는 제안과 질문·알림의 합계입니다.", unit: "건" },
  { key: "proactive.act_max_per_day", label: "스스로 시작하는 업무 수 (하루)", help: "'실행' 단계에서만 쓰입니다.", unit: "건", actOnly: true },
  { key: "proactive.act_task_usd", label: "스스로 시작한 업무의 예산", help: "'실행' 단계에서 스스로 시작한 업무 하나가 쓸 수 있는 금액입니다. 보통의 업무당 한도보다 작게 둡니다.", unit: "달러", money: true, actOnly: true },
  { key: "proactive.check_task_usd", label: "감시 점검 한 번의 예산", help: "감시의 '점검'이 한 번 실행될 때 쓸 수 있는 금액입니다.", unit: "달러", money: true },
];

function valueOf(view: ConfigView, key: string): ConfigField | undefined {
  return view.fields.find((field) => field.key === key);
}

export function SettingsProactive({ onChanged, onAuthError, onOpenTask, onGoToApp }: { onChanged: () => void; onAuthError: () => void; onOpenTask: (id: string) => void; onGoToApp: () => void }) {
  const [view, setView] = useState<ConfigView | null>(null);
  const [status, setStatus] = useState<ProactiveStatus | null>(null);
  const [draft, setDraft] = useState<Draft>({});
  const [error, setError] = useState<string | null>(null);
  const [fieldErrors, setFieldErrors] = useState<Record<string, string>>({});
  const [saved, setSaved] = useState(false);
  const [ticking, setTicking] = useState(false);
  const [tickNote, setTickNote] = useState<string | null>(null);

  const adopt = useCallback((next: ConfigView) => {
    setView(next);
    setDraft(Object.fromEntries(NUMBERS.map((n) => [n.key, String(valueOf(next, n.key)?.value ?? valueOf(next, n.key)?.default ?? "")])));
  }, []);

  const loadStatus = useCallback(async () => {
    try {
      setStatus(await api.proactive());
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
    }
  }, [onAuthError]);

  useEffect(() => {
    let cancelled = false;
    api
      .config()
      .then((next) => !cancelled && adopt(next))
      .catch((err: unknown) => {
        if (err instanceof AuthError) onAuthError();
        else if (!cancelled) setError(err instanceof Error ? err.message : String(err));
      });
    void loadStatus();
    const timer = window.setInterval(() => void loadStatus(), 5000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [adopt, loadStatus, onAuthError]);

  if (!view) {
    return (
      <section>
        <h3>능동성</h3>
        {error ? <p className="banner bad">{error}</p> : <p className="hint">불러오는 중…</p>}
      </section>
    );
  }

  const mode = String(valueOf(view, "proactive.mode")?.value ?? valueOf(view, "proactive.mode")?.default ?? "suggest");
  const notifyOn = valueOf(view, "notifications.proactive")?.value !== false;

  async function save(values: Record<string, string | number | boolean | null>) {
    setError(null);
    setFieldErrors({});
    setSaved(false);
    try {
      adopt(await api.saveConfig(values));
      setSaved(true);
      onChanged();
      void loadStatus();
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else if (err instanceof ApiError) {
        setFieldErrors(err.fields);
        setError(err.message);
      } else setError(err instanceof Error ? err.message : String(err));
    }
  }

  const numberValue = (key: string, money?: boolean) => {
    const text = (draft[key] ?? "").trim();
    return money ? (text !== "" && Number.isFinite(Number(text)) ? Number(text) : undefined) : /^\d+$/.test(text) ? Number(text) : undefined;
  };
  const dirty = NUMBERS.some((n) => (draft[n.key] ?? "") !== String(valueOf(view, n.key)?.value ?? valueOf(view, n.key)?.default ?? ""));
  const invalid = NUMBERS.some((n) => numberValue(n.key, n.money) === undefined);

  async function tick() {
    setTicking(true);
    setTickNote(null);
    try {
      const result = await api.tickNow();
      setTickNote(tickText(result));
      await loadStatus();
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setTickNote(err instanceof Error ? err.message : String(err));
    } finally {
      setTicking(false);
    }
  }

  return (
    <div className="settings-proactive">
      <section className="setting-group">
        <h3>능동성</h3>
        <p className="hint">
          Kairos가 시키지 않아도 상황을 살펴보고 할 일을 제안하거나 물어봅니다. 점검은 '일반' 설정의 작은 모델로 요청을 한 번만 보내고, 바뀐 것이 없으면 요청 자체를 하지 않습니다.
          앱이 실행 중일 때만 동작합니다(창을 닫아 트레이에 있어도 괜찮습니다).
        </p>

        <div className="mode-options" role="radiogroup" aria-label="능동성 단계">
          {(["off", "suggest", "act"] as const).map((id) => (
            <label key={id} className={`mode-option ${mode === id ? "on" : ""}`}>
              <input type="radio" name="proactive-mode" checked={mode === id} onChange={() => void save({ "proactive.mode": id })} />
              <span className="mode-text">
                <span className="mode-name">
                  {MODE_TEXT[id]?.name} <span className="mode-short">· {MODE_TEXT[id]?.short}</span>
                </span>
                <span className="mode-long">{MODE_TEXT[id]?.long}</span>
              </span>
            </label>
          ))}
        </div>
      </section>

      <section className="setting-group heartbeat-status" aria-label="점검 상태">
        <h3>점검 상태</h3>
        {status ? (
          <>
            <dl className="facts">
              <dt>마지막 점검</dt>
              <dd>
                {status.last_tick ? (
                  <>
                    {whenText(status.last_tick.at)} · {tickText(status.last_tick)}
                    {status.last_tick.manual ? " (직접 실행)" : ""}
                  </>
                ) : (
                  "아직 없음"
                )}
              </dd>
              <dt>다음 점검</dt>
              <dd>{status.mode === "off" ? "꺼져 있음" : `${whenText(status.next_tick_at)} (${intervalText(status.interval_minutes)})${status.quiet_now ? " · 지금은 방해 금지 시간" : ""}`}</dd>
              <dt>오늘 점검 비용</dt>
              <dd>
                ${status.spent_today_usd.toFixed(4)} / 한도 ${status.daily_cap_usd.toFixed(2)}
              </dd>
              <dt>오늘 올린 제안·질문</dt>
              <dd>
                {status.proposals_today} / {status.max_per_day}건
                {status.mode === "act" && ` · 스스로 시작 ${status.starts_today} / ${status.act_max_per_day}건`}
              </dd>
            </dl>
            <div className="button-row">
              <button type="button" className="secondary" disabled={ticking || mode === "off"} onClick={() => void tick()}>
                <Icon name="refresh" size={15} /> {ticking ? "점검 중…" : "지금 점검"}
              </button>
              {tickNote && (
                <span className="tick-note" role="status">
                  {tickNote}
                </span>
              )}
              {mode === "off" && <span className="muted-text">꺼져 있어 점검할 수 없습니다.</span>}
            </div>
          </>
        ) : (
          <p className="hint">불러오는 중…</p>
        )}
      </section>

      <section className="setting-group">
        <h3>한도</h3>
        {NUMBERS.filter((n) => !n.actOnly || mode === "act").map((n) => {
          const message = fieldErrors[n.key] ?? (numberValue(n.key, n.money) === undefined ? "숫자를 입력하세요." : null);
          return (
            <div key={n.key} className={`setting-row ${message ? "has-error" : ""}`}>
              <div className="setting-head">
                <label className="setting-label" htmlFor={n.key}>
                  {n.label}
                </label>
              </div>
              <div className="setting-control">
                <div className="number-control">
                  <input
                    id={n.key}
                    inputMode={n.money ? "decimal" : "numeric"}
                    value={draft[n.key] ?? ""}
                    aria-invalid={!!message || undefined}
                    onChange={(event) => {
                      setDraft({ ...draft, [n.key]: event.target.value });
                      setSaved(false);
                    }}
                  />
                  <span className="unit">{n.unit}</span>
                </div>
              </div>
              {message && <p className="field-error">{message}</p>}
              <p className="hint">{n.help}</p>
            </div>
          );
        })}
        <div className="setting-row">
          <div className="setting-head">
            <span className="setting-label">알림</span>
          </div>
          <label className="switch-row inline">
            <input type="checkbox" role="switch" checked={notifyOn} onChange={(event) => void save({ "notifications.proactive": event.target.checked ? null : false })} />
            <span className="switch-name">{notifyOn ? "켜짐" : "꺼짐"}</span>
          </label>
          <p className="hint">
            점검이 제안·질문을 올리거나 업무를 시작했을 때 알립니다. 방해 금지 시간에는 점검 자체를 건너뜁니다.{" "}
            <button type="button" className="link" onClick={onGoToApp}>
              방해 금지 시간은 '앱' 설정에서 바꿉니다
            </button>
          </p>
        </div>
        <div className="save-bar" role="group" aria-label="능동성 한도 저장">
          <div className="save-status" role="status" aria-live="polite">
            {error ? <span className="bad-text">{error}</span> : saved ? <span className="good-text">저장했습니다.</span> : dirty ? "저장하지 않은 변경이 있습니다." : ""}
          </div>
          <button type="button" className="secondary" disabled={!dirty} onClick={() => adopt(view)}>
            되돌리기
          </button>
          <button
            type="button"
            className="primary"
            disabled={!dirty || invalid}
            onClick={() => void save(Object.fromEntries(NUMBERS.map((n) => [n.key, numberValue(n.key, n.money) ?? null])))}
          >
            저장
          </button>
        </div>
        <p className="hint cost-note">
          비용 안내: 기본값(제안, 60분마다)에서 점검 1번은 입력 약 3천 토큰, 출력 약 200토큰의 작은 모델 요청이라 약 $0.0004(0.05센트)입니다. 하루 24번 모두 모델을 불러도 약 1센트이고,
          바뀐 것이 없는 점검은 요청 자체를 하지 않아 비용이 들지 않으며, 하루 한도(기본 $0.50)를 넘으면 점검은 그날 멈춥니다. '실행' 단계에서 스스로 시작한 업무와 감시 '점검'은 별도의
          업무로 돌아가므로 그 비용이 따로 듭니다(각각 위의 예산 안에서).
        </p>
      </section>

      <Watchers onAuthError={onAuthError} onOpenTask={onOpenTask} />
    </div>
  );
}

// ---------------------------------------------------------------- watchers

interface WatcherDraft {
  id: string | null;
  kind: "folder" | "check";
  name: string;
  path: string;
  glob: string;
  prompt: string;
  minutes: string;
  keep: string;
}

const EMPTY_WATCHER: WatcherDraft = { id: null, kind: "folder", name: "", path: "", glob: "", prompt: "", minutes: "60", keep: "10" };

function Watchers({ onAuthError, onOpenTask }: { onAuthError: () => void; onOpenTask: (id: string) => void }) {
  const [items, setItems] = useState<WatcherView[] | null>(null);
  const [editing, setEditing] = useState<WatcherDraft | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [formError, setFormError] = useState<string | null>(null);
  const [opened, setOpened] = useState<string | null>(null);
  const [runs, setRuns] = useState<TaskSummary[]>([]);

  const load = useCallback(async () => {
    try {
      setItems(await api.watchers());
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    }
  }, [onAuthError]);

  useEffect(() => {
    void load();
    const timer = window.setInterval(() => void load(), 6000);
    return () => window.clearInterval(timer);
  }, [load]);

  async function act(work: () => Promise<unknown>) {
    setError(null);
    try {
      await work();
      await load();
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function showRuns(id: string) {
    if (opened === id) {
      setOpened(null);
      return;
    }
    try {
      setRuns(await api.watcherRuns(id));
      setOpened(id);
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    }
  }

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (!editing) return;
    setFormError(null);
    const body = {
      name: editing.name,
      kind: editing.kind,
      path: editing.kind === "folder" ? editing.path : undefined,
      glob: editing.kind === "folder" ? editing.glob : undefined,
      prompt: editing.kind === "check" ? editing.prompt : undefined,
      every_minutes: editing.kind === "check" ? Number(editing.minutes) : undefined,
      keep_runs: editing.kind === "check" ? Number(editing.keep) : undefined,
    };
    try {
      if (editing.id) await api.updateWatcher(editing.id, body);
      else await api.createWatcher(body);
      setEditing(null);
      await load();
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setFormError(err instanceof Error ? err.message : String(err));
    }
  }

  return (
    <section className="setting-group watchers" aria-labelledby="watchers-title">
      <div className="group-head">
        <h3 id="watchers-title">감시</h3>
        <button type="button" className="secondary compact push" onClick={() => { setFormError(null); setEditing({ ...EMPTY_WATCHER }); }}>
          <Icon name="plus" size={15} /> 감시 추가
        </button>
      </div>
      <p className="hint">
        <strong>폴더 감시</strong>는 점검할 때마다 폴더의 새 파일과 바뀐 파일을 살펴봅니다(링크는 따라가지 않고, 파일 수와 깊이를 제한합니다). 처음 한 번은 지금 있는 파일을 기억만 합니다.{" "}
        <strong>점검</strong>은 정해진 간격으로 읽기 전용 업무를 조용히 실행합니다(예: "메일 커넥터로 급한 메일이 있는지 확인"). 쓰기·셸·화면 조작은 쓰지 못하고, 알릴 일이 있을 때만 알림이나 할 일 제안을
        남깁니다. 조용한 실행은 대화 목록에 나오지 않고 여기 기록에서 봅니다.
      </p>
      {error && <p className="banner bad">{error}</p>}
      {items && items.length === 0 && <p className="empty">감시가 없습니다.</p>}
      <ul className="watcher-list">
        {(items ?? []).map((item) => (
          <li key={item.id} className={`watcher ${item.enabled ? "" : "paused"}`}>
            <div className="schedule-head">
              <h4>{item.name}</h4>
              <span className="chip">{item.kind === "folder" ? "폴더" : "점검"}</span>
              {!item.enabled && <span className="chip">일시중지</span>}
              {item.partial && <span className="chip attention" title="파일이 많거나 깊어 일부만 확인했습니다">일부만 확인</span>}
            </div>
            <p className="schedule-rule">
              {item.kind === "folder" ? (
                <>
                  <code>{item.path}</code>
                  {item.glob ? ` · ${item.glob}` : ""}
                </>
              ) : (
                <>
                  {intervalText(item.every_minutes ?? 0)} · {item.prompt}
                </>
              )}
            </p>
            <p className="hint">
              {item.kind === "folder"
                ? item.last_scan_at
                  ? `마지막 확인 ${whenText(item.last_scan_at)}`
                  : "점검 때 처음 확인합니다"
                : `${item.enabled ? `다음 ${whenText(item.next_run)}` : ""}${item.last_run_at ? ` · 마지막 ${whenText(item.last_run_at)}` : ""} · 조용한 기록 ${item.quiet_runs}개 (최대 ${item.keep_runs}개 보관)`}
              {item.last_error && <span className="bad-text"> · {item.last_error}</span>}
            </p>
            <div className="schedule-actions">
              {item.kind === "check" && (
                <>
                  <button type="button" className="secondary compact" onClick={() => void act(() => api.runWatcher(item.id))}>
                    지금 점검
                  </button>
                  <button type="button" className="secondary compact" aria-expanded={opened === item.id} onClick={() => void showRuns(item.id)}>
                    기록 {opened === item.id ? "접기" : "보기"}
                  </button>
                </>
              )}
              <button type="button" className="secondary compact" onClick={() => void act(() => api.updateWatcher(item.id, { enabled: !item.enabled }))}>
                {item.enabled ? "일시중지" : "다시 켜기"}
              </button>
              <button
                type="button"
                className="secondary compact"
                onClick={() => {
                  setFormError(null);
                  setEditing({
                    id: item.id,
                    kind: item.kind,
                    name: item.name,
                    path: item.path ?? "",
                    glob: item.glob ?? "",
                    prompt: item.prompt ?? "",
                    minutes: String(item.every_minutes ?? 60),
                    keep: String(item.keep_runs),
                  });
                }}
              >
                편집
              </button>
              <button type="button" className="danger" onClick={() => window.confirm(`'${item.name}' 감시를 삭제할까요?`) && void act(() => api.deleteWatcher(item.id))}>
                삭제
              </button>
            </div>
            {opened === item.id && (
              <ul className="run-list" aria-label={`${item.name} 기록`}>
                {runs.length === 0 && <li className="muted-text">아직 실행 기록이 없습니다.</li>}
                {runs.map((run) => (
                  <li key={run.id}>
                    <button type="button" className="link" onClick={() => onOpenTask(run.id)}>
                      {run.title}
                    </button>
                    <span className={`chip ${statusTone(run.status)}`}>{STATUS_LABEL[run.status]}</span>
                    {!run.quiet && <span className="chip attention">알림 있음</span>}
                  </li>
                ))}
              </ul>
            )}
          </li>
        ))}
      </ul>

      {editing && (
        <div className="overlay inner" onMouseDown={(event) => event.target === event.currentTarget && setEditing(null)}>
          <form className="dialog" role="dialog" aria-modal="true" aria-label="감시" onSubmit={(event) => void submit(event)}>
            <h2>{editing.id ? "감시 편집" : "감시 추가"}</h2>
            <label className="field">
              <span className="label">이름</span>
              <input value={editing.name} maxLength={60} onChange={(event) => setEditing({ ...editing, name: event.target.value })} placeholder="예: 다운로드 폴더" autoFocus />
            </label>
            {!editing.id && (
              <div className="segmented" role="radiogroup" aria-label="종류">
                {(["folder", "check"] as const).map((kind) => (
                  <button key={kind} type="button" role="radio" aria-checked={editing.kind === kind} className={editing.kind === kind ? "on" : ""} onClick={() => setEditing({ ...editing, kind })}>
                    {kind === "folder" ? "폴더 감시" : "점검(읽기 전용 업무)"}
                  </button>
                ))}
              </div>
            )}
            {editing.kind === "folder" ? (
              <>
                <label className="field">
                  <span className="label">감시할 폴더</span>
                  <input value={editing.path} onChange={(event) => setEditing({ ...editing, path: event.target.value })} placeholder="C:\Users\...\Downloads" spellCheck={false} />
                </label>
                <label className="field">
                  <span className="label">파일 패턴 (선택)</span>
                  <input value={editing.glob} onChange={(event) => setEditing({ ...editing, glob: event.target.value })} placeholder="예: *.pdf" spellCheck={false} />
                </label>
              </>
            ) : (
              <>
                <label className="field">
                  <span className="label">점검할 내용</span>
                  <textarea rows={4} value={editing.prompt} onChange={(event) => setEditing({ ...editing, prompt: event.target.value })} placeholder="예: 메일 커넥터로 받은편지함에서 오늘 답이 필요한 급한 메일이 있는지 확인해 줘." />
                </label>
                <div className="inline-field">
                  <span>간격</span>
                  <input className="short" inputMode="numeric" value={editing.minutes} aria-label="간격(분)" onChange={(event) => setEditing({ ...editing, minutes: event.target.value })} />
                  <span>분마다 (최소 15분)</span>
                </div>
                <div className="inline-field">
                  <span>기록 보관</span>
                  <input className="short" inputMode="numeric" value={editing.keep} aria-label="보관할 조용한 기록 수" onChange={(event) => setEditing({ ...editing, keep: event.target.value })} />
                  <span>개 (조용히 끝난 실행만, 오래된 것부터 지웁니다)</span>
                </div>
                <p className="hint">작은 모델로 읽기 전용으로 실행됩니다. 연결 도구는 '읽기 전용'으로 표시된 것만 쓸 수 있습니다.</p>
              </>
            )}
            {formError && <p className="field-error" role="alert">{formError}</p>}
            <div className="dialog-actions">
              <button type="button" className="secondary" onClick={() => setEditing(null)}>
                취소
              </button>
              <button type="submit" className="primary">
                저장
              </button>
            </div>
          </form>
        </div>
      )}
    </section>
  );
}
