// The spending chart on 쓴 돈: the last days as stacked areas, one band per kind of cost (입력,
// 캐시, 출력, 웹 검색, 구분 없음), either added up day by day (누적) or each day on its own
// (날짜별). Inline SVG sized to its box in pixels, so the text never scales. A crosshair finds
// the nearest day under the pointer; with the keyboard, the arrows move it. The tooltip lists
// every band at that day, and the same numbers are in the table under the chart.

import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type PointerEvent } from "react";
import type { SpendParts, UsageDay } from "./types";

export type SeriesKey = "input" | "cache" | "output" | "search" | "unsplit";

export interface Series {
  key: SeriesKey;
  label: string;
  /** What the money paid for, one short line. */
  hint: string;
  of: (parts: SpendParts) => number;
}

/** The kinds of cost, bottom of the stack first. Each keeps its colour whatever else is shown. */
export const SERIES: Series[] = [
  { key: "input", label: "입력", hint: "보낸 글·파일·화면", of: (p) => p.input },
  { key: "cache", label: "캐시", hint: "앞 내용을 저장하고 다시 읽기", of: (p) => p.cache_write + p.cache_read },
  { key: "output", label: "출력", hint: "Claude가 쓴 답과 생각", of: (p) => p.output },
  { key: "search", label: "웹 검색", hint: "검색 한 번마다", of: (p) => p.search },
  { key: "unsplit", label: "구분 없음", hint: "종류를 나눠 적기 전의 기록", of: (p) => p.unsplit },
];

/** The kinds that cost something in `parts`, in stack order. */
export function present(list: SpendParts[]): Series[] {
  return SERIES.filter((series) => list.some((parts) => series.of(parts) > 0));
}

export type ChartMode = "total" | "daily";

/** "12월 3일 (수)". */
export function dayLong(date: string): string {
  const [year, month, day] = date.split("-").map(Number);
  const weekday = "일월화수목금토"[new Date(year!, month! - 1, day!).getDay()];
  return `${month}월 ${day}일 (${weekday})`;
}

function dayShort(date: string): string {
  const [, month, day] = date.split("-").map(Number);
  return `${month}/${day}`;
}

/** Round steps in won for the axis: 1, 2, 2.5 or 5 times a power of ten. */
function niceStep(max: number, ticks: number): number {
  const raw = max / ticks;
  const power = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 2.5, 5, 10].map((m) => m * power).find((candidate) => candidate >= raw);
  return step ?? 10 * power;
}

interface Props {
  days: UsageDay[];
  rate: number;
  mode: ChartMode;
  series: Series[];
  /** How an amount in dollars is said (rounded won). */
  money: (usd: number) => string;
}

const HEIGHT = 220;
const PAD = { top: 26, right: 14, bottom: 28 };

export function SpendChart({ days, rate, mode, series, money }: Props) {
  const box = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  const [active, setActive] = useState<number | null>(null);
  const [keyboard, setKeyboard] = useState(false);
  const help = useId();

  useLayoutEffect(() => {
    const element = box.current;
    if (!element) return;
    setWidth(element.clientWidth);
    const observer = new ResizeObserver(() => setWidth(element.clientWidth));
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  // A new mode or period keeps the day in view only when it still exists.
  useEffect(() => {
    setActive((current) => (current !== null && current < days.length ? current : null));
  }, [days.length]);

  // Values per band and day, in won: each day's own, or added up to that day.
  const rows = useMemo(() => {
    const totals = series.map(() => 0);
    return days.map((day) =>
      series.map((one, index) => {
        const value = one.of(day.parts) * rate;
        totals[index] = (totals[index] ?? 0) + value;
        return mode === "total" ? totals[index]! : value;
      }),
    );
  }, [days, series, rate, mode]);

  const tops = rows.map((values) => values.reduce((sum, value) => sum + value, 0));
  const most = Math.max(...tops, 0);
  const step = niceStep(most > 0 ? most : 1000, 4);
  const top = Math.max(step, Math.ceil(most / step) * step);
  const ticks: number[] = [];
  for (let value = 0; value <= top + step / 2; value += step) ticks.push(value);
  const tickText = (value: number) => Math.round(value).toLocaleString("ko-KR");
  const left = Math.max(...ticks.map((value) => tickText(value).length)) * 7 + 14;

  const plotWidth = Math.max(0, width - left - PAD.right);
  const plotHeight = HEIGHT - PAD.top - PAD.bottom;
  const count = days.length;
  const x = (index: number) => left + (count > 1 ? (index / (count - 1)) * plotWidth : plotWidth / 2);
  const y = (value: number) => PAD.top + plotHeight - (top > 0 ? (value / top) * plotHeight : 0);

  // The lower and upper edge of each band.
  const edges = series.map((_, band) =>
    rows.map((values) => {
      const below = values.slice(0, band).reduce((sum, value) => sum + value, 0);
      return [below, below + (values[band] ?? 0)] as const;
    }),
  );
  const point = (index: number, value: number) => `${x(index).toFixed(1)},${y(value).toFixed(1)}`;
  const line = (band: number, edge: 0 | 1) =>
    edges[band]!.map((pair, index) => `${index === 0 ? "M" : "L"}${point(index, pair[edge])}`).join("");
  // A band's own line only where it has something: an empty stretch would draw its colour
  // over the band below.
  const ownLine = (band: number) => {
    const list = edges[band]!;
    const has = (index: number) => list[index]![1] - list[index]![0] > 0;
    let path = "";
    let drawing = false;
    for (let index = 0; index + 1 < list.length; index += 1) {
      const shown = has(index) || has(index + 1);
      if (shown) {
        if (!drawing) path += `M${point(index, list[index]![1])}`;
        path += `L${point(index + 1, list[index + 1]![1])}`;
      }
      drawing = shown;
    }
    return path;
  };
  const area = (band: number) => {
    const upper = line(band, 1);
    const lower = edges[band]!.map((pair, index) => ({ index, value: pair[0] }))
      .reverse()
      .map(({ index, value }) => `L${x(index).toFixed(1)},${y(value).toFixed(1)}`)
      .join("");
    return `${upper}${lower}Z`;
  };

  // Ticks every seven days back from today, so today is always labelled.
  const dateTicks: number[] = [];
  const every = plotWidth < 260 ? 14 : 7;
  for (let index = count - 1; index >= 0; index -= every) dateTicks.unshift(index);

  function nearest(event: PointerEvent<SVGRectElement>) {
    const rect = event.currentTarget.getBoundingClientRect();
    const at = event.clientX - rect.left;
    const index = count > 1 ? Math.round((at / rect.width) * (count - 1)) : 0;
    setKeyboard(false);
    setActive(Math.min(count - 1, Math.max(0, index)));
  }

  function onKey(event: KeyboardEvent<HTMLDivElement>) {
    const current = active ?? count - 1;
    const next = (() => {
      switch (event.key) {
        case "ArrowLeft":
          return current - 1;
        case "ArrowRight":
          return current + 1;
        case "Home":
          return 0;
        case "End":
          return count - 1;
        case "PageUp":
          return current - 7;
        case "PageDown":
          return current + 7;
        case "Escape":
          return null;
        default:
          return undefined;
      }
    })();
    if (next === undefined) return;
    event.preventDefault();
    setKeyboard(true);
    setActive(next === null ? null : Math.min(count - 1, Math.max(0, next)));
  }

  const day = active !== null ? days[active] : undefined;
  const values = active !== null ? rows[active] : undefined;
  const total = values ? values.reduce((sum, value) => sum + value, 0) : 0;
  const tipLeft = active !== null && x(active) < left + plotWidth / 2;
  const summary =
    mode === "total"
      ? `최근 ${count}일 동안 쓴 돈을 날마다 더해 간 그래프예요. 모두 ${money(tops[count - 1]! / rate || 0)}.`
      : `최근 ${count}일 동안 날마다 쓴 돈 그래프예요. 가장 많이 쓴 날은 ${money(most / rate)}.`;

  return (
    <div
      ref={box}
      className="k-chart"
      tabIndex={0}
      role="group"
      aria-label={summary}
      aria-describedby={help}
      onKeyDown={onKey}
      onFocus={() => {
        if (active === null) setActive(count - 1);
        setKeyboard(true);
      }}
      onBlur={() => {
        if (keyboard) setActive(null);
      }}
    >
      <p id={help} className="sr-only">
        왼쪽·오른쪽 화살표로 날짜를 옮기면 그날의 금액을 읽어 드려요. 같은 내용이 아래 표에도 있어요.
      </p>
      {width > 0 && (
        <svg width={width} height={HEIGHT} aria-hidden="true" className="k-chart-svg">
          <g className="k-chart-grid">
            {ticks.map((value) => (
              <line key={value} x1={left} x2={left + plotWidth} y1={y(value)} y2={y(value)} className={value === 0 ? "is-base" : undefined} />
            ))}
          </g>
          <g className="k-chart-ticks">
            {ticks.map((value) => (
              <text key={value} x={left - 8} y={y(value)} dy="0.32em" textAnchor="end">
                {tickText(value)}
              </text>
            ))}
            <text x={left - 8} y={8} textAnchor="end" className="k-chart-unit" dy="0.32em">
              (원)
            </text>
            {dateTicks.map((index) => (
              <text key={index} x={x(index)} y={HEIGHT - 8} textAnchor={index === count - 1 ? "end" : index === 0 ? "start" : "middle"}>
                {index === count - 1 ? "오늘" : dayShort(days[index]!.date)}
              </text>
            ))}
          </g>
          {series.map((one, band) => (
            <path key={one.key} d={area(band)} className={`k-chart-area is-${one.key}`} />
          ))}
          {/* Lower bands' lines last, so they stay on top where two lines meet. */}
          {series
            .map((one, band) => ({ one, band }))
            .reverse()
            .map(({ one, band }) => (
              <path key={one.key} d={ownLine(band)} className={`k-chart-line is-${one.key}`} />
            ))}
          {active !== null && (
            <g className="k-chart-cross">
              <line x1={x(active)} x2={x(active)} y1={PAD.top} y2={PAD.top + plotHeight} />
              {series.map((one, band) =>
                (rows[active]![band] ?? 0) > 0 ? <circle key={one.key} cx={x(active)} cy={y(edges[band]![active]![1])} r={4} className={`is-${one.key}`} /> : null,
              )}
            </g>
          )}
          <rect
            x={left}
            y={PAD.top}
            width={plotWidth}
            height={plotHeight + PAD.bottom}
            className="k-chart-hit"
            onPointerMove={nearest}
            onPointerDown={nearest}
            onPointerLeave={() => {
              if (!keyboard) setActive(null);
            }}
          />
        </svg>
      )}
      {day && values && (
        <div className={`k-chart-tip${tipLeft ? " is-right" : " is-left"}`} style={tipLeft ? { left: x(active!) + 12 } : { right: width - x(active!) + 12 }}>
          <p className="k-chart-tip-day">
            <b>{dayLong(day.date)}</b>
            <span>{mode === "total" ? "그날까지 모두" : "그날 하루"}</span>
          </p>
          <ul>
            {series.map((one, band) => (
              <li key={one.key}>
                <i className={`k-tipkey is-${one.key}`} aria-hidden="true" />
                <b className="num">{money((values[band] ?? 0) / rate)}</b>
                <span>{one.label}</span>
              </li>
            ))}
          </ul>
          <p className="k-chart-tip-total">
            <span>합계</span>
            <b className="num">{money(total / rate)}</b>
          </p>
        </div>
      )}
      <p className="sr-only" aria-live="polite">
        {keyboard && day && values
          ? `${dayLong(day.date)}, ${mode === "total" ? "그날까지 모두" : "그날 하루"} ${money(total / rate)}. ${series
              .map((one, band) => `${one.label} ${money((values[band] ?? 0) / rate)}`)
              .join(", ")}.`
          : ""}
      </p>
    </div>
  );
}
