// 쓴 돈: what Kairos spent this month and today, in won, split by what the money paid for
// (입력, 캐시, 출력, 웹 검색), the last 30 days as a stacked area chart, the models, and the
// jobs that cost the most. Every amount is an estimate from token usage and the price list, not
// a bill: amounts are rounded, and the exact dollars stay in the usage ledger. Spend recorded
// before the ledger kept the split shows as 구분 없음. The limits are shown here and changed on
// 모델과 예산.

import { useEffect, useState } from "react";
import { AuthError, api } from "./api";
import { formatDateTime } from "./format";
import { PageSkeleton } from "./Skeleton";
import { SpendChart, dayLong, present, type ChartMode, type Series } from "./SpendChart";
import type { Info, SpendParts, Usage } from "./types";

const DAYS = 30;

/** "약 7,400원": rounded to the hundred won; under 100 won says so. */
export function won(usd: number, rate: number): string {
  const amount = usd * rate;
  if (amount <= 0) return "0원";
  if (amount < 100) return "100원 미만";
  return `약 ${(Math.round(amount / 100) * 100).toLocaleString("ko-KR")}원`;
}

/** "Opus 5.5" for `claude-opus-5-5`; another id as it is. */
function modelName(id: string): string {
  const [family, ...rest] = id.replace(/^claude-/, "").split("-");
  const version = rest.filter((part) => /^\d{1,2}$/.test(part));
  if (!family || version.length === 0) return id;
  return `${family.charAt(0).toUpperCase()}${family.slice(1)} ${version.join(".")}`;
}

function sum(list: SpendParts[]): SpendParts {
  const total: SpendParts = { input: 0, output: 0, cache_write: 0, cache_read: 0, search: 0, unsplit: 0 };
  for (const parts of list) {
    total.input += parts.input;
    total.output += parts.output;
    total.cache_write += parts.cache_write;
    total.cache_read += parts.cache_read;
    total.search += parts.search;
    total.unsplit += parts.unsplit;
  }
  return total;
}

/** One figure, split by kind: a thin bar with a part per kind, then the parts in words. */
function Split({ parts, series, money }: { parts: SpendParts; series: Series[]; money: (usd: number) => string }) {
  const shown = series.filter((one) => one.of(parts) > 0);
  if (shown.length === 0) return null;
  return (
    <dd className="k-split">
      <span className="k-split-bar" aria-hidden="true">
        {shown.map((one) => (
          <i key={one.key} className={`is-${one.key}`} style={{ flexGrow: one.of(parts) }} />
        ))}
      </span>
      <ul>
        {shown.map((one) => (
          <li key={one.key}>
            <i className={`k-swatch is-${one.key}`} aria-hidden="true" />
            <span>{one.label}</span>
            <b className="num">{money(one.of(parts))}</b>
          </li>
        ))}
      </ul>
    </dd>
  );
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
  const [mode, setMode] = useState<ChartMode>("total");

  useEffect(() => {
    api.usage(DAYS).then(setUsage, (failure: unknown) => {
      if (failure instanceof AuthError) onAuthError();
      else setError(failure instanceof Error ? failure.message : String(failure));
    });
  }, [onAuthError]);

  if (error) return <p className="banner bad">{error}</p>;
  if (!usage) return <PageSkeleton />;
  const rate = usage.won_per_usd || info.won_per_usd;
  const money = (usd: number) => won(usd, rate);
  const period = sum(usage.days.map((day) => day.parts));
  // One set of kinds for the whole page, so a colour means the same thing everywhere.
  const series = present([period, usage.month_parts, usage.today_parts]);
  const spent = usage.days.filter((day) => day.cost_usd > 0).reverse();
  const models = new Map<string, number>();
  for (const day of usage.days) {
    let named = 0;
    for (const { model, cost_usd } of day.models) {
      models.set(model, (models.get(model) ?? 0) + cost_usd);
      named += cost_usd;
    }
    if (day.cost_usd - named > 1e-9) models.set("", (models.get("") ?? 0) + day.cost_usd - named);
  }
  const byModel = [...models.entries()].sort((a, b) => b[1] - a[1]);
  const mostModel = byModel[0]?.[1] ?? 0;

  return (
    <div className="k-spend">
      <section>
        <dl className="k-spend-top">
          <div>
            <dt>이번 달</dt>
            <dd className="num k-spend-figure">{money(usage.month_usd)}</dd>
            <Split parts={usage.month_parts} series={series} money={money} />
          </div>
          <div>
            <dt>오늘</dt>
            <dd className="num k-spend-figure">{money(usage.today_usd)}</dd>
            <Split parts={usage.today_parts} series={series} money={money} />
          </div>
        </dl>
        <p className="k-spend-estimate">
          <b>토큰 사용량으로 계산한 추정치예요.</b> 모델별 가격표로 셈하고 1달러를 {rate.toLocaleString("ko-KR")}원으로 바꿨어요. 실제 청구액은 Anthropic 콘솔에서 확인해 주세요.
        </p>
        <p className="k-spend-limits">
          <span className="num">
            하루 한도 {money(usage.daily_limit_usd)} · 일 하나 한도 {money(usage.per_task_usd)}
          </span>
          <button type="button" className="k-link" onClick={onOpenLimits}>
            한도 바꾸기
          </button>
        </p>
      </section>

      <section aria-labelledby="k-spend-chart-title">
        <div className="k-spend-head">
          <h3 id="k-spend-chart-title">최근 {DAYS}일</h3>
          <div className="k-segments is-compact" role="radiogroup" aria-label="그래프 보기">
            {(
              [
                ["total", "누적"],
                ["daily", "날짜별"],
              ] as const
            ).map(([value, label]) => (
              <label key={value} className={mode === value ? "is-on" : undefined}>
                <input type="radio" name="k-spend-mode" checked={mode === value} onChange={() => setMode(value)} />
                {label}
              </label>
            ))}
          </div>
        </div>
        {spent.length === 0 ? (
          <p className="k-empty">최근 {DAYS}일 동안 쓴 돈이 없어요.</p>
        ) : (
          <>
            <ul className="k-legend" aria-label={`최근 ${DAYS}일 종류별 합계`}>
              {series.map((one) => (
                <li key={one.key}>
                  <i className={`k-swatch is-${one.key}`} aria-hidden="true" />
                  <span className="k-legend-name">{one.label}</span>
                  <b className="num">{money(one.of(period))}</b>
                  <small>{one.hint}</small>
                </li>
              ))}
            </ul>
            <SpendChart days={usage.days} rate={rate} mode={mode} series={series} money={money} />
            <p className="hint">
              {mode === "total" ? "날마다 쓴 돈을 더해 간 모양이에요. 띠 하나가 한 종류예요." : "그날 하루에 쓴 돈이에요. 띠 하나가 한 종류예요."} 그래프 위를 가리키거나, 그래프를 고른 뒤 화살표 키로 날짜별 금액을 볼 수 있어요.
            </p>
            <details className="k-spend-table">
              <summary>표로 보기</summary>
              <div className="k-table-scroll">
                <table>
                  <caption className="sr-only">최근 {DAYS}일 중 쓴 돈이 있는 날, 종류별</caption>
                  <thead>
                    <tr>
                      <th scope="col">날짜</th>
                      {series.map((one) => (
                        <th scope="col" key={one.key}>
                          {one.label}
                        </th>
                      ))}
                      <th scope="col">합계</th>
                    </tr>
                  </thead>
                  <tbody>
                    {spent.map((day) => (
                      <tr key={day.date}>
                        <th scope="row">{dayLong(day.date)}</th>
                        {series.map((one) => (
                          <td key={one.key} className="num">
                            {one.of(day.parts) > 0 ? money(one.of(day.parts)) : "–"}
                          </td>
                        ))}
                        <td className="num">
                          <b>{money(day.cost_usd)}</b>
                        </td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            </details>
          </>
        )}
      </section>

      {byModel.length > 0 && (
        <section>
          <h3>모델별 (최근 {DAYS}일)</h3>
          <ul className="k-spend-days">
            {byModel.map(([model, usd]) => (
              <li key={model || "none"}>
                <span title={model || undefined}>{model ? modelName(model) : "모델 기록 없음"}</span>
                <i aria-hidden="true" style={{ width: `${Math.max(4, Math.round((usd / mostModel) * 100))}%` }} />
                <b className="num">{money(usd)}</b>
              </li>
            ))}
          </ul>
        </section>
      )}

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
                <b className="num">{money(task.cost_usd)}</b>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}

