// The window's own title bar, drawn by the page when the desktop app runs without the system
// frame (Windows). The app says so before the page loads (`window.__KAIROS_FRAME__`), so a
// browser tab never shows it. Moving, minimizing, maximizing and closing go through the HTTP
// API to the app, which keeps the page free of Tauri access; resizing and snapping to the
// screen edges stay with Windows.

import { useEffect, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { api } from "./api";
import { Mark } from "./Mark";

declare global {
  interface Window {
    __KAIROS_FRAME__?: string;
  }
}

/** True when this page is the app's main window and draws its own title bar. */
export const customFrame = typeof window !== "undefined" && window.__KAIROS_FRAME__ === "custom";

/** The page inside the window, under its own title bar when it has one. */
export function Frame({ children }: { children: ReactNode }) {
  if (!customFrame) return <>{children}</>;
  return (
    <div className="k-frame">
      <TitleBar />
      <div className="k-frame-body">{children}</div>
    </div>
  );
}

function TitleBar() {
  const [maximized, setMaximized] = useState(false);
  const [focused, setFocused] = useState(() => document.hasFocus());

  // The window's size changes when it is maximized, restored or snapped; read the state then.
  useEffect(() => {
    let timer = 0;
    const read = () => {
      api.windowState().then((state) => setMaximized(state.maximized), () => undefined);
    };
    const onResize = () => {
      window.clearTimeout(timer);
      timer = window.setTimeout(read, 120);
    };
    const onFocus = () => setFocused(true);
    const onBlur = () => setFocused(false);
    read();
    window.addEventListener("resize", onResize);
    window.addEventListener("focus", onFocus);
    window.addEventListener("blur", onBlur);
    return () => {
      window.clearTimeout(timer);
      window.removeEventListener("resize", onResize);
      window.removeEventListener("focus", onFocus);
      window.removeEventListener("blur", onBlur);
    };
  }, []);

  const act = (action: "minimize" | "toggle_maximize" | "close" | "drag") => {
    api.windowAction(action).then((state) => setMaximized(state.maximized), () => undefined);
  };

  // A press on the bar moves the window and a double press maximizes it, as on a system
  // title bar. Windows takes over the move loop, so the drag is asked for at once.
  const dragging = useRef(false);
  const onMouseDown = (event: MouseEvent) => {
    if (event.button !== 0 || (event.target as HTMLElement).closest("button")) return;
    event.preventDefault();
    if (event.detail === 2) {
      act("toggle_maximize");
    } else if (event.detail === 1 && !dragging.current) {
      dragging.current = true;
      api.windowAction("drag").finally(() => {
        dragging.current = false;
      });
    }
  };

  return (
    <header className={`k-titlebar ${focused ? "" : "is-blurred"}`} onMouseDown={onMouseDown}>
      <div className="k-titlebar-name">
        <Mark size={16} />
        <span>Kairos</span>
      </div>
      <div className="k-titlebar-btns">
        <button type="button" tabIndex={-1} aria-label="최소화" title="최소화" onClick={() => act("minimize")}>
          <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
            <path d="M0 5.5h10" stroke="currentColor" strokeWidth="1" />
          </svg>
        </button>
        <button
          type="button"
          tabIndex={-1}
          aria-label={maximized ? "이전 크기로" : "최대화"}
          title={maximized ? "이전 크기로" : "최대화"}
          onClick={() => act("toggle_maximize")}
        >
          {maximized ? (
            <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
              <path d="M2.5 2.5V.5h7v7h-2M.5 2.5h7v7h-7z" fill="none" stroke="currentColor" strokeWidth="1" />
            </svg>
          ) : (
            <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
              <rect x=".5" y=".5" width="9" height="9" fill="none" stroke="currentColor" strokeWidth="1" />
            </svg>
          )}
        </button>
        <button
          type="button"
          tabIndex={-1}
          className="is-close"
          aria-label="닫기"
          title="닫기"
          onClick={() => act("close")}
        >
          <svg width="10" height="10" viewBox="0 0 10 10" aria-hidden="true">
            <path d="M.5.5l9 9M9.5.5l-9 9" stroke="currentColor" strokeWidth="1" />
          </svg>
        </button>
      </div>
    </header>
  );
}
