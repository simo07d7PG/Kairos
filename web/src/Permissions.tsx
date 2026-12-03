// 권한: what Kairos does without asking, and why. Moving, copying and putting files aside never
// ask and can be undone from a report; what leaves the computer asks on a card each time unless
// he gave a grant there ("이런 건 앞으로 묻지 말고"). Each grant is one narrow kind of act, with
// an expiry and a count of uses, and he can take it back here. Every change is kept.

import { useCallback, useEffect, useState } from "react";
import { useAddress } from "./address";
import { AuthError, api } from "./api";
import { formatDateTime } from "./format";
import { Icon } from "./icons";
import { LinesSkeleton } from "./Skeleton";
import type { GrantChange, GrantView, GrantsView, RuleSpec } from "./types";

/** What a grant lets Kairos do, as one sentence. */
export function grantSentence(rule: RuleSpec): string {
  switch (rule.kind) {
    case "mcp":
      return `연결된 서비스 ‘${rule.server}’의 ‘${rule.tool}’는 묻지 않고 해요.`;
    case "shell":
      return `‘${rule.words.join(" ")}’(으)로 시작하는 한 줄짜리 명령은 묻지 않고 실행해요.`;
    case "wsl_shell":
      return `WSL bash에서 ‘${rule.words.join(" ")}’(으)로 시작하는 한 줄짜리 명령은 묻지 않고 실행해요.`;
    default:
      return "이 일은 묻지 않고 해요.";
  }
}

const ACTION: Record<string, string> = {
  granted: "허락함",
  revoked: "거둠",
  expired: "기한이 지남",
  migrated: "예전 규칙에서 옮김",
  dropped: "예전 규칙을 옮기지 않음",
};

function Grant({ grant, onRevoke }: { grant: GrantView; onRevoke: () => void }) {
  const [asking, setAsking] = useState(false);
  return (
    <li className="k-grant">
      <p className="k-grant-what">
        <span className="k-kind-sub num">{grant.id}</span> {grantSentence(grant.rule)}
      </p>
      <p className="k-grant-meta">
        <span>{grant.expires_at ? `${formatDateTime(grant.expires_at)}까지` : "기한 없음 (예전 규칙에서 옮김)"}</span>
        <span>{grant.uses > 0 ? `${grant.uses}번 썼어요${grant.last_used_at ? ` · 마지막 ${formatDateTime(grant.last_used_at)}` : ""}` : "아직 쓰지 않았어요"}</span>
        {grant.decision !== null && <span>D-{grant.decision} 카드에서</span>}
      </p>
      <div className="k-acts">
        {asking ? (
          <>
            <span className="k-quiet">거두면 다음부터 다시 물어요.</span>
            <button type="button" className="k-btn is-small" onClick={() => setAsking(false)}>
              그대로 두기
            </button>
            <button type="button" className="k-btn is-small is-armed" onClick={onRevoke}>
              거두기
            </button>
          </>
        ) : (
          <button type="button" className="k-btn is-small" onClick={() => setAsking(true)}>
            <Icon name="x" size={14} />
            거두기
          </button>
        )}
      </div>
    </li>
  );
}

function History({ history }: { history: GrantChange[] }) {
  const [open, setOpen] = useState(false);
  if (history.length === 0) return null;
  return (
    <div className="k-grant-history">
      <button type="button" className="k-link" aria-expanded={open} onClick={() => setOpen((value) => !value)}>
        {open ? "바뀐 기록 접기" : `바뀐 기록 ${history.length}개 보기`}
      </button>
      {open && (
        <ul>
          {history.map((line, index) => (
            <li key={`${line.at}-${index}`}>
              <time className="num">{formatDateTime(line.at)}</time> {ACTION[line.action] ?? line.action}
              {line.id ? ` ${line.id}` : ""} · {grantSentence(line.rule)}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

export function Permissions({ onAuthError }: { onAuthError: () => void }) {
  const address = useAddress();
  const [view, setView] = useState<GrantsView | null>(null);
  const [error, setError] = useState<string | null>(null);

  const fail = useCallback(
    (err: unknown) => {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    },
    [onAuthError],
  );

  const reload = useCallback(async () => {
    try {
      setView(await api.grants());
    } catch (err) {
      setView((current) => current ?? { grants: [], history: [] });
      fail(err);
    }
  }, [fail]);

  useEffect(() => {
    void reload();
  }, [reload]);

  async function revoke(id: string) {
    setError(null);
    try {
      await api.revokeGrant(id);
      await reload();
    } catch (err) {
      fail(err);
    }
  }

  return (
    <section className="k-permissions">
      <h3>묻지 않고 하는 일</h3>
      <ul className="k-plain-list">
        <li>파일을 옮기고, 이름을 바꾸고, 복사하고, 폴더를 만들고, 글 파일을 고치는 일은 묻지 않고 해요. 결과 보고의 ‘되돌리기’로 원래대로 돌릴 수 있어요.</li>
        <li>지우는 대신 보관함에 넣어요. 30일 동안 설정의 보관함에서 되돌려 놓을 수 있고, 비우는 것은 {address}만 할 수 있어요.</li>
      </ul>
      <h3>늘 먼저 묻는 일</h3>
      <ul className="k-plain-list">
        <li>메일 보내기, 게시, 업로드처럼 컴퓨터 밖으로 나가는 일은 카드로 먼저 여쭤봐요. 카드에서 ‘이런 건 앞으로 묻지 말고’를 고르시면 아래에 허락이 생겨요.</li>
        <li>결제, 컴퓨터 설정 바꾸기, 영영 지우기는 허락해 두실 수 없어요. 매번 카드로 여쭤봐요.</li>
        <li>웹 페이지나 문서를 읽은 뒤에는 허락이 있어도 다시 여쭤봐요. 읽은 글에 다른 사람의 지시가 숨어 있을 수 있어서예요.</li>
      </ul>
      <h3>허락해 두신 것</h3>
      {error && (
        <p className="banner bad" role="alert">
          {error}
        </p>
      )}
      {view === null ? (
        <LinesSkeleton rows={2} />
      ) : view.grants.length === 0 ? (
        <p className="k-empty">아직 허락해 두신 게 없어요. 밖으로 나가는 일은 모두 그때그때 여쭤봐요.</p>
      ) : (
        <ul className="k-grants">
          {view.grants.map((grant) => (
            <Grant key={grant.id} grant={grant} onRevoke={() => void revoke(grant.id)} />
          ))}
        </ul>
      )}
      {view && <History history={view.history} />}
    </section>
  );
}
