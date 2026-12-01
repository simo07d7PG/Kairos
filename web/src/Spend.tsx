// 쓴 돈: what Kairos spent this month and today, in won, the days that cost something, and the
// jobs that cost the most. Amounts are rounded; the exact dollars stay in the usage ledger. The
// limits are shown here and changed on 모델과 예산.

import { useEffect, useState } from "react";
import { AuthError, api } from "./api";
import { formatDateTime } from "./format";
import { PageSkeleton } from "./Skeleton";
import type { Info, Usage } from "./types";

const DAYS = 30;

/** "약 7,400원": rounded to the hundred won; under 100 won says so. */
export function won(usd: number, rate: number): string {
  const amount = usd * rate;
  if (amount <= 0) return "0원";
  if (amount < 100) return "100원 미만";
  return `약 ${(Math.round(amount / 100) * 100).toLocaleString("ko-KR")}원`;
}

function dayWords(date: string): string {
  const [, month, day] = date.split("-");
  return `${Number(month)}월 ${Number(day)}일`;
}

interface Props {
  info: Info;
  onAuthError: () => void;
  onOpenTask: (id: string) => void;
  /** Opens 모델과 예산, where the limits are changed. */
  onOpenLimits: () => void;
}

export function Spend({ info, onAuthError, onOpenTask, onOpenLimits }: Props) {
  const [usage, setUsage] = useState<Usage | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    api.usage(DAYS).then(setUsage, (failure: unknown) => {
      if (failure instanceof AuthError) onAuthError();
      else setError(failure instanceof Error ? failure.message : String(failure));
    });
  }, [onAuthError]);

  if (error) return <p className="banner bad">{error}</p>;
  if (!usage) return <PageSkeleton />;
  const rate = usage.won_per_usd || info.won_per_usd;
  const days = usage.days.filter((day) => day.cost_usd > 0).reverse();
  const most = Math.max(...days.map((day) => day.cost_usd), 0);
  return (
    <div className="k-spend">
      <section>
        <dl className="k-spend-top">
          <div>
            <dt>이번 달</dt>
            <dd className="num">{won(usage.month_usd, rate)}</dd>
          </div>
          <div>
            <dt>오늘</dt>
            <dd className="num">{won(usage.today_usd, rate)}</dd>
          </div>
        </dl>
        <p className="hint">1달러를 {rate.toLocaleString("ko-KR")}원으로 계산했어요. 실제 청구액은 Anthropic 콘솔에서 확인해 주세요.</p>
        <p className="k-spend-limits">
          <span className="num">
            하루 한도 {won(usage.daily_limit_usd, rate)} · 일 하나 한도 {won(usage.per_task_usd, rate)}
          </span>
          <button type="button" className="k-link" onClick={onOpenLimits}>
            한도 바꾸기
          </button>
        </p>
      </section>
      <section>
        <h3>날짜별 (최근 {DAYS}일)</h3>
        {days.length === 0 ? (
          <p className="k-empty">최근 {DAYS}일 동안 쓴 돈이 없어요.</p>
        ) : (
          <ul className="k-spend-days">
            {days.map((day) => (
              <li key={day.date}>
                <span>{dayWords(day.date)}</span>
                <i aria-hidden="true" style={{ width: `${Math.max(4, Math.round((day.cost_usd / most) * 100))}%` }} />
                <b className="num">{won(day.cost_usd, rate)}</b>
              </li>
            ))}
          </ul>
        )}
      </section>
      {usage.top_tasks.length > 0 && (
        <section>
          <h3>많이 든 일</h3>
          <ul className="k-spend-days is-tasks">
            {usage.top_tasks.slice(0, 8).map((task) => (
              <li key={task.id}>
                <button type="button" className="k-link" onClick={() => onOpenTask(task.id)}>
                  {task.title}
                </button>
                <small className="num">{formatDateTime(task.created_at)}</small>
                <b className="num">{won(task.cost_usd, rate)}</b>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}
