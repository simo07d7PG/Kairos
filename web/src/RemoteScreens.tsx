// What a paired phone sees besides the conversations: the pairing page (before it is paired),
// the "이 기기" sheet, and the banner that says a task is waiting for an answer.

import { useEffect, useRef, useState, type FormEvent } from "react";
import { ApiError, api, forgetDevice, pairDevice, remoteName } from "./api";
import { Icon } from "./icons";
import type { TaskSummary } from "./types";

/** The code from the QR link (`#pair=12345678`), taken out of the address bar. */
function codeFromLink(): string {
  const found = /(?:^#|&)pair=(\d{4,12})/.exec(window.location.hash)?.[1] ?? "";
  if (found) history.replaceState(null, "", window.location.pathname + window.location.search);
  return found;
}

function formatCode(digits: string): string {
  const only = digits.replace(/\D/g, "").slice(0, 8);
  return only.length > 4 ? `${only.slice(0, 4)} ${only.slice(4)}` : only;
}

/** Shown on the remote listener until this browser is paired with the PC. */
export function PairingPage({ onPaired }: { onPaired: () => void }) {
  const [code, setCode] = useState(() => formatCode(codeFromLink()));
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const plain = window.location.protocol === "http:" && !["localhost", "127.0.0.1", "[::1]"].includes(window.location.hostname);
  const codeInput = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!code) codeInput.current?.focus();
  }, [code]);

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy || code.replace(/\D/g, "").length < 8) return;
    setBusy(true);
    setError(null);
    try {
      await pairDevice(code, name.trim());
      onPaired();
    } catch (failure) {
      setError(failure instanceof ApiError || failure instanceof Error ? failure.message : String(failure));
    } finally {
      setBusy(false);
    }
  }

  return (
    <main className="gate pair-page">
      <h1>
        <span className="mark" aria-hidden="true" /> Kairos
      </h1>
      <p>이 휴대폰을 PC의 Kairos에 연결합니다. PC의 <strong>설정 &gt; 원격 접속</strong>에 보이는 코드를 입력하세요. QR 코드로 열었다면 코드가 이미 들어 있습니다.</p>
      <form className="pair-form" onSubmit={submit}>
        <label htmlFor="pair-code">등록 코드 (숫자 8자리)</label>
        <input
          id="pair-code"
          ref={codeInput}
          className="pair-code"
          inputMode="numeric"
          autoComplete="one-time-code"
          pattern="[0-9 ]*"
          maxLength={9}
          value={code}
          onChange={(event) => setCode(formatCode(event.target.value))}
          placeholder="0000 0000"
          aria-describedby={error ? "pair-error" : undefined}
        />
        <label htmlFor="pair-name">이 기기의 이름 (나중에 PC에서 바꿀 수 있어요)</label>
        <input
          id="pair-name"
          value={name}
          maxLength={40}
          autoComplete="off"
          onChange={(event) => setName(event.target.value)}
          placeholder="예: 내 휴대폰"
        />
        {error && (
          <p id="pair-error" className="banner bad" role="alert">
            {error}
          </p>
        )}
        <button type="submit" className="primary pair-submit" disabled={busy || code.replace(/\D/g, "").length < 8}>
          {busy ? "연결하는 중…" : "연결"}
        </button>
      </form>
      {plain && (
        <p className="banner warn">
          이 연결은 암호화되지 않았습니다. VPN이나 터널 안에서만 쓰고, 공용 와이파이에서는 연결하지 마세요.
        </p>
      )}
      <p className="hint">
        브라우저가 &lsquo;안전하지 않음&rsquo; 경고를 보였다면 정상일 수 있습니다. PC의 Kairos가 스스로 만든 인증서이기 때문입니다. PC 화면의 지문과 인증서의 SHA-256 지문이 같을 때만 계속하세요.
      </p>
    </main>
  );
}

/** "이 기기": who this phone is to the PC, what it may do, and signing out. */
export function DeviceSheet({ onClose, onSignedOut }: { onClose: () => void; onSignedOut: () => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const dialog = useRef<HTMLDivElement>(null);

  useEffect(() => dialog.current?.focus(), []);

  async function signOut() {
    if (!window.confirm("이 휴대폰의 연결을 끊을까요? 다시 쓰려면 PC에서 새 코드를 만들어야 합니다.")) return;
    setBusy(true);
    setError(null);
    try {
      await api.signOut();
      forgetDevice();
      onSignedOut();
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
      setBusy(false);
    }
  }

  return (
    <div className="overlay sheet-overlay" onClick={(event) => event.target === event.currentTarget && onClose()}>
      <div className="sheet" role="dialog" aria-modal="true" aria-labelledby="device-title" ref={dialog} tabIndex={-1}>
        <header className="sheet-head">
          <h2 id="device-title">이 기기</h2>
          <button type="button" className="icon-button" onClick={onClose} aria-label="닫기">
            <Icon name="x" />
          </button>
        </header>
        <p className="device-name">
          <Icon name="phone" size={18} /> <strong>{remoteName() || "이름 없음"}</strong>
        </p>
        <p className="hint">PC에서 이 기기를 해제하기 전까지 연결이 유지됩니다. 이름은 PC의 설정 &gt; 원격 접속에서 바꿀 수 있습니다.</p>
        <h3>이 기기에서 할 수 있는 일</h3>
        <ul className="can-list">
          <li>대화 보기와 검색, 결과 파일 미리 보기</li>
          <li>업무 맡기기(파일 첨부 포함)와 추가 지시</li>
          <li>승인 허용·거절(이번 한 번만)과 질문 답하기</li>
          <li>업무 중단, 할 일 카드에 답하기·치우기</li>
        </ul>
        <h3>PC에서만 할 수 있는 일</h3>
        <ul className="can-list off">
          <li>설정, API 키, 연결, 승인 규칙, 기억과 스킬 고치기</li>
          <li>예약·감시, 작업 폴더 고르기, PC에서 파일 열기</li>
        </ul>
        {error && (
          <p className="banner bad" role="alert">
            {error}
          </p>
        )}
        <button type="button" className="danger sheet-signout" disabled={busy} onClick={() => void signOut()}>
          이 기기 로그아웃
        </button>
      </div>
    </div>
  );
}

/** A task needs the user's answer: a bar that says so, whatever the page is showing. */
export function AttentionBanner({
  tasks,
  selected,
  onOpen,
}: {
  tasks: TaskSummary[];
  selected: string | null;
  onOpen: (id: string) => void;
}) {
  const waiting = tasks.filter((task) => task.status === "waiting_approval" || task.status === "waiting_answer");
  // The conversation being read already shows its card.
  const elsewhere = waiting.filter((task) => task.id !== selected);
  if (elsewhere.length === 0) return null;
  const first = elsewhere[0] as TaskSummary;
  const approvals = elsewhere.filter((task) => task.status === "waiting_approval").length;
  const questions = elsewhere.length - approvals;
  const parts = [approvals > 0 ? `승인 ${approvals}건` : "", questions > 0 ? `질문 ${questions}건` : ""].filter(Boolean);
  return (
    <div className="attention-banner" role="status" aria-live="polite">
      <span className="attention-dot" aria-hidden="true" />
      <span className="attention-text">
        <strong>{parts.join(" · ")}</strong> 대기 중
      </span>
      <button type="button" className="primary compact" onClick={() => onOpen(first.id)}>
        열기
      </button>
    </div>
  );
}
