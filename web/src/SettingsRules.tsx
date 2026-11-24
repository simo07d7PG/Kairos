// 승인 규칙: what Kairos may do without asking, because the user said
// "항상 허용" on an approval card.

import { useCallback, useEffect, useState } from "react";
import { AuthError, api } from "./api";
import { describeRule, formatDateTime } from "./format";
import { Icon } from "./icons";
import type { StoredRule } from "./types";

export function SettingsRules({ onAuthError }: { onAuthError: () => void }) {
  const [rules, setRules] = useState<StoredRule[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [asking, setAsking] = useState<string | null>(null);

  const fail = useCallback(
    (err: unknown) => {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    },
    [onAuthError],
  );

  const reload = useCallback(async () => {
    try {
      setRules(await api.rules());
    } catch (err) {
      setRules((current) => current ?? []);
      fail(err);
    }
  }, [fail]);

  useEffect(() => {
    void reload();
  }, [reload]);

  async function remove(id: string) {
    setError(null);
    try {
      await api.deleteRule(id);
      setAsking(null);
      await reload();
    } catch (err) {
      fail(err);
    }
  }

  return (
    <section>
      <h3>승인 규칙</h3>
      <p className="hint">
        승인 카드에서 &lsquo;항상 허용&rsquo;을 고르면 여기에 규칙이 생깁니다. 규칙은 카드에 보였던 범위만 허용하고, 규칙으로 허용될 때마다 대화 기록에
        &lsquo;규칙으로 자동 허용&rsquo;이 남습니다. 결제, 민감한 창, 외부 내용을 본 뒤의 기억 변경은 규칙으로 만들 수 없습니다.
      </p>
      {error && (
        <p className="banner bad" role="alert">
          {error}
        </p>
      )}
      {rules === null ? (
        <p className="hint">불러오는 중…</p>
      ) : rules.length === 0 ? (
        <p className="hint">아직 규칙이 없습니다. 모든 승인 요청은 그때그때 묻습니다.</p>
      ) : (
        <ul className="rules">
          {rules.map((stored) => {
            const described = describeRule(stored.rule);
            return (
              <li key={stored.id}>
                <div className="rule-head">
                  <span className="chip active">{described.kind}</span>
                  <code className="rule-what">{described.what}</code>
                </div>
                <p className="rule-limits">{described.limits}</p>
                <div className="rule-meta">
                  <span>만든 때 {formatDateTime(stored.created_at)}</span>
                  <span>
                    {stored.last_used_at
                      ? `마지막 사용 ${formatDateTime(stored.last_used_at)} · ${stored.uses}번`
                      : "아직 쓰지 않음"}
                  </span>
                  <span className="grow" />
                  {asking === stored.id ? (
                    <>
                      <span className="confirm-text">지우면 다시 묻습니다.</span>
                      <button type="button" className="secondary compact" onClick={() => setAsking(null)}>
                        아니요
                      </button>
                      <button type="button" className="secondary danger" onClick={() => void remove(stored.id)}>
                        삭제
                      </button>
                    </>
                  ) : (
                    <button type="button" className="secondary compact" onClick={() => setAsking(stored.id)}>
                      <Icon name="trash" size={14} /> 삭제
                    </button>
                  )}
                </div>
              </li>
            );
          })}
        </ul>
      )}
    </section>
  );
}
