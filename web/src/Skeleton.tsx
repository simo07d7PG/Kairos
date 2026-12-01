// Grey shapes in the places content will take while it loads, so nothing jumps when it arrives.
// They show only after a short wait: a load that ends sooner shows nothing at all.

import { useEffect, useState, type CSSProperties, type ReactNode } from "react";

/** Below this a load shows nothing. */
export const SKELETON_DELAY_MS = 300;

/** True once `ms` have passed since mount. */
export function useDelayed(ms = SKELETON_DELAY_MS): boolean {
  const [shown, setShown] = useState(ms <= 0);
  useEffect(() => {
    if (ms <= 0) return;
    const timer = window.setTimeout(() => setShown(true), ms);
    return () => window.clearTimeout(timer);
  }, [ms]);
  return shown;
}

/** Renders its children only after the delay. */
export function Delayed({ children, ms = SKELETON_DELAY_MS }: { children: ReactNode; ms?: number }) {
  return useDelayed(ms) ? <>{children}</> : null;
}

/** One shimmering block. */
export function Sk({ w, h = 12, r, style }: { w?: number | string; h?: number | string; r?: number | string; style?: CSSProperties }) {
  return <i className="k-sk" aria-hidden="true" style={{ width: w, height: h, borderRadius: r, ...style }} />;
}

/** The thread while its first page loads: his bubbles, Kairos's answers, a card. */
export function ThreadSkeleton() {
  return (
    <Delayed>
      <div className="k-sk-thread" role="status" aria-label="대화를 불러오는 중">
        <Sk w="min(360px, 70%)" h={40} r="16px 16px 4px 16px" style={{ alignSelf: "flex-end" }} />
        <div className="k-sk-msg">
          <Sk w={28} h={28} r={8} />
          <div className="k-sk-lines">
            <Sk w={90} h={10} />
            <Sk w="96%" h={14} />
            <Sk w="82%" h={14} />
            <Sk w="100%" h={120} r={12} style={{ marginTop: 4 }} />
          </div>
        </div>
        <Sk w="min(240px, 50%)" h={40} r="16px 16px 4px 16px" style={{ alignSelf: "flex-end" }} />
        <div className="k-sk-msg">
          <Sk w={28} h={28} r={8} />
          <div className="k-sk-lines">
            <Sk w={90} h={10} />
            <Sk w="74%" h={14} />
          </div>
        </div>
      </div>
    </Delayed>
  );
}

/** Two older bubbles at the top of the thread while an older page loads. */
export function OlderSkeleton() {
  return (
    <Delayed>
      <div className="k-sk-thread is-older" role="status" aria-label="이전 이야기를 불러오는 중">
        <div className="k-sk-msg">
          <Sk w={28} h={28} r={8} />
          <div className="k-sk-lines">
            <Sk w={90} h={10} />
            <Sk w="88%" h={14} />
            <Sk w="64%" h={14} />
          </div>
        </div>
        <Sk w="min(300px, 60%)" h={40} r="16px 16px 4px 16px" style={{ alignSelf: "flex-end" }} />
      </div>
    </Delayed>
  );
}

/** Rows of the day's time line: a time, a dot, a line (one of them a card). */
export function RailSkeleton() {
  const widths = ["70%", "55%", null, "62%"];
  return (
    <Delayed>
      <div className="k-sk-rail" role="status" aria-label="오늘 시간표를 불러오는 중">
        {widths.map((width, index) => (
          <div key={index} className="k-sk-row">
            <Sk w={34} h={10} style={{ justifySelf: "end" }} />
            <Sk w={10} h={10} r="50%" style={{ marginLeft: 4 }} />
            {width ? <Sk w={width} h={12} /> : <Sk w="100%" h={56} r={10} />}
          </div>
        ))}
      </div>
    </Delayed>
  );
}

/** A few lines of text, for a section or a settings page. */
export function LinesSkeleton({ rows = 3, label = "불러오는 중" }: { rows?: number; label?: string }) {
  const widths = ["92%", "76%", "84%", "58%", "70%"];
  return (
    <Delayed>
      <div className="k-sk-lines is-block" role="status" aria-label={label}>
        {Array.from({ length: rows }, (_, index) => (
          <Sk key={index} w={widths[index % widths.length]} h={14} />
        ))}
      </div>
    </Delayed>
  );
}

/** A settings page while it loads: a heading line, then boxed rows. */
export function PageSkeleton() {
  return (
    <Delayed>
      <div className="k-sk-page" role="status" aria-label="불러오는 중">
        <Sk w={120} h={16} />
        <Sk w="100%" h={56} r={12} />
        <Sk w="100%" h={56} r={12} />
        <Sk w={160} h={16} style={{ marginTop: 8 }} />
        <Sk w="86%" h={14} />
        <Sk w="64%" h={14} />
      </div>
    </Delayed>
  );
}
