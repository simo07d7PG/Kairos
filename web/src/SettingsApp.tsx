// 앱: how Kairos behaves around its window (tray, start with Windows, quick entry) and
// when it notifies. Each switch saves at once through the config API; the shortcut and the
// quiet hours save when the user confirms them. Whatever this PC cannot do says so.

import { useCallback, useEffect, useState, type KeyboardEvent, type ReactNode } from "react";
import { ApiError, AuthError, api } from "./api";
import { askWebPermission, showWebNotification, webPermission, type WebPermission } from "./notifications";
import type { ConfigView, Info } from "./types";

type Values = Record<string, string | number | boolean | string[] | null>;

const KIND_SWITCHES: { key: string; label: string; help: string }[] = [
  { key: "notifications.approvals", label: "승인·질문이 기다릴 때", help: "내 답이 있어야 진행되는 일입니다." },
  { key: "notifications.finished", label: "업무를 마쳤을 때", help: "" },
  { key: "notifications.failed", label: "업무가 실패하거나 멈췄을 때", help: "오류, 예산 한도, 반복 횟수 한도 등입니다." },
  { key: "notifications.notices", label: "Claude가 알림을 보냈을 때", help: "긴 작업의 중간 소식 같은 짧은 메모입니다." },
];

/** `Ctrl+Alt+Space` from a key press, or `null` while only modifiers are down or the key is not allowed. */
export function shortcutFromEvent(event: Pick<KeyboardEvent, "code" | "ctrlKey" | "altKey" | "shiftKey" | "metaKey">): string | null {
  const code = event.code;
  let key: string | null = null;
  if (/^Key[A-Z]$/.test(code)) key = code.slice(3);
  else if (/^Digit\d$/.test(code)) key = code.slice(5);
  else if (/^F([1-9]|1\d|2[0-4])$/.test(code)) key = code;
  else {
    const named: Record<string, string> = {
      Space: "Space",
      Enter: "Enter",
      Tab: "Tab",
      Delete: "Delete",
      Insert: "Insert",
      Home: "Home",
      End: "End",
      PageUp: "PageUp",
      PageDown: "PageDown",
      ArrowUp: "Up",
      ArrowDown: "Down",
      ArrowLeft: "Left",
      ArrowRight: "Right",
    };
    key = named[code] ?? null;
  }
  if (!key) return null;
  const parts = [event.ctrlKey && "Ctrl", event.altKey && "Alt", event.shiftKey && "Shift", event.metaKey && "Win"].filter(
    (part): part is string => typeof part === "string",
  );
  if (parts.length === 0) return null;
  return [...parts, key].join("+");
}

function splitHours(text: string): { start: string; end: string } | null {
  const match = /^(\d{2}:\d{2})-(\d{2}:\d{2})$/.exec(text);
  return match?.[1] && match[2] ? { start: match[1], end: match[2] } : null;
}

export function SettingsApp({ info, onChanged, onAuthError }: { info: Info; onChanged: () => void; onAuthError: () => void }) {
  const [view, setView] = useState<ConfigView | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [fieldErrors, setFieldErrors] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [capturing, setCapturing] = useState(false);
  const [candidate, setCandidate] = useState<string | null>(null);
  const [hours, setHours] = useState({ start: "22:00", end: "08:00" });
  const [permission, setPermission] = useState<WebPermission>(webPermission);
  const [testNote, setTestNote] = useState<string | null>(null);

  const adopt = useCallback((next: ConfigView) => {
    setView(next);
    const field = next.fields.find((entry) => entry.key === "notifications.quiet_hours");
    const parsed = typeof field?.value === "string" ? splitHours(field.value) : null;
    if (parsed) setHours(parsed);
  }, []);

  useEffect(() => {
    let cancelled = false;
    api
      .config()
      .then((next) => !cancelled && adopt(next))
      .catch((error: unknown) => {
        if (cancelled) return;
        if (error instanceof AuthError) onAuthError();
        else setLoadError(error instanceof Error ? error.message : String(error));
      });
    return () => {
      cancelled = true;
    };
  }, [adopt, onAuthError]);

  const save = useCallback(
    async (values: Values) => {
      setBusy(true);
      setSaveError(null);
      setFieldErrors({});
      try {
        adopt(await api.saveConfig(values));
        onChanged();
        return true;
      } catch (error) {
        if (error instanceof AuthError) onAuthError();
        else if (error instanceof ApiError) {
          setFieldErrors(error.fields);
          setSaveError(error.message);
        } else setSaveError(error instanceof Error ? error.message : String(error));
        return false;
      } finally {
        setBusy(false);
      }
    },
    [adopt, onChanged, onAuthError],
  );

  if (loadError) {
    return (
      <section>
        <h3>앱</h3>
        <p className="banner bad" role="alert">
          {loadError}
        </p>
      </section>
    );
  }
  if (!view) {
    return (
      <section>
        <h3>앱</h3>
        <p className="hint">불러오는 중…</p>
      </section>
    );
  }

  const value = (key: string) => view.fields.find((field) => field.key === key)?.value;
  const flag = (key: string) => value(key) === true;
  const text = (key: string) => (typeof value(key) === "string" ? (value(key) as string) : "");
  const app = info.app;
  const desktop = app.host === "desktop";
  const shortcut = text("app.quick_shortcut");
  const quiet = text("notifications.quiet_hours");
  const quietOn = quiet !== "";
  const toggle = (key: string, label: string, help: ReactNode, disabled = false) => (
    <div className="setting-row" key={key}>
      <label className="switch-row inline">
        <input
          type="checkbox"
          role="switch"
          checked={flag(key) && !disabled}
          disabled={disabled || busy}
          onChange={(event) => void save({ [key]: event.target.checked })}
        />
        <span className="switch-name">{label}</span>
      </label>
      {fieldErrors[key] && <p className="field-error">{fieldErrors[key]}</p>}
      {help && <p className="hint">{help}</p>}
    </div>
  );

  function onCaptureKey(event: KeyboardEvent<HTMLButtonElement>) {
    if (event.key === "Escape") {
      event.preventDefault();
      setCapturing(false);
      setCandidate(null);
      return;
    }
    event.preventDefault();
    const combo = shortcutFromEvent(event);
    if (combo) setCandidate(combo);
  }

  async function confirmShortcut() {
    if (candidate && (await save({ "app.quick_shortcut": candidate }))) {
      setCapturing(false);
      setCandidate(null);
    }
  }

  async function sendTest() {
    setTestNote(null);
    try {
      if (desktop) {
        await api.testNotification();
        setTestNote("시험 알림을 보냈습니다. 보이지 않으면 Windows 설정의 알림에서 Kairos가 꺼져 있는지 확인하세요.");
      } else if (permission === "granted") {
        showWebNotification(
          { task_id: "", title: "Kairos", kind: "notice", text: "알림이 이렇게 표시됩니다.", show: true },
          () => undefined,
        );
        setTestNote("시험 알림을 보냈습니다.");
      } else {
        setTestNote("먼저 브라우저 알림을 허용하세요.");
      }
    } catch (error) {
      if (error instanceof AuthError) onAuthError();
      else setTestNote(error instanceof Error ? error.message : String(error));
    }
  }

  return (
    <div className="settings-general settings-app">
      {!desktop && (
        <p className="banner warn" role="status">
          지금은 브라우저로 열었습니다. 트레이, 시작 프로그램 등록, 빠른 입력은 Kairos 앱(Kairos.exe)에서만 쓸 수 있습니다.
        </p>
      )}
      {saveError && Object.keys(fieldErrors).length === 0 && (
        <p className="banner bad" role="alert">
          {saveError}
        </p>
      )}

      <section className="setting-group" aria-labelledby="app-window">
        <h3 id="app-window">창과 시작</h3>
        {toggle(
          "app.close_to_tray",
          "닫을 때 트레이로",
          app.tray
            ? "창을 닫아도 Kairos는 트레이에서 계속 실행되고 업무도 이어집니다. 끄면 창을 닫을 때 종료합니다."
            : desktop
              ? "이 PC에서는 트레이 아이콘을 만들지 못해 창을 닫으면 종료합니다."
              : "앱에서만 쓸 수 있습니다.",
          !app.tray,
        )}
        {toggle(
          "app.autostart",
          "Windows를 시작할 때 자동으로 시작",
          app.autostart
            ? "로그인하면 창 없이 트레이에서 시작합니다."
            : desktop
              ? "이 PC에서는 쓸 수 없습니다 (Windows에서만 지원)."
              : "앱에서만 쓸 수 있습니다.",
          !app.autostart,
        )}
        {app.autostart && app.autostart_error && <p className="field-error">{app.autostart_error}</p>}
        {app.autostart && flag("app.autostart") && !app.autostart_active && !app.autostart_error && (
          <p className="hint">저장했지만 아직 등록되지 않았습니다. 앱을 다시 시작해 보세요.</p>
        )}
        {desktop && (
          <div className="setting-row">
            <div className="setting-head">
              <span className="setting-label">Kairos 종료</span>
            </div>
            <button
              type="button"
              className="secondary"
              onClick={() => {
                if (window.confirm("Kairos를 종료할까요? 진행 중인 업무는 멈추고, 다시 시작한 뒤 이어서 진행할 수 있습니다.")) {
                  api.quitApp().catch(() => undefined);
                }
              }}
            >
              지금 종료
            </button>
          </div>
        )}
      </section>

      <section className="setting-group" aria-labelledby="app-quick">
        <h3 id="app-quick">빠른 입력</h3>
        <div className="setting-row">
          <div className="setting-head">
            <span className="setting-label" id="shortcut-label">
              단축키
            </span>
          </div>
          {app.quick_entry ? (
            <>
              <div className="setting-control shortcut-control">
                <button
                  type="button"
                  className={`shortcut-field ${capturing ? "capturing" : ""} ${capturing && candidate ? "has-candidate" : ""}`}
                  aria-labelledby="shortcut-label"
                  onClick={() => setCapturing(true)}
                  onKeyDown={capturing ? onCaptureKey : undefined}
                  onBlur={() => {
                    setCapturing(false);
                    setCandidate(null);
                  }}
                  disabled={busy}
                >
                  {capturing ? (candidate ?? "누를 키 조합을 입력하세요 (Esc로 취소)") : shortcut || "꺼짐"}
                </button>
                {capturing && candidate && (
                  <button type="button" className="primary" onMouseDown={(event) => event.preventDefault()} onClick={() => void confirmShortcut()}>
                    {candidate} 사용
                  </button>
                )}
                {!capturing && shortcut !== "" && (
                  <button type="button" className="secondary" onClick={() => void save({ "app.quick_shortcut": "" })} disabled={busy}>
                    끄기
                  </button>
                )}
                {!capturing && shortcut !== "Ctrl+Alt+Space" && (
                  <button type="button" className="link" onClick={() => void save({ "app.quick_shortcut": null })} disabled={busy}>
                    기본값으로 (Ctrl+Alt+Space)
                  </button>
                )}
              </div>
              {fieldErrors["app.quick_shortcut"] && <p className="field-error">{fieldErrors["app.quick_shortcut"]}</p>}
              {shortcut === "" ? (
                <p className="hint">단축키가 꺼져 있습니다.</p>
              ) : app.shortcut_error ? (
                <p className="field-error">{app.shortcut_error}</p>
              ) : app.shortcut_active ? (
                <p className="hint good-text">등록됨. 어디서든 누르면 작은 입력 창이 열립니다.</p>
              ) : (
                <p className="hint">아직 등록되지 않았습니다.</p>
              )}
              <p className="hint">Ctrl, Alt, Shift, Win 중 하나 이상과 키 하나를 조합합니다. Ctrl+Alt+Esc는 화면 조작 중단용이라 쓸 수 없습니다.</p>
            </>
          ) : (
            <p className="hint">빠른 입력 창은 Kairos 앱에서만 쓸 수 있습니다.</p>
          )}
        </div>
      </section>

      <section className="setting-group" aria-labelledby="app-voice">
        <h3 id="app-voice">음성 입력</h3>
        {toggle(
          "voice.enabled",
          "입력창에 마이크 버튼 표시",
          desktop
            ? info.voice.windows
              ? "마이크 버튼이나 Ctrl+Shift+M을 누르면 Windows 음성 입력(Win+H)이 열려 말한 내용이 입력창에 적힙니다. 보내기는 직접 Enter로 합니다."
              : "이 PC에서는 Windows 음성 입력을 열 수 없습니다."
            : "이 브라우저의 음성 인식을 씁니다. 지원하지 않는 브라우저에서는 버튼이 보이지 않습니다.",
        )}
        <div className="setting-row">
          <div className="setting-head">
            <label className="setting-label" htmlFor="voice-language">
              인식 언어
            </label>
          </div>
          <div className="setting-control">
            <select
              id="voice-language"
              value={text("voice.language") || "auto"}
              disabled={busy || !flag("voice.enabled") || desktop}
              onChange={(event) => void save({ "voice.language": event.target.value })}
            >
              <option value="auto">자동 (시스템 언어)</option>
              <option value="ko-KR">한국어</option>
              <option value="en-US">English</option>
            </select>
          </div>
          {fieldErrors["voice.language"] && <p className="field-error">{fieldErrors["voice.language"]}</p>}
          <p className="hint">
            {desktop
              ? "앱에서는 Windows 음성 입력이 Windows의 입력 언어로 듣습니다. 언어는 음성 입력 창이나 작업 표시줄의 언어 전환으로 바꾸세요."
              : "브라우저 음성 인식에만 적용됩니다."}
          </p>
        </div>
        <p className="hint">
          Kairos는 소리를 녹음하거나 저장하지 않습니다. Windows 음성 입력은 Windows 설정에 따라 Microsoft의 온라인 음성 서비스를 쓸 수 있고, 브라우저 음성 인식은 보통 브라우저 제공사로 소리를
          보냅니다.
        </p>
      </section>

      <section className="setting-group" aria-labelledby="app-notify">
        <h3 id="app-notify">알림</h3>
        {toggle(
          "notifications.enabled",
          "알림 사용",
          desktop
            ? app.native_notifications
              ? "Windows 알림으로 알려 줍니다. 지금 그 대화를 보고 있으면 알리지 않습니다."
              : "이 PC에서는 앱 알림을 쓸 수 없습니다."
            : "브라우저 알림으로 알려 줍니다. 이 탭에서 그 대화를 보고 있으면 알리지 않습니다.",
          desktop && !app.native_notifications,
        )}
        {flag("notifications.enabled") && (
          <>
            <div className="setting-row">
              <div className="setting-head">
                <span className="setting-label">알릴 일</span>
              </div>
              <div className="check-list" role="group" aria-label="알릴 일">
                {KIND_SWITCHES.map((entry) => (
                  <label key={entry.key} className="check-row" title={entry.help || undefined}>
                    <input
                      type="checkbox"
                      checked={flag(entry.key)}
                      disabled={busy}
                      onChange={(event) => void save({ [entry.key]: event.target.checked })}
                    />
                    {entry.label}
                  </label>
                ))}
              </div>
            </div>
            <div className="setting-row">
              <label className="switch-row inline">
                <input
                  type="checkbox"
                  role="switch"
                  checked={quietOn}
                  disabled={busy}
                  onChange={(event) =>
                    void save({ "notifications.quiet_hours": event.target.checked ? `${hours.start}-${hours.end}` : null })
                  }
                />
                <span className="switch-name">방해 금지 시간</span>
              </label>
              <p className="hint">이 시간에는 승인·질문을 뺀 알림을 보내지 않습니다. 자정을 넘겨도 됩니다.</p>
              {quietOn && (
                <div className="quiet-hours">
                  <input
                    type="time"
                    aria-label="시작"
                    value={hours.start}
                    disabled={busy}
                    onChange={(event) => setHours((current) => ({ ...current, start: event.target.value }))}
                    onBlur={() => hours.start !== splitHours(quiet)?.start && void save({ "notifications.quiet_hours": `${hours.start}-${hours.end}` })}
                  />
                  <span>부터</span>
                  <input
                    type="time"
                    aria-label="끝"
                    value={hours.end}
                    disabled={busy}
                    onChange={(event) => setHours((current) => ({ ...current, end: event.target.value }))}
                    onBlur={() => hours.end !== splitHours(quiet)?.end && void save({ "notifications.quiet_hours": `${hours.start}-${hours.end}` })}
                  />
                  <span>까지</span>
                </div>
              )}
              {fieldErrors["notifications.quiet_hours"] && <p className="field-error">{fieldErrors["notifications.quiet_hours"]}</p>}
              {quietOn && (
                <label className="check-row quiet-asks">
                  <input
                    type="checkbox"
                    checked={flag("notifications.quiet_allow_asks")}
                    disabled={busy}
                    onChange={(event) => void save({ "notifications.quiet_allow_asks": event.target.checked })}
                  />
                  방해 금지 시간에도 승인·질문은 알리기
                </label>
              )}
            </div>
          </>
        )}
        {!desktop && (
          <div className="setting-row">
            <div className="setting-head">
              <span className="setting-label">브라우저 알림 권한</span>
            </div>
            {permission === "unsupported" ? (
              <p className="hint">이 브라우저는 알림을 지원하지 않습니다.</p>
            ) : permission === "granted" ? (
              <p className="hint good-text">허용됨. 이 탭이 열려 있는 동안 알려 줍니다.</p>
            ) : permission === "denied" ? (
              <p className="field-error">브라우저에서 차단되어 있습니다. 주소 표시줄의 사이트 설정에서 알림을 허용하세요.</p>
            ) : (
              <button
                type="button"
                className="secondary"
                onClick={() => void askWebPermission().then((next) => setPermission(next))}
              >
                브라우저 알림 허용
              </button>
            )}
          </div>
        )}
        {(desktop ? app.native_notifications : permission === "granted") && (
          <div className="setting-row">
            <button type="button" className="secondary" onClick={() => void sendTest()}>
              시험 알림 보내기
            </button>
            {testNote && <p className="hint">{testNote}</p>}
            {desktop && (
              <p className="hint">
                알림을 누르면 그 대화가 열립니다. 알림이 화면에 떠 있는 동안에만 동작하고, 알림 센터로 넘어간 뒤에는 누르면 Kairos 창이 열리거나
                아무 일도 없을 수 있습니다.
              </p>
            )}
          </div>
        )}
      </section>
    </div>
  );
}
