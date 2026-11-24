// 보안: what protects Kairos itself and what it found. Isolation, the access token, the protected
// places, how commands are read, and changes to protected files that nobody announced.

import { useCallback, useEffect, useState, type ReactNode } from "react";
import { ApiError, AuthError, api } from "./api";
import { ChangeActions } from "./ChangeActions";
import { TAMPER_KIND_LABEL } from "./format";
import type { Info, SecurityEvent, SecurityView } from "./types";

type Values = Record<string, string | number | boolean | string[] | null>;

const EVENT_LABEL: Record<string, string> = {
  tamper: "명령이 바꿈 (확인 필요)",
  kept: "그대로 두기로 함",
  restored: "되돌림",
  edited: "직접 바뀐 것으로 받아들임",
};

/** What happened, in words; a config file the user edited gets its own quiet line. */
function eventLabel(event: SecurityEvent): string {
  if (event.event === "edited" && event.kind === "config") return "설정 파일이 바뀌었습니다";
  return EVENT_LABEL[event.event] ?? event.event;
}

const ISOLATION_TONE: Record<string, "good" | "bad" | "attention"> = {
  available: "good",
  unavailable: "attention",
  timed_out: "attention",
  off: "attention",
};
const ISOLATION_LABEL: Record<string, string> = {
  available: "켜짐",
  unavailable: "이 PC에서는 쓸 수 없음",
  timed_out: "확인이 끝나지 않아 쓰지 않음",
  off: "꺼짐",
};

function when(time: string): string {
  const date = new Date(time);
  return Number.isNaN(date.getTime())
    ? time
    : date.toLocaleString("ko-KR", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

export function SettingsSecurity({ info, onChanged, onAuthError }: { info: Info; onChanged: () => void; onAuthError: () => void }) {
  const [view, setView] = useState<SecurityView | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [hosts, setHosts] = useState((info.security.isolation.hosts ?? []).join("\n"));
  const [reviewing, setReviewing] = useState<number | null>(null);

  const load = useCallback(() => {
    api
      .security()
      .then((next) => {
        setView(next);
        setLoadError(null);
      })
      .catch((error: unknown) => {
        if (error instanceof AuthError) onAuthError();
        else setLoadError(error instanceof Error ? error.message : String(error));
      });
  }, [onAuthError]);

  useEffect(() => {
    load();
  }, [load]);

  async function save(values: Values) {
    setBusy(true);
    setSaveError(null);
    try {
      await api.saveConfig(values);
      onChanged();
      load();
    } catch (error) {
      if (error instanceof AuthError) onAuthError();
      else setSaveError(error instanceof ApiError || error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  }

  const security = info.security;
  const isolation = security.isolation;
  const toggle = (key: string, label: string, on: boolean, help: ReactNode) => (
    <div className="setting-row" key={key}>
      <label className="switch-row inline">
        <input type="checkbox" role="switch" checked={on} disabled={busy} onChange={(event) => void save({ [key]: event.target.checked })} />
        <span className="switch-name">{label}</span>
      </label>
      <p className="hint">{help}</p>
    </div>
  );

  const open = view?.open ?? [];
  const events: SecurityEvent[] = view?.events ?? [];

  return (
    <div className="settings-general settings-security">
      {loadError && (
        <p className="banner bad" role="alert">
          {loadError}
        </p>
      )}
      {saveError && (
        <p className="banner bad" role="alert">
          {saveError}
        </p>
      )}

      {open.length > 0 && (
        <section className="setting-group security-open" aria-label="확인이 필요한 변경">
          <h3>확인이 필요한 변경</h3>
          <p className="hint">명령이 Kairos를 거치지 않고 바꾼 파일입니다. 정할 때까지 그 파일은 신뢰하지 않습니다.</p>
          {open.map((change) => (
            <div className="card tamper open" key={change.id}>
              <h2>
                {change.kind_label}
                {change.files.length > 0 && <span className="hint"> · {change.files.slice(0, 4).join(", ")}</span>}
              </h2>
              <ChangeActions id={change.id} canRestore={change.can_restore} onResolved={load} onAuthError={onAuthError} />
            </div>
          ))}
        </section>
      )}

      <section className="setting-group" aria-label="격리 실행">
        <h3>격리 실행</h3>
        <div className="setting-row">
          <div className="setting-head">
            <span className="setting-label">상태</span>
            <span className={`chip ${ISOLATION_TONE[isolation.status] ?? ""}`}>{ISOLATION_LABEL[isolation.status] ?? isolation.status}</span>
          </div>
          <p className="hint">{isolation.detail}</p>
          {isolation.status === "available" && (
            <p className="hint">
              네트워크: {isolation.network === "allow" ? "모두 허용" : isolation.network === "deny" ? "모두 막음" : `지정한 사이트만 (${isolation.hosts.length}개)`}
            </p>
          )}
        </div>
        <div className="setting-row">
          <label className="setting-label" htmlFor="isolation-mode">
            격리 사용
          </label>
          <select id="isolation-mode" className="setting-control" value={isolation.mode} disabled={busy} onChange={(event) => void save({ "policy.isolation": event.target.value })}>
            <option value="auto">가능하면 자동으로 사용</option>
            <option value="off">사용 안 함</option>
          </select>
          <p className="hint">켜려면 앱을 다시 시작해야 할 수 있습니다. 격리가 켜져 있어도 승인과 변경 감지는 그대로 동작합니다.</p>
        </div>
        <div className="setting-row">
          <label className="setting-label" htmlFor="isolation-network">
            격리된 명령의 네트워크
          </label>
          <select id="isolation-network" className="setting-control" value={isolation.network} disabled={busy} onChange={(event) => void save({ "policy.isolation_network": event.target.value })}>
            <option value="allow">모두 허용 (기본)</option>
            <option value="listed">지정한 사이트만</option>
            <option value="deny">모두 막음</option>
          </select>
          {isolation.network === "listed" && (
            <>
              <textarea
                className="setting-control"
                rows={3}
                value={hosts}
                aria-label="허용할 사이트"
                placeholder={"예: github.com\npypi.org"}
                onChange={(event) => setHosts(event.target.value)}
                onBlur={() =>
                  void save({ "policy.isolation_hosts": hosts.split(/[\s,]+/).filter((host) => host !== "") })
                }
              />
              <p className="hint">줄이나 쉼표로 나눠 적습니다. 사이트 주소는 명령을 시작할 때 IP로 바뀌어 적용되므로 자주 바뀌는 사이트는 막힐 수 있습니다.</p>
            </>
          )}
        </div>
      </section>

      <section className="setting-group" aria-label="접근 토큰">
        <h3>접근 토큰</h3>
        <dl className="facts">
          <dt>방식</dt>
          <dd>
            {security.token.mode === "memory"
              ? `실행할 때마다 새로 만들어 메모리에만 둡니다${security.token.env_override ? " (환경 변수로 지정됨)" : ""}`
              : "토큰 파일을 데이터 폴더에 둡니다 (kairos serve가 출력하는 링크용)"}
          </dd>
          <dt>승인 보호</dt>
          <dd>
            {security.token.guard
              ? "승인·설정 변경 같은 요청은 디스크에 쓰지 않는 두 번째 비밀값도 필요합니다. 터미널이 출력한 링크로 연 화면에서만 보낼 수 있습니다."
              : "토큰 하나로 충분합니다. 토큰이 디스크에 없어 명령이 읽을 수 없습니다."}
          </dd>
        </dl>
      </section>

      <section className="setting-group" aria-label="보호되는 위치">
        <h3>보호되는 위치</h3>
        <p className="hint">이 위치를 건드리는 명령과 파일 편집은 항상 승인을 받고, “항상 허용” 규칙이나 이 대화의 허용으로 넘어가지 않습니다.</p>
        <dl className="facts">
          {(view?.locations ?? []).map((location) => (
            <div className="fact-row" key={location.label}>
              <dt>{location.label}</dt>
              <dd>
                <code>{location.path}</code>
              </dd>
            </div>
          ))}
        </dl>
        <p className="hint">승인 규칙, 예약, 감시, 설정 파일, 스킬, 기억은 명령이 실행된 뒤 바뀌었는지 비교합니다.</p>
      </section>

      <section className="setting-group" aria-label="명령 검토">
        <h3>명령 검토</h3>
        <div className="setting-row">
          <label className="setting-label" htmlFor="classifier-mode">
            판별 방식
          </label>
          <select id="classifier-mode" className="setting-control" value={security.classifier} disabled={busy} onChange={(event) => void save({ "policy.classifier": event.target.value })}>
            <option value="extended">확장 (인라인 코드, 인코딩, 스크립트, 난독화까지 읽음)</option>
            <option value="basic">기본 (알려진 명령어와 문구만)</option>
          </select>
          <p className="hint">확장 방식도 보안 경계가 아닙니다. 읽을 수 없는 코드는 안전하다고 보지 않고 묻습니다.</p>
        </div>
        {toggle("policy.protect_state", "Kairos 자체 상태 보호", security.protect_state, "데이터 폴더, 설정 파일, 접근 토큰, 로컬 API 주소를 건드리는 명령은 항상 묻습니다.")}
        {toggle("policy.tamper_check", "변경 감지", security.tamper_check, "명령이 실행된 뒤 승인 규칙·예약·감시·설정·스킬·기억이 몰래 바뀌었는지 비교하고, 바뀌면 알립니다.")}
      </section>

      <section className="setting-group" aria-label="최근 변경 감지">
        <h3>최근 변경 감지와 원격 접속 기록</h3>
        {events.length === 0 ? (
          <p className="hint">아직 감지된 변경이 없습니다.</p>
        ) : (
          <ul className="security-events">
            {events.map((event, index) => {
              const isOpen = event.event === "tamper" && event.id !== null && open.some((change) => change.id === event.id);
              return (
                <li key={`${event.time}-${index}`} className={isOpen ? "open" : ""}>
                  <span className="event-time">{when(event.time)}</span>
                  <span className="event-what">
                    {event.event === "remote" ? (
                      <>
                        <strong>원격 접속</strong> · {event.files[0] ?? ""}
                      </>
                    ) : (
                      <>
                        <strong>{TAMPER_KIND_LABEL[event.kind] ?? event.kind_label}</strong> · {eventLabel(event)}
                        {event.files.length > 0 && <span className="hint"> · {event.files.slice(0, 3).join(", ")}</span>}
                      </>
                    )}
                  </span>
                  {isOpen && event.id !== null && (
                    <button type="button" className="secondary" onClick={() => setReviewing(reviewing === event.id ? null : event.id)}>
                      검토
                    </button>
                  )}
                  {isOpen && event.id !== null && reviewing === event.id && (
                    <div className="event-review">
                      <ChangeActions id={event.id} canRestore={open.find((c) => c.id === event.id)?.can_restore ?? false} onResolved={load} onAuthError={onAuthError} />
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        )}
      </section>
    </div>
  );
}
