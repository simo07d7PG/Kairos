// 정보: the version and build of this Kairos, its updates, where its data lives, and the keys it
// knows.

import { useEffect, useState } from "react";
import { ApiError, AuthError, api } from "./api";
import { formatDateTime } from "./format";
import type { Info, UpdateState, UpdateStatus } from "./types";
import pretendardLicense from "./fonts/Pretendard-OFL.txt?url";

/** Where a build that cannot update itself gets new versions. */
const RELEASES = "https://github.com/simo07d7PG/Kairos/releases/latest";
/** While these last the page asks again every second. */
const MOVING: UpdateState[] = ["checking", "downloading", "installing"];

export function buildLine(info: Pick<Info, "commit" | "build_date">): { commit: string | null; date: string } {
  return { commit: info.commit && info.commit !== "unknown" ? info.commit : null, date: info.build_date };
}

/** The one line that says where the update stands. */
export function updateLine(status: UpdateStatus): string {
  switch (status.state) {
    case "idle":
      return "아직 확인 안 함.";
    case "checking":
      return "새 버전 확인 중.";
    case "up_to_date": {
      const when = status.checked_at ? formatDateTime(status.checked_at) : "";
      return when ? `최신 버전. (${when} 확인)` : "최신 버전.";
    }
    case "available":
      return `새 버전 ${status.latest ?? ""} 설치 가능. 현재 ${status.current}.`;
    case "downloading":
      return status.progress === null ? "내려받는 중." : `내려받는 중. ${status.progress}%`;
    case "installing":
      return "설치 시작. 잠시 뒤 Kairos 다시 열림.";
    case "error": {
      const reason = status.error ?? "업데이트 확인 실패.";
      return status.auto_check ? `${reason} 3시간 뒤 다시 확인.` : reason;
    }
  }
}

interface Props {
  info: Info;
  onChanged: () => void;
  onAuthError: () => void;
}

export function About({ info, onChanged, onAuthError }: Props) {
  const build = buildLine(info);
  return (
    <>
      <section>
        <h3>Kairos</h3>
        <dl className="facts k-group">
          <div className="fact-row">
            <dt>버전</dt>
            <dd className="num">{info.version}</dd>
          </div>
          <div className="fact-row">
            <dt>빌드</dt>
            <dd>
              {build.commit ? <code>{build.commit}</code> : "커밋 정보 없음"} · {build.date}
            </dd>
          </div>
          <div className="fact-row">
            <dt>데이터 폴더</dt>
            <dd>{info.data_dir}</dd>
          </div>
        </dl>
        <p className="hint">대화, 기록, 기억, 배운 방법 저장 위치. 프로그램을 지워도 남음.</p>
      </section>
      <Updates initial={info.update} desktop={info.app.host === "desktop"} onChanged={onChanged} onAuthError={onAuthError} />
      <section>
        <h3>단축키</h3>
        <dl className="facts k-group">
          <div className="fact-row">
            <dt>보내기</dt>
            <dd>
              <kbd>Enter</kbd> (줄 바꿈은 <kbd>Shift</kbd> + <kbd>Enter</kbd>)
            </dd>
          </div>
          <div className="fact-row">
            <dt>닫기</dt>
            <dd>
              <kbd>Esc</kbd>
            </dd>
          </div>
          {info.desktop && (
            <div className="fact-row">
              <dt>화면 조작 중단</dt>
              <dd>
                <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>Esc</kbd>
              </dd>
            </div>
          )}
        </dl>
      </section>
      <p className="hint">
        글꼴: <a href={pretendardLicense} target="_blank" rel="noreferrer">Pretendard</a> (SIL OFL 1.1)
      </p>
    </>
  );
}

/** 업데이트: checks on request, installs only on the owner's click, and the automatic check's switch. */
function Updates({ initial, desktop, onChanged, onAuthError }: { initial: UpdateStatus; desktop: boolean } & Omit<Props, "info">) {
  const [status, setStatus] = useState(initial);
  const [refusal, setRefusal] = useState<string | null>(null);
  const [sending, setSending] = useState(false);
  const moving = MOVING.includes(status.state);

  // The page's regular refresh brings what an automatic check found; a running step is followed below.
  useEffect(() => {
    if (!MOVING.includes(initial.state)) setStatus(initial);
  }, [initial]);

  useEffect(() => {
    if (!moving) return;
    const timer = window.setInterval(() => {
      api.updateStatus().then(setStatus, (failure: unknown) => {
        // While installing the app closes; no answer is expected then.
        if (failure instanceof AuthError) onAuthError();
      });
    }, 1000);
    return () => window.clearInterval(timer);
  }, [moving, onAuthError]);

  const send = async (call: () => Promise<UpdateStatus>) => {
    setSending(true);
    setRefusal(null);
    try {
      setStatus(await call());
    } catch (failure) {
      if (failure instanceof AuthError) onAuthError();
      else setRefusal(failure instanceof ApiError || failure instanceof Error ? failure.message : String(failure));
    } finally {
      setSending(false);
    }
  };

  const setAuto = async (on: boolean) => {
    setSending(true);
    setRefusal(null);
    try {
      await api.saveConfig({ "app.update_check": on });
      setStatus(await api.updateStatus());
      onChanged();
    } catch (failure) {
      if (failure instanceof AuthError) onAuthError();
      else setRefusal(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setSending(false);
    }
  };

  if (!status.supported) {
    return (
      <section aria-labelledby="about-update">
        <h3 id="about-update">업데이트</h3>
        <p className="k-group k-group-empty">
          {desktop ? "이 빌드는 앱 안에서 업데이트 불가." : "브라우저로 열면 앱 안에서 업데이트 불가."}{" "}
          <a href={RELEASES} target="_blank" rel="noreferrer">
            릴리스 페이지
          </a>
          에서 새 버전 받기.
        </p>
      </section>
    );
  }

  const available = status.state === "available";
  // A failed check or download stays beside an update that can still be installed.
  const aside = status.state !== "error" && status.error ? status.error : null;
  return (
    <section aria-labelledby="about-update">
      <h3 id="about-update">업데이트</h3>
      <div className="k-group">
        <div className="setting-row">
          <p className="k-update-line" role="status">
            {updateLine(status)}
          </p>
          {aside && <p className="hint">{aside}</p>}
          {available && status.notes && <p className="k-update-notes">{status.notes}</p>}
          {available && <p className="hint">설치 중 Kairos가 잠시 닫혔다가 다시 열림. 맡긴 일은 그대로 유지.</p>}
          <div className="button-row k-update-actions">
            {(available || status.state === "downloading" || status.state === "installing") && (
              <button type="button" className="primary" disabled={!available || sending} onClick={() => void send(api.installUpdate)}>
                설치하고 다시 시작
              </button>
            )}
            <button type="button" className="secondary" disabled={moving || sending} onClick={() => void send(api.checkUpdate)}>
              업데이트 확인
            </button>
          </div>
          {refusal && (
            <p className="field-error" role="alert">
              {refusal}
            </p>
          )}
        </div>
        <div className="setting-row is-switch">
          <label className="switch-row inline">
            <input
              type="checkbox"
              role="switch"
              checked={status.auto_check}
              disabled={sending}
              onChange={(event) => void setAuto(event.target.checked)}
            />
            <span className="switch-name">자동으로 확인</span>
          </label>
          <p className="hint">켜 두면 시작 1분 뒤, 이후 하루 한 번 확인. 설치는 누를 때만 진행.</p>
        </div>
      </div>
    </section>
  );
}
