// 정보: the version, the build, and the optional new-version notice. The notice stays off until
// an address for the update manifest is saved; then Kairos looks once a day and on request.
// Nothing is downloaded or run: the banner offers a button that opens the download page in the
// system browser. The manifest is untrusted, so its notes are rendered as plain text.

import { useCallback, useEffect, useState } from "react";
import { ApiError, AuthError, api } from "./api";
import type { Info, UpdateStatus } from "./types";

function when(iso: string | null | undefined): string {
  if (!iso) return "";
  const date = new Date(iso);
  return Number.isNaN(date.getTime()) ? "" : date.toLocaleString("ko-KR", { dateStyle: "medium", timeStyle: "short" });
}

export function buildLine(info: Pick<Info, "commit" | "build_date">): { commit: string | null; date: string } {
  return { commit: info.commit && info.commit !== "unknown" ? info.commit : null, date: info.build_date };
}

export function UpdateNotice({
  status,
  checking,
  openError,
  onOpen,
}: {
  status: UpdateStatus;
  checking: boolean;
  openError: string | null;
  onOpen: () => void;
}) {
  if (!status.configured) {
    return (
      <p className="banner quiet" data-update="off">
        새 버전 확인이 꺼져 있습니다. 업데이트 정보 주소를 저장하면 하루에 한 번 확인합니다. 주소를 저장하지 않으면 Kairos는 업데이트를 위해 인터넷에 접속하지 않습니다.
      </p>
    );
  }
  if (status.state === "available" && status.latest) {
    return (
      <div className="banner update-available" data-update="available" role="status">
        <strong>새 버전 {status.latest.version}</strong>
        <span className="update-sub"> (지금 {status.current})</span>
        {status.latest.notes && <p className="update-notes">{status.latest.notes}</p>}
        <div className="update-actions">
          <button type="button" className="primary compact" onClick={onOpen}>
            다운로드 페이지 열기
          </button>
          <span className="hint">설치 파일은 직접 내려받아 실행합니다. Kairos가 자동으로 설치하지 않습니다.</span>
        </div>
        {openError && <p className="field-error">{openError}</p>}
      </div>
    );
  }
  if (status.state === "current") {
    return (
      <p className="banner good" data-update="current" role="status">
        최신 버전입니다 ({status.current}). 마지막 확인: {when(status.checked_at)}
      </p>
    );
  }
  if (status.state === "failed") {
    return (
      <p className="banner bad" data-update="failed" role="alert">
        새 버전을 확인하지 못했습니다{status.error ? `: ${status.error}` : "."} {checking ? "" : "잠시 뒤 다시 시도합니다."}
      </p>
    );
  }
  return (
    <p className="banner quiet" data-update="unchecked">
      아직 확인하지 않았습니다. 아래의 업데이트 확인을 누르세요.
    </p>
  );
}

export function About({ info, onChanged, onAuthError }: { info: Info; onChanged: () => void; onAuthError: () => void }) {
  const [status, setStatus] = useState<UpdateStatus | null>(null);
  const [saved, setSaved] = useState("");
  const [draft, setDraft] = useState("");
  const [checking, setChecking] = useState(false);
  const [saving, setSaving] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [openError, setOpenError] = useState<string | null>(null);

  const fail = useCallback(
    (error: unknown) => {
      if (error instanceof AuthError) onAuthError();
      else return error instanceof Error ? error.message : String(error);
      return null;
    },
    [onAuthError],
  );

  useEffect(() => {
    let cancelled = false;
    Promise.all([api.updateStatus(), api.config()])
      .then(([nextStatus, view]) => {
        if (cancelled) return;
        setStatus(nextStatus);
        const field = view.fields.find((entry) => entry.key === "app.update_url");
        const value = typeof field?.value === "string" ? field.value : "";
        setSaved(value);
        setDraft(value);
      })
      .catch((error: unknown) => {
        if (!cancelled) setLoadError(fail(error));
      });
    return () => {
      cancelled = true;
    };
  }, [fail]);

  async function saveAddress() {
    setSaving(true);
    setProblem(null);
    try {
      const value = draft.trim();
      const view = await api.saveConfig({ "app.update_url": value === "" ? null : value });
      const field = view.fields.find((entry) => entry.key === "app.update_url");
      const next = typeof field?.value === "string" ? field.value : "";
      setSaved(next);
      setDraft(next);
      setStatus(await api.updateStatus());
      onChanged();
    } catch (error) {
      if (error instanceof ApiError) setProblem(error.fields["app.update_url"] ?? error.message);
      else setProblem(fail(error));
    } finally {
      setSaving(false);
    }
  }

  async function checkNow() {
    setChecking(true);
    setOpenError(null);
    try {
      setStatus(await api.checkUpdate());
      onChanged();
    } catch (error) {
      setLoadError(fail(error));
    } finally {
      setChecking(false);
    }
  }

  async function openDownload() {
    setOpenError(null);
    try {
      await api.openUpdate();
    } catch (error) {
      setOpenError(error instanceof Error ? error.message : String(error));
    }
  }

  const build = buildLine(info);
  const configured = saved !== "";
  return (
    <>
      <section>
        <h3>Kairos</h3>
        <dl className="facts">
          <dt>버전</dt>
          <dd>{info.version}</dd>
          <dt>빌드</dt>
          <dd>
            {build.commit ? <code>{build.commit}</code> : "커밋 정보 없음"} · {build.date}
          </dd>
          <dt>데이터 폴더</dt>
          <dd>{info.data_dir}</dd>
        </dl>
        <p className="hint">대화 기록, 기억, 배운 절차, 로그가 데이터 폴더에 저장됩니다. 설정 화면에서 모두 볼 수 있어 폴더를 직접 열 일은 없습니다. 프로그램을 지워도 데이터 폴더는 지워지지 않습니다.</p>
      </section>
      <section className="setting-group" aria-labelledby="about-update">
        <h3 id="about-update">새 버전 확인</h3>
        {loadError && (
          <p className="banner bad" role="alert">
            {loadError}
          </p>
        )}
        {status ? (
          <UpdateNotice status={status} checking={checking} openError={openError} onOpen={() => void openDownload()} />
        ) : (
          !loadError && <p className="hint">불러오는 중…</p>
        )}
        <div className="setting-row">
          <div className="setting-head">
            <label className="setting-label" htmlFor="update-url">
              업데이트 정보 주소
            </label>
          </div>
          <p className="hint">
            https 주소의 작은 JSON 파일입니다 (<code>version</code>, <code>notes</code>, <code>download_url</code>). 비워 두면 새 버전을 확인하지 않습니다.
          </p>
          <div className="update-url-row">
            <input
              id="update-url"
              type="url"
              inputMode="url"
              spellCheck={false}
              autoComplete="off"
              placeholder="https://example.com/kairos/latest.json"
              value={draft}
              disabled={saving}
              aria-invalid={problem ? true : undefined}
              onChange={(event) => setDraft(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && draft.trim() !== saved) void saveAddress();
              }}
            />
            <button type="button" className="secondary" disabled={saving || draft.trim() === saved} onClick={() => void saveAddress()}>
              저장
            </button>
          </div>
          {problem && <p className="field-error">{problem}</p>}
        </div>
        <div className="update-actions">
          <button type="button" className="secondary" disabled={!configured || checking || draft.trim() !== saved} onClick={() => void checkNow()}>
            {checking ? "확인하는 중…" : "업데이트 확인"}
          </button>
          {!configured && <span className="hint">주소를 저장하면 쓸 수 있습니다.</span>}
        </div>
      </section>
      <section>
        <h3>단축키</h3>
        <dl className="facts">
          <dt>새 대화</dt>
          <dd>
            <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>O</kbd> 또는 <kbd>Ctrl</kbd> + <kbd>N</kbd>
          </dd>
          <dt>보내기</dt>
          <dd>
            <kbd>Enter</kbd> (줄 바꿈은 <kbd>Shift</kbd> + <kbd>Enter</kbd>)
          </dd>
          <dt>닫기</dt>
          <dd>
            <kbd>Esc</kbd>
          </dd>
          {info.desktop && (
            <>
              <dt>화면 조작 중단</dt>
              <dd>
                <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>Esc</kbd>
              </dd>
            </>
          )}
        </dl>
      </section>
    </>
  );
}
