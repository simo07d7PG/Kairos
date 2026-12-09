// Attaching files to a message: staging uploads, the chips that show them,
// drag-and-drop, and pasting pictures. Uploaded files wait on the server
// until the message that carries them is sent.

import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type ChangeEvent,
  type ClipboardEvent,
  type DragEvent,
} from "react";
import { pictureUrl, uploadFile } from "./api";
import { formatSize } from "./format";
import { Icon } from "./icons";
import type { AttachmentInfo, Kind } from "./types";

export const MAX_FILES = 10;
export const MAX_BYTES = 25 * 1024 * 1024;
const PASTED_NAME = "붙여넣은 이미지";
const PREVIEWABLE = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"]);

export interface Staged {
  key: string;
  name: string;
  size: number;
  kind: Kind;
  status: "uploading" | "done" | "error";
  progress: number;
  id?: string;
  error?: string;
  preview?: string;
  abort?: () => void;
}

export interface Attachments {
  items: Staged[];
  /** Why some files were left out, shown once under the chips. */
  notice: string | null;
  add: (files: File[]) => void;
  remove: (key: string) => void;
  clear: () => void;
  /** Ids of the finished uploads. */
  ids: string[];
  uploading: boolean;
  failed: boolean;
}

export function useAttachments(): Attachments {
  const [items, setItems] = useState<Staged[]>([]);
  const [notice, setNotice] = useState<string | null>(null);
  const current = useRef(items);
  current.current = items;
  const counter = useRef(0);

  const patch = useCallback((key: string, change: Partial<Staged>) => {
    setItems((all) => all.map((item) => (item.key === key ? { ...item, ...change } : item)));
  }, []);

  const add = useCallback(
    (files: File[]) => {
      if (files.length === 0) return;
      const room = Math.max(MAX_FILES - current.current.length, 0);
      const accepted = files.slice(0, room);
      setNotice(
        accepted.length < files.length ? `한 번에 파일 ${MAX_FILES}개까지 첨부할 수 있어요. 나머지는 빼 두었어요.` : null,
      );
      const added: Staged[] = accepted.map((file) => {
        const key = `file-${++counter.current}`;
        const isImage = PREVIEWABLE.has(file.type);
        const base: Staged = {
          key,
          name: file.name || "파일",
          size: file.size,
          kind: file.type.startsWith("image/") ? "image" : "other",
          status: "uploading",
          progress: 0,
          preview: isImage ? URL.createObjectURL(file) : undefined,
        };
        if (file.size === 0) return { ...base, status: "error", error: "빈 파일은 첨부할 수 없어요." };
        if (file.size > MAX_BYTES) {
          return { ...base, status: "error", error: `${MAX_BYTES / (1024 * 1024)}MB를 넘는 파일은 첨부할 수 없어요.` };
        }
        const handle = uploadFile(file, (progress) => patch(key, { progress }));
        handle.result.then(
          (upload) => patch(key, { status: "done", progress: 1, id: upload.id, name: upload.name, kind: upload.kind, abort: undefined }),
          (error: unknown) => patch(key, { status: "error", error: error instanceof Error ? error.message : String(error), abort: undefined }),
        );
        return { ...base, abort: handle.abort };
      });
      setItems((all) => [...all, ...added]);
    },
    [patch],
  );

  const remove = useCallback((key: string) => {
    setItems((all) => {
      const gone = all.find((item) => item.key === key);
      gone?.abort?.();
      if (gone?.preview) URL.revokeObjectURL(gone.preview);
      return all.filter((item) => item.key !== key);
    });
    setNotice(null);
  }, []);

  const clear = useCallback(() => {
    for (const item of current.current) if (item.preview) URL.revokeObjectURL(item.preview);
    setItems([]);
    setNotice(null);
  }, []);

  useEffect(
    () => () => {
      for (const item of current.current) {
        item.abort?.();
        if (item.preview) URL.revokeObjectURL(item.preview);
      }
    },
    [],
  );

  return {
    items,
    notice,
    add,
    remove,
    clear,
    ids: items.flatMap((item) => (item.status === "done" && item.id ? [item.id] : [])),
    uploading: items.some((item) => item.status === "uploading"),
    failed: items.some((item) => item.status === "error"),
  };
}

function hasFiles(event: DragEvent): boolean {
  return Array.from(event.dataTransfer.types).includes("Files");
}

/** Drag-and-drop over one element, with a flag for the visible drop state. */
export function useDropZone(onFiles: (files: File[]) => void, enabled = true) {
  const [dragging, setDragging] = useState(false);
  const depth = useRef(0);
  return {
    dragging: dragging && enabled,
    handlers: {
      onDragEnter(event: DragEvent) {
        if (!enabled || !hasFiles(event)) return;
        event.preventDefault();
        depth.current += 1;
        setDragging(true);
      },
      onDragOver(event: DragEvent) {
        if (!enabled || !hasFiles(event)) return;
        event.preventDefault();
        event.dataTransfer.dropEffect = "copy";
      },
      onDragLeave(event: DragEvent) {
        if (!enabled || !hasFiles(event)) return;
        depth.current = Math.max(depth.current - 1, 0);
        if (depth.current === 0) setDragging(false);
      },
      onDrop(event: DragEvent) {
        if (!enabled || !hasFiles(event)) return;
        event.preventDefault();
        depth.current = 0;
        setDragging(false);
        onFiles(Array.from(event.dataTransfer.files));
      },
    },
  };
}

/** A file dropped beside the composer would make the browser open it and leave the app. */
export function useBlockStrayDrops(): void {
  useEffect(() => {
    const stop = (event: globalThis.DragEvent) => {
      if (event.dataTransfer && Array.from(event.dataTransfer.types).includes("Files")) event.preventDefault();
    };
    window.addEventListener("dragover", stop);
    window.addEventListener("drop", stop);
    return () => {
      window.removeEventListener("dragover", stop);
      window.removeEventListener("drop", stop);
    };
  }, []);
}

/** Turns pasted pictures into attachments. Returns whether it handled the paste. */
export function pasteImages(event: ClipboardEvent, add: (files: File[]) => void): boolean {
  const pictures = Array.from(event.clipboardData.files).filter((file) => file.type.startsWith("image/"));
  if (pictures.length === 0) return false;
  event.preventDefault();
  add(
    pictures.map((file, index) => {
      const extension = file.type === "image/jpeg" ? "jpg" : (file.type.split("/")[1] ?? "png");
      const suffix = pictures.length > 1 ? ` ${index + 1}` : "";
      return new File([file], `${PASTED_NAME}${suffix}.${extension}`, { type: file.type });
    }),
  );
  return true;
}

/** The paperclip: opens the system file picker. */
export function AttachButton({
  onFiles,
  disabled,
  onPicking,
}: {
  onFiles: (files: File[]) => void;
  disabled?: boolean;
  /** Called with true when the picker opens and false when it closes (chosen or cancelled). */
  onPicking?: (picking: boolean) => void;
}) {
  const input = useRef<HTMLInputElement>(null);
  const report = useRef(onPicking);
  report.current = onPicking;
  useEffect(() => {
    const element = input.current;
    const done = () => report.current?.(false);
    element?.addEventListener("cancel", done);
    return () => element?.removeEventListener("cancel", done);
  }, []);
  function chosen(event: ChangeEvent<HTMLInputElement>) {
    onFiles(Array.from(event.target.files ?? []));
    event.target.value = "";
    onPicking?.(false);
  }
  return (
    <>
      <input ref={input} type="file" multiple hidden onChange={chosen} aria-label="첨부할 파일 선택" />
      <button
        type="button"
        className="attach-button"
        onClick={() => {
          onPicking?.(true);
          input.current?.click();
        }}
        disabled={disabled}
        aria-label="파일 첨부"
        title="파일 첨부 (끌어다 놓거나 이미지를 붙여넣을 수도 있어요)"
      >
        <Icon name="paperclip" size={18} />
      </button>
    </>
  );
}

/** The files waiting to be sent, with upload progress and a remove button each. */
export function StagedChips({ attachments }: { attachments: Attachments }) {
  const { items, notice, remove } = attachments;
  if (items.length === 0 && !notice) return null;
  return (
    <div className="staged">
      {items.length > 0 && (
        <ul className="chips" aria-label="첨부한 파일">
          {items.map((item) => (
            <li key={item.key} className={`file-chip ${item.status}`}>
              {item.status === "uploading" ? (
                <span className="file-icon" role="img" aria-label="올리는 중">
                  <i className="k-spin" />
                </span>
              ) : item.status === "error" ? (
                <span className="file-icon is-bad" role="img" aria-label="올리지 못함">
                  <Icon name="x" size={16} />
                </span>
              ) : item.preview ? (
                <img className="file-thumb" src={item.preview} alt="" />
              ) : (
                <span className="file-icon">
                  <Icon name="file" size={16} />
                </span>
              )}
              <span className="file-meta">
                <span className="file-name" title={item.name}>
                  {item.name}
                </span>
                <span className="file-sub" title={item.status === "error" ? item.error : undefined}>
                  {item.status === "error"
                    ? item.error
                    : item.status === "uploading"
                      ? `올리는 중 ${Math.round(item.progress * 100)}%`
                      : formatSize(item.size)}
                </span>
              </span>
              <button type="button" className="file-remove" onClick={() => remove(item.key)} aria-label={`${item.name} 빼기`} title="빼기">
                <Icon name="x" size={16} />
              </button>
              {item.status === "uploading" && (
                <span className="file-progress" aria-hidden="true">
                  <span style={{ transform: `translateX(${Math.round(item.progress * 100) - 100}%)` }} />
                </span>
              )}
            </li>
          ))}
        </ul>
      )}
      {notice && <p className="staged-note">{notice}</p>}
      {attachments.failed && <p className="staged-note bad">올리지 못한 파일을 ✕로 빼면 나머지를 보낼 수 있어요.</p>}
    </div>
  );
}

/** What the "보내기" button should say when it cannot send yet because of attachments. */
export function blockedReason(attachments: Attachments): string | null {
  if (attachments.uploading) return "파일을 올리는 중이에요. 끝나면 보낼 수 있어요";
  if (attachments.failed) return "올리지 못한 파일을 먼저 빼 주세요";
  return null;
}

function Picture({
  taskId,
  item,
  onPreview,
}: {
  taskId: string;
  item: AttachmentInfo;
  onPreview?: (item: AttachmentInfo) => void;
}) {
  const [url, setUrl] = useState<string | null>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let live = true;
    pictureUrl(`/api/tasks/${encodeURIComponent(taskId)}/attachments/${encodeURIComponent(item.name)}`).then(
      (value) => live && setUrl(value),
      () => live && setFailed(true),
    );
    return () => {
      live = false;
    };
  }, [taskId, item.name]);
  if (failed) return <FileChip item={item} onPreview={onPreview} />;
  const content = url ? <img src={url} alt={item.name} /> : <span className="sent-picture-wait" aria-hidden="true" />;
  const title = `${item.name} · ${formatSize(item.size)}`;
  return onPreview ? (
    <button type="button" className="sent-picture" title={`${title} · 미리 보기`} onClick={() => onPreview(item)}>
      {content}
    </button>
  ) : (
    <span className="sent-picture" title={title}>
      {content}
    </span>
  );
}

function FileChip({ item, onPreview }: { item: AttachmentInfo; onPreview?: (item: AttachmentInfo) => void }) {
  const inner = (
    <>
      <span className="file-icon">
        <Icon name="file" size={16} />
      </span>
      <span className="file-meta">
        <span className="file-name">{item.name}</span>
        <span className="file-sub">{formatSize(item.size)}</span>
      </span>
    </>
  );
  return onPreview ? (
    <button type="button" className="file-chip sent clickable" title={`${item.name} · 미리 보기`} onClick={() => onPreview(item)}>
      {inner}
    </button>
  ) : (
    <span className="file-chip sent" title={item.name}>
      {inner}
    </span>
  );
}

/** The attachments of a message in the conversation: thumbnails for pictures, chips for the rest. */
export function SentAttachments({
  taskId,
  items,
  onPreview,
}: {
  taskId: string;
  items: AttachmentInfo[];
  onPreview?: (item: AttachmentInfo) => void;
}) {
  if (items.length === 0) return null;
  return (
    <div className="sent-attachments" aria-label="첨부한 파일">
      {items.map((item) =>
        item.kind === "image" ? (
          <Picture key={item.name} taskId={taskId} item={item} onPreview={onPreview} />
        ) : (
          <FileChip key={item.name} item={item} onPreview={onPreview} />
        ),
      )}
    </div>
  );
}
