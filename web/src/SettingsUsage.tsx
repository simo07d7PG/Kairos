// 사용량: today's spend against the daily limit, the last 30 days as a bar
// chart, spend per model, and the most expensive recent conversations.

import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { AuthError, api } from "./api";
import { formatDateTime, modelLabel } from "./format";
import type { Usage, UsageDay } from "./types";

const DAYS = 30;

const usd = (value: number) => (value >= 100 ? `$${value.toFixed(0)}` : `$${value.toFixed(2)}`);

/** A round number at or above `value`, for the top of the chart. */
export function niceMax(value: number): number {
  if (value <= 0) return 1;
  const magnitude = 10 ** Math.floor(Math.log10(value));
  for (const step of [1, 2, 2.5, 5, 10]) {
    if (step * magnitude >= value) return step * magnitude;
  }
  return 10 * magnitude;
}

function shortDate(date: string): string {
  const [, month, day] = date.split("-");
  return `${Number(month)}/${Number(day)}`;
}

function longDate(date: string): string {
  const [year, month, day] = date.split("-");
  return `${year}년 ${Number(month)}월 ${Number(day)}일`;
}

const H = 200;
const LEFT = 44;
const RIGHT = 8;
const TOP = 12;
const BOTTOM = 26;

export function DayChart({ days, limit }: { days: UsageDay[]; limit: number }) {
  // The drawing is as wide as its box, so the text keeps its size on a narrow window.
  const box = useRef<HTMLElement>(null);
  const [W, setWidth] = useState(640);
  useLayoutEffect(() => {
    const element = box.current;
    if (!element) return;
    const measure = () => setWidth(Math.max(Math.round(element.clientWidth), 260));
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => observer.disconnect();
  }, []);
  const maxCost = Math.max(...days.map((day) => day.cost_usd), 0);
  const top = niceMax(Math.max(maxCost, 0.01) * 1.05);
  const plotW = W - LEFT - RIGHT;
  const plotH = H - TOP - BOTTOM;
  const slot = plotW / Math.max(days.length, 1);
  const barW = Math.max(slot * 0.68, 2);
  const y = (value: number) => TOP + plotH - (value / top) * plotH;
  const limitVisible = limit > 0 && limit <= top;
  const total = days.reduce((sum, day) => sum + day.cost_usd, 0);
  const label = `최근 ${days.length}일 하루 사용액 막대 그래프. 합계 ${usd(total)}, 하루 최대 ${usd(maxCost)}.`;
  const tickEvery = days.length > 14 ? (W < 420 ? 10 : 7) : 1;
  return (
    <figure className="chart" ref={box}>
      <svg viewBox={`0 0 ${W} ${H}`} role="img" aria-label={label} className="chart-svg">
        {[0, top / 2, top].map((tick) => (
          <g key={tick}>
            <line x1={LEFT} x2={W - RIGHT} y1={y(tick)} y2={y(tick)} className="chart-grid" />
            <text x={LEFT - 6} y={y(tick) + 4} textAnchor="end" className="chart-axis">
              {usd(tick)}
            </text>
          </g>
        ))}
        {days.map((day, index) => {
          const x = LEFT + index * slot + (slot - barW) / 2;
          const height = Math.max((day.cost_usd / top) * plotH, day.cost_usd > 0 ? 2 : 0);
          const last = index === days.length - 1;
          const over = limit > 0 && day.cost_usd >= limit;
          return (
            <g key={day.date}>
              <rect
                x={x}
                y={TOP + plotH - height}
                width={barW}
                height={height}
                rx={2}
                className={`chart-bar ${over ? "over" : ""} ${last ? "today" : ""}`}
              >
                <title>{`${longDate(day.date)}: ${usd(day.cost_usd)}`}</title>
              </rect>
              {(index % tickEvery === (days.length - 1) % tickEvery || last) && (
                <text
                  x={last ? x + barW : x + barW / 2}
                  y={H - 8}
                  textAnchor={last ? "end" : "middle"}
                  className="chart-axis"
                >
                  {shortDate(day.date)}
                </text>
              )}
            </g>
          );
        })}
        {limitVisible && (
          <g>
            <line x1={LEFT} x2={W - RIGHT} y1={y(limit)} y2={y(limit)} className="chart-limit" />
            <text x={W - RIGHT} y={y(limit) - 4} textAnchor="end" className="chart-limit-text">
              하루 한도 {usd(limit)}
            </text>
          </g>
        )}
      </svg>
      {!limitVisible && limit > 0 && (
        <figcaption className="hint">하루 한도 {usd(limit)}는 그래프 범위보다 큽니다.</figcaption>
      )}
    </figure>
  );
}

export function SettingsUsage({ onAuthError, onOpenTask }: { onAuthError: () => void; onOpenTask: (id: string) => void }) {
  const [usage, setUsage] = useState<Usage | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    api
      .usage(DAYS)
      .then((value) => !cancelled && setUsage(value))
      .catch((err: unknown) => {
        if (cancelled) return;
        if (err instanceof AuthError) onAuthError();
        else setError(err instanceof Error ? err.message : String(err));
      });
    return () => {
      cancelled = true;
    };
  }, [onAuthError]);

  if (error) {
    return (
      <section>
        <h3>사용량</h3>
        <p className="banner bad" role="alert">
          {error}
        </p>
      </section>
    );
  }
  if (!usage) {
    return (
      <section>
        <h3>사용량</h3>
        <p className="hint">불러오는 중…</p>
      </section>
    );
  }

  const share = usage.daily_limit_usd > 0 ? usage.today_usd / usage.daily_limit_usd : 0;
  const percent = Math.min(100, Math.round(share * 100));
  const tone = share >= 1 ? "bad" : share >= 0.8 ? "attention" : "";
  const perModel = new Map<string, number>();
  for (const day of usage.days) for (const item of day.models) perModel.set(item.model, (perModel.get(item.model) ?? 0) + item.cost_usd);
  const recorded = [...perModel.values()].reduce((sum, value) => sum + value, 0);
  const unrecorded = Math.max(usage.total_usd - recorded, 0);
  const models = [...perModel].sort((a, b) => b[1] - a[1]);
  const withSpend = usage.days.filter((day) => day.cost_usd > 0);

  return (
    <>
      <section>
        <h3>오늘 사용액</h3>
        <div className="usage-today">
          <div className="usage-figure">
            <strong>{usd(usage.today_usd)}</strong>
            <span>/ 하루 한도 {usd(usage.daily_limit_usd)}</span>
          </div>
          <div
            className={`meter ${tone}`}
            role="meter"
            aria-label="오늘 사용액"
            aria-valuemin={0}
            aria-valuemax={usage.daily_limit_usd}
            aria-valuenow={Math.min(usage.today_usd, usage.daily_limit_usd)}
            aria-valuetext={`하루 한도의 ${percent}%`}
          >
            <span style={{ width: `${percent}%` }} />
          </div>
          <p className="hint">
            {share >= 1
              ? "하루 한도에 도달해 새 작업이 멈춥니다. 한도는 설정의 '예산'에서 바꿉니다."
              : `한도까지 ${usd(Math.max(usage.daily_limit_usd - usage.today_usd, 0))} 남았습니다. 업무 하나당 한도는 ${usd(usage.per_task_usd)}입니다.`}
          </p>
        </div>
      </section>

      <section>
        <h3>최근 {usage.days.length}일</h3>
        <p className="hint">
          합계 <strong>{usd(usage.total_usd)}</strong>. 추정치이며 실제 청구액과 다를 수 있습니다.
        </p>
        <DayChart days={usage.days} limit={usage.daily_limit_usd} />
        <details className="chart-table">
          <summary>표로 보기</summary>
          <table>
            <thead>
              <tr>
                <th scope="col">날짜</th>
                <th scope="col">사용액</th>
              </tr>
            </thead>
            <tbody>
              {withSpend.length === 0 ? (
                <tr>
                  <td colSpan={2}>이 기간에 사용한 금액이 없습니다.</td>
                </tr>
              ) : (
                [...withSpend].reverse().map((day) => (
                  <tr key={day.date}>
                    <td>{longDate(day.date)}</td>
                    <td>{usd(day.cost_usd)}</td>
                  </tr>
                ))
              )}
            </tbody>
          </table>
        </details>
      </section>

      <section>
        <h3>능동성 점검</h3>
        <ul className="usage-models" aria-label="능동성 점검 비용">
          <li>
            <span>오늘 점검이 쓴 금액</span>
            <span className="usage-cost">
              ${usage.heartbeat_today_usd.toFixed(4)} / 한도 {usd(usage.heartbeat_daily_cap_usd)}
            </span>
          </li>
          <li>
            <span>최근 {usage.days.length}일 동안</span>
            <span className="usage-cost">${usage.heartbeat_total_usd.toFixed(4)}</span>
          </li>
        </ul>
        <p className="hint">주기적인 점검(Heartbeat)이 쓴 금액으로, 위의 사용액에도 포함되어 있습니다. 한도는 설정의 '능동성'에서 바꿉니다.</p>
      </section>

      {models.length > 0 && (
        <section>
          <h3>모델별</h3>
          <ul className="usage-models">
            {models.map(([model, cost]) => (
              <li key={model}>
                <span>{modelLabel(model)}</span>
                <span className="usage-cost">{usd(cost)}</span>
              </li>
            ))}
            {unrecorded >= 0.005 && (
              <li className="muted">
                <span>모델 기록이 없는 지출</span>
                <span className="usage-cost">{usd(unrecorded)}</span>
              </li>
            )}
          </ul>
        </section>
      )}

      <section>
        <h3>비용이 큰 대화</h3>
        {usage.top_tasks.length === 0 ? (
          <p className="hint">이 기간에 시작한 대화 중 비용이 든 것이 없습니다.</p>
        ) : (
          <ol className="usage-tasks">
            {usage.top_tasks.map((task) => (
              <li key={task.id}>
                <button type="button" className="usage-task" onClick={() => onOpenTask(task.id)}>
                  <span className="usage-task-title">{task.title || "제목 없음"}</span>
                  <span className="usage-task-meta">
                    {formatDateTime(task.created_at)} · {task.turns}회
                  </span>
                  <span className="usage-cost">{usd(task.cost_usd)}</span>
                </button>
              </li>
            ))}
          </ol>
        )}
      </section>
    </>
  );
}
