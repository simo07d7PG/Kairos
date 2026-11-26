// 연결 › 먼저 연락하는 때: how Kairos decides what may interrupt (the message classes) and the
// quiet hours. Telegram, reach for when he is away, shows only when the config switches it on;
// its bot token is kept only in the PC's credential store and one private chat pairs with a code
// that holds ten minutes.

import { useCallback, useEffect, useState } from "react";
import { AuthError, api } from "./api";
import { Icon } from "./icons";
import { clock, dayLabel } from "./threadView";
import type { TelegramView } from "./types";

export function ReachSection({ onAuthError }: { onAuthError: () => void }) {
  const [view, setView] = useState<TelegramView | null>(null);
  const [token, setToken] = useState("");
  const [told, setTold] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [quiet, setQuiet] = useState<string | null>(null);
  const [quietDraft, setQuietDraft] = useState("");

  const fail = useCallback(
    (failure: unknown) => {
      if (failure instanceof AuthError) onAuthError();
      else setError(failure instanceof Error ? failure.message : String(failure));
    },
    [onAuthError],
  );

  const reload = useCallback(async () => {
    try {
      setView(await api.telegram());
    } catch (failure) {
      fail(failure);
    }
  }, [fail]);

  useEffect(() => {
    void reload();
    api
      .config()
      .then((config) => {
        const field = config.fields.find((item) => item.key === "notifications.quiet_hours");
        const value = typeof field?.value === "string" ? field.value : "";
        setQuiet(value);
        setQuietDraft(value);
      })
      .catch(() => setQuiet(null));
  }, [reload]);

  // While a code waits to be sent, look again until the chat is paired.
  const waiting = !!view?.pairing && !view.paired;
  useEffect(() => {
    if (!waiting) return;
    const timer = window.setInterval(() => void reload(), 2000);
    return () => window.clearInterval(timer);
  }, [waiting, reload]);

  async function act(action: () => Promise<TelegramView | void>, done?: string) {
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      const next = await action();
      if (next) setView(next);
      else await reload();
      if (done) setNotice(done);
    } catch (failure) {
      fail(failure);
    } finally {
      setBusy(false);
    }
  }

  async function saveQuiet() {
    setError(null);
    try {
      await api.saveConfig({ "notifications.quiet_hours": quietDraft.trim() });
      setQuiet(quietDraft.trim());
      setNotice(quietDraft.trim() ? "조용한 시간을 저장했어요." : "조용한 시간을 껐어요.");
    } catch (failure) {
      fail(failure);
    }
  }

  // With the switch off nothing about Telegram is shown and alerts are Windows only.
  const telegram = view?.enabled === true;

  return (
    <div className="conn-group k-telegram">
      {error && (
        <p className="banner bad" role="alert">
          {error}
        </p>
      )}
      {notice && <p className="banner good">{notice}</p>}
      {telegram && view && <TelegramBlock view={view} token={token} setToken={setToken} told={told} setTold={setTold} busy={busy} act={act} />}

      <div className="conn-head">
        <h4>먼저 연락하는 때</h4>
      </div>
      <p className="hint">
        {telegram
          ? "확인 카드와 약속한 시간에는 바로 알려요. 지켜보던 곳에 새 것이 생겼을 때는 하루 세 번까지만 알리고, 그 뒤와 답이 없는 같은 소식은 다음에 오실 때 모아서 말씀드려요. 조용한 시간에는 약속도 기다렸다가 끝나면 해요."
          : "PC 앞에 계실 때 확인 카드와 약속한 시간을 Windows 알림으로 바로 알려요. 지켜보던 곳에 새 것이 생겼을 때는 하루 세 번까지만 알려요. 자리를 비우셨을 때 생긴 일과 그 뒤의 같은 소식은 다음에 오실 때 모아서 말씀드려요. 조용한 시간에는 약속도 기다렸다가 끝나면 해요."}
      </p>
      {quiet !== null && (
        <form
          className="field"
          onSubmit={(event) => {
            event.preventDefault();
            void saveQuiet();
          }}
        >
          <span className="label">조용한 시간</span>
          <input value={quietDraft} onChange={(event) => setQuietDraft(event.target.value)} placeholder="예: 22:00-08:00 (비우면 없음)" inputMode="numeric" />
          <span>
            <button type="submit" className="secondary compact" disabled={quietDraft.trim() === quiet}>
              저장
            </button>
          </span>
        </form>
      )}
    </div>
  );
}

function TelegramBlock({
  view,
  token,
  setToken,
  told,
  setTold,
  busy,
  act,
}: {
  view: TelegramView;
  token: string;
  setToken: (value: string) => void;
  told: boolean;
  setTold: (value: boolean) => void;
  busy: boolean;
  act: (action: () => Promise<TelegramView | void>, done?: string) => Promise<void>;
}) {
  return (
    <>
      <div className="conn-head">
        <h4>텔레그램</h4>
        {view?.paired && !view.untrusted && <span className="chip good">연결됨</span>}
        {view?.untrusted && <span className="chip bad">멈춤</span>}
      </div>
      <p className="hint">
        자리에 계실 때는 Windows 알림으로, 자리를 비우셨을 때는 텔레그램으로 확인할 일과 약속을 보내요. 텔레그램에서 보내신 글은 저와의 대화에 그대로 들어가고, 확인 카드는 거기서 허용하거나
        거절할 수 있어요. 앞으로 묻지 않게 하는 허락은 텔레그램에서 줄 수 없어요.
      </p>
      {!view.supported ? (
        <p className="banner warn">이 PC에는 봇 토큰을 둘 자격 증명 저장소가 없어요. Windows의 Kairos 앱에서 연결해 주세요.</p>
      ) : view.untrusted ? (
        <p className="banner bad">텔레그램 연결 파일이 Kairos를 거치지 않고 바뀌어서 멈췄어요. 서랍 › 고급 › 보호에서 확인해 주세요.</p>
      ) : !view.token ? (
        <>
          <ol>
            <li>휴대폰 텔레그램에서 @BotFather를 열고 /newbot으로 봇을 만드세요.</li>
            <li>BotFather가 준 토큰(숫자:글자 모양)을 아래에 붙여 넣으세요. 토큰은 이 PC의 자격 증명 관리자에만 저장돼요.</li>
          </ol>
          <form
            className="field"
            onSubmit={(event) => {
              event.preventDefault();
              void act(() => api.saveTelegramToken(token), "토큰을 확인하고 저장했어요.").then(() => setToken(""));
            }}
          >
            <span className="label">봇 토큰</span>
            <input type="password" autoComplete="off" value={token} onChange={(event) => setToken(event.target.value)} placeholder="123456789:AA…" />
            <span>
              <button type="submit" className="primary compact" disabled={busy || token.trim() === ""}>
                확인하고 저장
              </button>
            </span>
          </form>
        </>
      ) : view.paired ? (
        <>
          <p>
            <Icon name="check" size={14} /> {view.paired.name || "내 대화"}와 연결돼 있어요{view.bot ? ` (@${view.bot})` : ""}.{" "}
            {view.away ? "지금은 자리를 비우신 것으로 보여서, 알릴 일이 생기면 텔레그램으로 보내요." : "지금은 PC 앞에 계셔서 텔레그램으로는 보내지 않아요."}
          </p>
          {view.error && <p className="banner warn">{view.error}</p>}
          {view.ignored > 0 && <p className="hint">다른 대화에서 온 메시지 {view.ignored}개는 받지 않고 무시했어요.</p>}
          <div className="conn-head">
            <button type="button" className="secondary compact" disabled={busy} onClick={() =>
                void act(async () => {
                  await api.telegramTestCard();
                }, "시험 카드를 보냈어요. 텔레그램에서 허용을 눌러 보세요.")
              }>
              시험 카드 보내기
            </button>
            <button type="button" className="secondary compact" disabled={busy} onClick={() => void act(() => api.unpairTelegram(), "대화 연결을 끊었어요.")}>
              대화 연결 끊기
            </button>
            <button type="button" className="secondary compact" disabled={busy} onClick={() => void act(() => api.forgetTelegram(), "토큰을 지웠어요.")}>
              토큰 지우기
            </button>
          </div>
        </>
      ) : view.pairing ? (
        <>
          <p>
            텔레그램에서 {view.bot ? `@${view.bot}` : "만든 봇"}에게 아래 코드를 보내 주세요. {dayLabel(Date.parse(view.pairing.expires_at))} {clock(Date.parse(view.pairing.expires_at))}까지 쓸 수 있어요.
          </p>
          <p>
            <span className="k-telegram-code num">{view.pairing.code}</span>
          </p>
          {view.pairing.link && (
            <p className="hint">
              또는 휴대폰에서{" "}
              <a href={view.pairing.link} target="_blank" rel="noreferrer">
                이 링크
              </a>
              를 열고 ‘시작’을 누르세요.
            </p>
          )}
          <p className="hint">본인의 1:1 대화에서 보낸 코드만 받아요. 다른 대화에서 온 것은 무시해요.</p>
        </>
      ) : (
        <>
          <p>
            봇 토큰은 저장돼 있어요{view.bot ? ` (@${view.bot})` : ""}. 이제 내 텔레그램 대화와 짝을 지어요.
          </p>
          {view.error && <p className="banner warn">{view.error}</p>}
          <label className="switch-row">
            <input type="checkbox" checked={told} onChange={(event) => setTold(event.target.checked)} />
            <span className="switch-text">
              <span className="switch-name">텔레그램으로 오가는 글은 이 PC를 떠나 텔레그램 서버를 거친다는 것을 알겠어요</span>
            </span>
          </label>
          <div className="conn-head">
            <button type="button" className="primary compact" disabled={busy || !told} onClick={() => void act(() => api.pairTelegram())}>
              연결 코드 받기
            </button>
            <button type="button" className="secondary compact" disabled={busy} onClick={() => void act(() => api.forgetTelegram(), "토큰을 지웠어요.")}>
              토큰 지우기
            </button>
          </div>
        </>
      )}
    </>
  );
}
