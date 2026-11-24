// Screenshots Claude took: thumbnails on the steps that took them, and a
// viewer that enlarges one and pages through the rest (Esc closes, the arrow
// keys move). The images are files in the task's folder on the server.

import { useCallback, useEffect, useRef, useState } from "react";
import { pictureUrl, screenPath } from "./api";
import { Icon } from "./icons";

/** True once the element has come near the visible area; thumbnails load then, not all at once. */
function useNearScreen(): [React.RefObject<HTMLButtonElement | null>, boolean] {
  const ref = useRef<HTMLButtonElement>(null);
  const [near, setNear] = useState(typeof IntersectionObserver === "undefined");
  useEffect(() => {
    const node = ref.current;
    if (near || !node) return;
    const observer = new IntersectionObserver(
      (entries) => {
        if (entries.some((entry) => entry.isIntersecting)) {
          setNear(true);
          observer.disconnect();
        }
      },
      { rootMargin: "200px" },
    );
    observer.observe(node);
    return () => observer.disconnect();
  }, [near]);
  return [ref, near];
}

function useScreenUrl(taskId: string, file: string, wanted: boolean): { url: string | null; failed: boolean } {
  const [state, setState] = useState<{ url: string | null; failed: boolean }>({ url: null, failed: false });
  useEffect(() => {
    if (!wanted) return;
    let live = true;
    setState({ url: null, failed: false });
    pictureUrl(screenPath(taskId, file)).then(
      (url) => live && setState({ url, failed: false }),
      () => live && setState({ url: null, failed: true }),
    );
    return () => {
      live = false;
    };
  }, [taskId, file, wanted]);
  return state;
}

export function ScreenThumb({ taskId, file, onOpen }: { taskId: string; file: string; onOpen: (file: string) => void }) {
  const [ref, near] = useNearScreen();
  const { url, failed } = useScreenUrl(taskId, file, near);
  return (
    <button
      ref={ref}
      type="button"
      className={`screen-thumb ${failed ? "gone" : ""}`}
      onClick={() => onOpen(file)}
      disabled={failed}
      title={failed ? "저장 한도를 넘어 지워진 화면입니다" : "크게 보기"}
      aria-label={failed ? "지워진 화면" : "화면 크게 보기"}
    >
      {url ? <img src={url} alt="" /> : failed ? <Icon name="image" size={18} /> : <span className="screen-wait" aria-hidden="true" />}
    </button>
  );
}

/** A row of thumbnails under a step group: the first few, and how many more. */
export function ScreenStrip({
  taskId,
  files,
  onOpen,
  limit = 6,
}: {
  taskId: string;
  files: string[];
  onOpen: (file: string) => void;
  limit?: number;
}) {
  if (files.length === 0) return null;
  const shown = files.slice(-limit);
  const hidden = files.length - shown.length;
  return (
    <div className="screen-strip" aria-label="화면 캡처">
      {hidden > 0 && (
        <button type="button" className="screen-more" onClick={() => onOpen(files[0] ?? "")}>
          +{hidden}
        </button>
      )}
      {shown.map((file) => (
        <ScreenThumb key={file} taskId={taskId} file={file} onOpen={onOpen} />
      ))}
    </div>
  );
}

/** The next index when moving by `delta`, kept within the list. */
export function moveIndex(index: number, delta: number, count: number): number {
  return Math.min(count - 1, Math.max(0, index + delta));
}

export function ScreenViewer({
  taskId,
  files,
  start,
  onClose,
}: {
  taskId: string;
  files: string[];
  start: string;
  onClose: () => void;
}) {
  const [index, setIndex] = useState(() => Math.max(0, files.indexOf(start)));
  const file = files[index] ?? start;
  const { url, failed } = useScreenUrl(taskId, file, true);
  const closeButton = useRef<HTMLButtonElement>(null);
  const move = useCallback((delta: number) => setIndex((current) => moveIndex(current, delta, files.length)), [files.length]);

  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    closeButton.current?.focus();
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.stopPropagation();
        event.preventDefault();
        onClose();
      } else if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
        event.stopPropagation();
        event.preventDefault();
        move(event.key === "ArrowLeft" ? -1 : 1);
      }
    }
    window.addEventListener("keydown", onKey, true);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      previous?.focus?.();
    };
  }, [onClose, move]);

  // Warm the neighbours so paging feels instant.
  useEffect(() => {
    for (const neighbour of [files[index - 1], files[index + 1]]) {
      if (neighbour) void pictureUrl(screenPath(taskId, neighbour)).catch(() => undefined);
    }
  }, [taskId, files, index]);

  return (
    <div className="viewer" role="dialog" aria-modal="true" aria-label="화면 캡처 보기" onClick={onClose}>
      <div className="viewer-bar" onClick={(event) => event.stopPropagation()}>
        <span className="viewer-count">
          {index + 1} / {files.length}
        </span>
        <button ref={closeButton} type="button" className="icon-button" onClick={onClose} aria-label="닫기 (Esc)" title="닫기 (Esc)">
          <Icon name="x" />
        </button>
      </div>
      <div className="viewer-stage">
        <button
          type="button"
          className="viewer-nav prev"
          onClick={(event) => {
            event.stopPropagation();
            move(-1);
          }}
          disabled={index === 0}
          aria-label="이전 화면 (←)"
          title="이전 (←)"
        >
          <Icon name="arrowLeft" />
        </button>
        {url ? (
          <img className="viewer-image" src={url} alt={`화면 캡처 ${index + 1}`} onClick={(event) => event.stopPropagation()} />
        ) : failed ? (
          <p className="viewer-missing" onClick={(event) => event.stopPropagation()}>
            이 화면은 저장 한도를 넘어 지워졌습니다.
          </p>
        ) : (
          <span className="spinner" aria-hidden="true" />
        )}
        <button
          type="button"
          className="viewer-nav next"
          onClick={(event) => {
            event.stopPropagation();
            move(1);
          }}
          disabled={index === files.length - 1}
          aria-label="다음 화면 (→)"
          title="다음 (→)"
        >
          <Icon name="arrowRight" />
        </button>
      </div>
    </div>
  );
}
