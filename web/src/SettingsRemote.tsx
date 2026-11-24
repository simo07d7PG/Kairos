// 원격 접속: turn on the listener for paired phones, pair a phone with a QR code and a
// one-time code, see and revoke devices, and read what they did.

import { useCallback, useEffect, useRef, useState } from "react";
import { ApiError, AuthError, api } from "./api";
import { formatDateTime } from "./format";
import { Icon } from "./icons";
import type { AuditEntry, DeviceView, RemoteView } from "./types";

const ACTION_LABEL: Record<string, string> = {
  pair: "기기 등록",
  task_start: "업무 시작",
  message: "메시지 전송",
  cancel_message: "대기 메시지 취소",
  stop: "업무 중단",
  resume: "업무 이어하기",
  approve: "승인 허용",
  deny: "승인 거절",
  answer: "질문에 답함",
  upload: "파일 올림",
  backlog_dismiss: "할 일 정리",
  backlog_answer: "할 일 질문에 답함",
  sign_out: "로그아웃",
};

const TLS_HELP: Record<string, string> = {
  self_signed:
    "Kairos가 인증서를 스스로 만듭니다. 휴대폰 브라우저가 처음 한 번 경고를 보이는데, 아래 지문과 같은지 확인하고 계속하면 됩니다. 키는 이 PC를 떠나지 않습니다.",
  files: "이미 가진 인증서와 개인 키 파일(PEM)을 씁니다. 공인 인증서나 직접 발급한 인증서에 맞습니다.",
  off: "암호화하지 않습니다. 이미 암호화된 VPN이나 터널 안에서만 쓰세요. 같은 와이파이에서 암호화 없이 열면 그 네트워크의 누구나 대화와 승인 내용을 볼 수 있습니다.",
};

function message(failure: unknown): string {
  return failure instanceof ApiError || failure instanceof Error ? failure.message : String(failure);
}

function relative(time: string | null | undefined): string {
  if (!time) return "아직 없음";
  const then = new Date(time).getTime();
  if (Number.isNaN(then)) return time;
  const seconds = Math.max(0, Math.round((Date.now() - then) / 1000));
  if (seconds < 90) return "방금";
  if (seconds < 3600) return `${Math.round(seconds / 60)}분 전`;
  if (seconds < 86400) return `${Math.round(seconds / 3600)}시간 전`;
  return formatDateTime(time);
}

function digitsWithGap(code: string): string {
  return code.length === 8 ? `${code.slice(0, 4)} ${code.slice(4)}` : code;
}

export function SettingsRemote({ onAuthError }: { onAuthError: () => void }) {
  const [view, setView] = useState<RemoteView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [fields, setFields] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState(false);
  const [host, setHost] = useState("");
  const [customHost, setCustomHost] = useState("");
  const [bind, setBind] = useState("");
  const [tls, setTls] = useState("self_signed");
  const [certFile, setCertFile] = useState("");
  const [keyFile, setKeyFile] = useState("");
  const [hosts, setHosts] = useState("");
  const [renaming, setRenaming] = useState<string | null>(null);
  const [left, setLeft] = useState<number | null>(null);
  const [pairedNote, setPairedNote] = useState<string | null>(null);
  const edited = useRef(false);
  const knownDevices = useRef<number | null>(null);

  const adopt = useCallback((next: RemoteView, keepForm = false) => {
    setView(next);
    if (!keepForm) {
      setBind(next.bind);
      setTls(next.tls);
      setCertFile(next.cert_file);
      setKeyFile(next.key_file);
      setHosts(next.hosts.join("\n"));
      edited.current = false;
    }
    setLeft(next.pairing ? next.pairing.expires_in_secs : null);
    // A new device appeared while a code was showing: say so.
    if (knownDevices.current !== null && next.devices.length > knownDevices.current && !next.pairing) {
      const newest = next.devices[next.devices.length - 1];
      setPairedNote(newest ? `${newest.name}이(가) 연결되었습니다.` : null);
    }
    knownDevices.current = next.devices.length;
  }, []);

  const fail = useCallback(
    (failure: unknown) => {
      if (failure instanceof AuthError) onAuthError();
      else setError(message(failure));
    },
    [onAuthError],
  );

  const load = useCallback(async () => {
    try {
      adopt(await api.remoteView(), edited.current);
    } catch (failure) {
      fail(failure);
    }
  }, [adopt, fail]);

  useEffect(() => {
    void load();
    const timer = setInterval(() => void load(), 2500);
    return () => clearInterval(timer);
  }, [load]);

  // The code's countdown runs on its own between refreshes.
  useEffect(() => {
    if (left === null) return;
    const timer = setInterval(() => setLeft((current) => (current === null ? null : Math.max(0, current - 1))), 1000);
    return () => clearInterval(timer);
  }, [left === null]);

  async function run(work: () => Promise<RemoteView | void>, keepForm = false) {
    setBusy(true);
    setError(null);
    setFields({});
    try {
      const next = await work();
      if (next) adopt(next, keepForm);
      else await load();
    } catch (failure) {
      if (failure instanceof ApiError && Object.keys(failure.fields).length > 0) setFields(failure.fields);
      fail(failure);
    } finally {
      setBusy(false);
    }
  }

  if (!view) {
    return <p className="hint">{error ?? "불러오는 중…"}</p>;
  }

  const listening = view.listening !== null;
  const hostChoices = view.addresses;
  const chosenHost = customHost.trim() || host || hostChoices[0]?.host || "";

  function saveSettings() {
    void run(
      () =>
        api.saveRemote({
          bind,
          tls,
          cert_file: certFile,
          key_file: keyFile,
          hosts: hosts.split(/[\s,]+/).filter(Boolean),
        }),
    );
  }

  return (
    <div className="settings-general settings-remote">
      <section className="setting-group" aria-label="원격 접속">
        <h3>원격 접속</h3>
        <p className="hint">
          같은 와이파이의 휴대폰에서 이 PC의 Kairos를 열어 업무를 맡기고, 진행을 보고, 승인과 질문에 답하고, 중단할 수 있습니다. 기본은 <strong>꺼짐</strong>이며, 꺼져 있으면 이 PC의 로컬 주소 밖에서는 아무것도 열려 있지 않습니다.
        </p>
        {error && (
          <p className="banner bad" role="alert">
            {error}
          </p>
        )}
        {!view.can_edit && <p className="banner warn">이 실행 방식에서는 설정 파일을 쓸 수 없어 켜고 끌 수 없습니다.</p>}
        <div className="setting-row">
          <label className="switch-row inline">
            <input
              type="checkbox"
              role="switch"
              checked={view.enabled}
              disabled={busy || !view.can_edit}
              onChange={(event) => void run(() => api.saveRemote({ enabled: event.target.checked }), true)}
            />
            <span className="switch-name">휴대폰에서 접속 허용</span>
          </label>
          <p className="hint">
            {listening ? (
              <>
                <span className="chip good">켜짐</span> <code>{view.listening}</code>에서 {view.tls === "off" ? "암호화 없이(HTTP)" : "HTTPS로"} 기다리는 중입니다.
              </>
            ) : view.enabled ? (
              <span className="chip bad">시작하지 못함</span>
            ) : (
              <span className="chip">꺼짐</span>
            )}
          </p>
          {view.error && (
            <p className="banner bad" role="alert">
              {view.error}
            </p>
          )}
          {!view.enabled && (
            <p className="hint">
              처음 켜면 Windows 방화벽이 &lsquo;Kairos의 네트워크 접근을 허용할까요?&rsquo;라고 물을 수 있습니다. 집·사무실 같은 <strong>개인 네트워크</strong>만 허용하세요. 공용 네트워크는 허용하지 마세요.
            </p>
          )}
        </div>
      </section>

      {listening && (
        <section className="setting-group" aria-label="기기 등록">
          <h3>휴대폰 연결하기</h3>
          {view.pairing ? (
            <div className="pairing-card">
              <div className="pairing-qr">
                <img
                  alt="휴대폰으로 스캔하는 연결 QR 코드"
                  src={`data:image/svg+xml;charset=utf-8,${encodeURIComponent(view.pairing.qr_svg)}`}
                  width={224}
                  height={224}
                />
              </div>
              <div className="pairing-info">
                <p className="pairing-step">1. 휴대폰 카메라로 QR 코드를 스캔하거나, 휴대폰 브라우저에서 아래 주소를 엽니다.</p>
                <p className="pairing-url">
                  <code>{view.pairing.url.split("#")[0]}</code>
                </p>
                <p className="pairing-step">2. 브라우저 경고가 나오면 아래 &lsquo;인증서 지문&rsquo;과 같은지 확인한 뒤 계속합니다.</p>
                <p className="pairing-step">3. QR 코드를 쓰지 않았다면 이 코드를 입력합니다.</p>
                <p className="pairing-code" aria-label={`등록 코드 ${view.pairing.code.split("").join(" ")}`}>
                  {digitsWithGap(view.pairing.code)}
                </p>
                <p className="hint">
                  {left !== null && left > 0 ? `${Math.floor(left / 60)}분 ${String(left % 60).padStart(2, "0")}초 뒤에 만료됩니다.` : "만료되었습니다. 새 코드를 만드세요."} 한 번 쓰면 사라집니다.
                </p>
                <div className="button-row">
                  <button type="button" className="secondary compact" disabled={busy} onClick={() => void run(async () => void (await api.startPairing(chosenHost || null)))}>
                    새 코드
                  </button>
                  <button type="button" className="secondary compact" disabled={busy} onClick={() => void run(() => api.cancelPairing())}>
                    취소
                  </button>
                </div>
              </div>
            </div>
          ) : (
            <>
              {pairedNote && (
                <p className="banner good" role="status">
                  {pairedNote}
                </p>
              )}
              <div className="setting-row">
                <label className="setting-label" htmlFor="pair-host">
                  휴대폰이 열 주소
                </label>
                {hostChoices.length > 0 && (
                  <select id="pair-host" className="setting-control" value={host || hostChoices[0]?.host} onChange={(event) => setHost(event.target.value)}>
                    {hostChoices.map((choice) => (
                      <option key={choice.host} value={choice.host}>
                        {choice.base}
                        {choice.kind === "name" ? " (이름)" : ""}
                      </option>
                    ))}
                  </select>
                )}
                <input
                  className="setting-control"
                  value={customHost}
                  spellCheck={false}
                  onChange={(event) => setCustomHost(event.target.value)}
                  placeholder={hostChoices.length > 0 ? "목록에 없으면 직접 입력 (IP 주소나 이름)" : "이 PC의 주소를 직접 입력 (예: 192.168.0.5)"}
                  aria-label="직접 입력한 주소"
                />
              </div>
              <div className="button-row">
                <button
                  type="button"
                  className="primary compact-button"
                  disabled={busy || (hostChoices.length === 0 && !customHost.trim())}
                  onClick={() => {
                    setPairedNote(null);
                    void run(async () => void (await api.startPairing(chosenHost || null)));
                  }}
                >
                  <Icon name="phone" size={15} /> 기기 등록 코드 만들기
                </button>
                <span className="hint">코드는 5분 동안만 쓸 수 있고, 한 번 쓰면 사라집니다.</span>
              </div>
            </>
          )}
        </section>
      )}

      {view.fingerprint && (
        <section className="setting-group" aria-label="인증서 지문">
          <h3>인증서 지문</h3>
          <p className="fingerprint" aria-label="인증서 SHA-256 지문">
            <code>{view.fingerprint}</code>
          </p>
          <p className="hint">
            휴대폰 브라우저가 &lsquo;안전하지 않음&rsquo;이나 &lsquo;연결이 비공개가 아님&rsquo; 경고를 보이면, 인증서 상세에서 SHA-256 지문을 열어 위 값과 비교하세요. 같으면 이 PC의 Kairos가 맞으니 &lsquo;고급&rsquo;에서 계속하면 됩니다. 다르면 계속하지 말고 이 네트워크를 의심하세요.
          </p>
          {view.tls === "self_signed" && (
            <div className="button-row">
              <button
                type="button"
                className="secondary compact"
                disabled={busy}
                onClick={() => {
                  if (window.confirm("인증서를 새로 만들까요? 이미 연결한 휴대폰은 계속 쓸 수 있지만, 브라우저 경고를 한 번 더 확인해야 할 수 있습니다.")) void run(() => api.rotateCertificate());
                }}
              >
                인증서 새로 만들기
              </button>
            </div>
          )}
        </section>
      )}

      <section className="setting-group" aria-label="연결된 기기">
        <h3>
          연결된 기기 <span className="count-pill">{view.devices.length}</span>
        </h3>
        {view.devices.length === 0 ? (
          <p className="hint">연결된 기기가 없습니다.</p>
        ) : (
          <ul className="device-list">
            {view.devices.map((device) => (
              <DeviceRow
                key={device.id}
                device={device}
                renaming={renaming === device.id}
                busy={busy}
                onRename={() => setRenaming(device.id)}
                onCancelRename={() => setRenaming(null)}
                onSave={async (name) => {
                  setRenaming(null);
                  await run(async () => void (await api.renameDevice(device.id, name)));
                }}
                onRevoke={() => {
                  if (window.confirm(`'${device.name}'의 연결을 해제할까요? 열려 있는 화면은 바로 끊기고, 다시 쓰려면 새 코드가 필요합니다.`)) void run(() => api.revokeDevice(device.id));
                }}
              />
            ))}
          </ul>
        )}
        {view.devices.length > 1 && (
          <div className="button-row">
            <button
              type="button"
              className="danger compact"
              disabled={busy}
              onClick={() => {
                if (window.confirm("연결된 모든 기기를 해제할까요?")) void run(() => api.revokeAllDevices());
              }}
            >
              모두 해제
            </button>
          </div>
        )}
        <p className="hint">
          연결한 휴대폰으로는 대화 보기, 업무 맡기기, 승인(이번 한 번만)과 질문 답하기, 중단을 할 수 있습니다. 설정, API 키, 연결, 승인 규칙, 예약, 파일 열기는 이 PC에서만 됩니다. 잠금을 풀어 둔 연결된 휴대폰을 가진 사람은 그 휴대폰으로 승인할 수 있으니, 휴대폰에 화면 잠금을 쓰고 잃어버리면 여기서 바로 해제하세요.
        </p>
      </section>

      <section className="setting-group" aria-label="연결 방식">
        <h3>연결 방식</h3>
        <div className="setting-row">
          <label className="setting-label" htmlFor="remote-bind">
            주소와 포트
          </label>
          <input
            id="remote-bind"
            className="setting-control"
            value={bind}
            spellCheck={false}
            onChange={(event) => {
              edited.current = true;
              setBind(event.target.value);
            }}
          />
          {fields["remote.bind"] && <p className="field-error">{fields["remote.bind"]}</p>}
          <p className="hint">
            <code>0.0.0.0:7879</code>는 이 PC의 모든 네트워크에서 받습니다. VPN 주소 하나만 쓰려면 그 주소를 적으세요(예: <code>100.64.0.5:7879</code>). 이 PC 자신의 주소(<code>127.0.0.1:7878</code>)와는 포트가 달라야 합니다.
          </p>
        </div>
        <div className="setting-row">
          <label className="setting-label" htmlFor="remote-tls">
            암호화
          </label>
          <select
            id="remote-tls"
            className="setting-control"
            value={tls}
            onChange={(event) => {
              edited.current = true;
              setTls(event.target.value);
            }}
          >
            <option value="self_signed">HTTPS · Kairos가 만든 인증서 (권장)</option>
            <option value="files">HTTPS · 내 인증서 파일</option>
            <option value="off">암호화 없음 (VPN·터널 전용)</option>
          </select>
          <p className={`hint ${tls === "off" ? "danger-text" : ""}`}>{TLS_HELP[tls]}</p>
        </div>
        {tls === "files" && (
          <>
            <div className="setting-row">
              <label className="setting-label" htmlFor="remote-cert">
                인증서 파일 (PEM)
              </label>
              <input
                id="remote-cert"
                className="setting-control"
                value={certFile}
                spellCheck={false}
                onChange={(event) => {
                  edited.current = true;
                  setCertFile(event.target.value);
                }}
              />
              {fields["remote.cert_file"] && <p className="field-error">{fields["remote.cert_file"]}</p>}
            </div>
            <div className="setting-row">
              <label className="setting-label" htmlFor="remote-key">
                개인 키 파일 (PEM)
              </label>
              <input
                id="remote-key"
                className="setting-control"
                value={keyFile}
                spellCheck={false}
                onChange={(event) => {
                  edited.current = true;
                  setKeyFile(event.target.value);
                }}
              />
            </div>
          </>
        )}
        <div className="setting-row">
          <label className="setting-label" htmlFor="remote-hosts">
            허용할 이름 (선택)
          </label>
          <textarea
            id="remote-hosts"
            className="setting-control"
            rows={2}
            value={hosts}
            placeholder={"예: pc.my-vpn.example"}
            onChange={(event) => {
              edited.current = true;
              setHosts(event.target.value);
            }}
          />
          {fields["remote.hosts"] && <p className="field-error">{fields["remote.hosts"]}</p>}
          <p className="hint">
            IP 주소와 이 PC의 이름은 늘 허용됩니다. VPN이나 터널의 도메인 이름으로 접속하려면 여기에 적으세요. 다른 이름으로 온 요청은 거절합니다.
          </p>
        </div>
        <div className="button-row">
          <button type="button" className="primary compact-button" disabled={busy || !view.can_edit} onClick={saveSettings}>
            적용
          </button>
          <span className="hint">저장하면 바로 적용됩니다. 다시 시작할 필요는 없습니다.</span>
        </div>
      </section>

      <section className="setting-group" aria-label="원격 접속 기록">
        <h3>원격 접속 기록</h3>
        {view.audit.length === 0 ? (
          <p className="hint">아직 기록이 없습니다. 휴대폰에서 한 일이 여기와 보안 설정의 기록에 남습니다.</p>
        ) : (
          <ul className="security-events audit-list">
            {view.audit.map((entry: AuditEntry, index: number) => (
              <li key={`${entry.time}-${index}`}>
                <span className="event-time">{formatDateTime(entry.time)}</span>
                <span className="event-what">
                  <strong>{entry.device}</strong> · {ACTION_LABEL[entry.action] ?? entry.action}
                  {entry.detail && <span className="hint"> · {entry.detail}</span>}
                </span>
              </li>
            ))}
          </ul>
        )}
      </section>
    </div>
  );
}

function DeviceRow({
  device,
  renaming,
  busy,
  onRename,
  onCancelRename,
  onSave,
  onRevoke,
}: {
  device: DeviceView;
  renaming: boolean;
  busy: boolean;
  onRename: () => void;
  onCancelRename: () => void;
  onSave: (name: string) => Promise<void>;
  onRevoke: () => void;
}) {
  const [name, setName] = useState(device.name);
  useEffect(() => setName(device.name), [device.name, renaming]);
  return (
    <li className="device-row">
      <Icon name="phone" size={18} />
      <div className="device-main">
        {renaming ? (
          <form
            className="device-rename"
            onSubmit={(event) => {
              event.preventDefault();
              if (name.trim()) void onSave(name.trim());
            }}
          >
            <input value={name} maxLength={40} autoFocus aria-label="기기 이름" onChange={(event) => setName(event.target.value)} />
            <button type="submit" className="primary compact" disabled={!name.trim()}>
              저장
            </button>
            <button type="button" className="secondary compact" onClick={onCancelRename}>
              취소
            </button>
          </form>
        ) : (
          <>
            <p className="device-title">{device.name}</p>
            <p className="hint">
              마지막 접속 {relative(device.last_seen)}
              {device.last_addr ? ` · ${device.last_addr}` : ""} · 등록 {formatDateTime(device.created)}
            </p>
          </>
        )}
      </div>
      {!renaming && (
        <div className="device-actions">
          <button type="button" className="secondary compact" disabled={busy} onClick={onRename}>
            이름 바꾸기
          </button>
          <button type="button" className="danger compact" disabled={busy} onClick={onRevoke}>
            해제
          </button>
        </div>
      )}
    </li>
  );
}
