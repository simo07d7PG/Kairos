// The working-folder chip of the new-conversation card: a menu with the
// native folder dialog (when this PC has one), typing a path, and recent folders.

import { useEffect, useRef, useState } from "react";
import { api } from "./api";
import { folderName } from "./format";
import { Icon } from "./icons";
import { readRecentFolders, rememberFolder } from "./storage";
import type { Info } from "./types";

interface Props {
  info: Info | null;
  workdir: string;
  onChange: (value: string) => void;
  /** Called after the user has finished typing a path, to return focus to the message box. */
  onDone: () => void;
  /** Bumped when a task starts, so the recent list is read again. */
  recentSignal: number;
}

export function FolderChip({ info, workdir, onChange, onDone, recentSignal }: Props) {
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState(false);
  const [picking, setPicking] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [recent, setRecent] = useState<string[]>(readRecentFolders);
  const root = useRef<HTMLSpanElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const dirInput = useRef<HTMLInputElement>(null);

  useEffect(() => setRecent(readRecentFolders()), [recentSignal]);

  useEffect(() => {
    if (editing) dirInput.current?.select();
  }, [editing]);

  useEffect(() => {
    if (!open) return;
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.stopPropagation();
        setOpen(false);
        trigger.current?.focus();
      }
    }
    function onDown(event: MouseEvent) {
      if (root.current && !root.current.contains(event.target as Node)) setOpen(false);
    }
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("mousedown", onDown);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("mousedown", onDown);
    };
  }, [open]);

  const defaultDir = info?.default_workdir ?? "";
  const shownDir = workdir.trim() || defaultDir;
  const others = recent.filter((path) => path !== workdir.trim());

  function choose(path: string) {
    onChange(path);
    setOpen(false);
    setError(null);
  }

  async function pick() {
    setPicking(true);
    setError(null);
    try {
      const { path } = await api.pickFolder(workdir.trim() || defaultDir || null);
      if (path) {
        setRecent(rememberFolder(path));
        choose(path);
      }
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : String(failure));
    } finally {
      setPicking(false);
    }
  }

  if (editing) {
    return (
      <input
        ref={dirInput}
        className="dir-input"
        value={workdir}
        onChange={(event) => onChange(event.target.value)}
        onBlur={() => setEditing(false)}
        onKeyDown={(event) => {
          if (event.key === "Enter" || event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            setEditing(false);
            onDone();
          }
        }}
        placeholder={defaultDir || "기본 폴더"}
        aria-label="작업 폴더 경로"
        spellCheck={false}
      />
    );
  }

  return (
    <span className="menu-root folder-root" ref={root}>
      <button
        ref={trigger}
        type="button"
        className="chip-button"
        aria-haspopup="menu"
        aria-expanded={open}
        onClick={() => setOpen((value) => !value)}
        title={workdir.trim() ? `작업 폴더: ${workdir}` : `기본 작업 폴더: ${defaultDir}`}
        aria-label={`작업 폴더 ${shownDir || "기본 폴더"}, 눌러서 바꾸기`}
      >
        <Icon name="folder" size={15} />
        <span className="chip-text">{shownDir ? folderName(shownDir) : "기본 폴더"}</span>
      </button>
      {open && (
        <div className="menu up folder-menu" role="menu">
          <div className="menu-info">
            <span className="menu-info-label">작업 폴더</span>
            <code>{shownDir || "기본 폴더"}</code>
          </div>
          {info?.folder_dialog && (
            <button type="button" role="menuitem" onClick={() => void pick()} disabled={picking}>
              <Icon name="folder" size={16} /> {picking ? "선택 창을 여는 중…" : "폴더 선택…"}
            </button>
          )}
          <button
            type="button"
            role="menuitem"
            onClick={() => {
              setOpen(false);
              setEditing(true);
            }}
          >
            <Icon name="pencil" size={16} /> 경로 직접 입력
          </button>
          {workdir.trim() && (
            <button type="button" role="menuitem" onClick={() => choose("")}>
              <Icon name="refresh" size={16} /> 기본 폴더로
            </button>
          )}
          {others.length > 0 && (
            <>
              <div className="menu-heading">최근 폴더</div>
              {others.map((path) => (
                <button type="button" role="menuitem" key={path} className="recent-item" onClick={() => choose(path)} title={path}>
                  <Icon name="folder" size={16} />
                  <span className="recent-text">
                    <span className="recent-name">{folderName(path)}</span>
                    <span className="recent-path">{path}</span>
                  </span>
                </button>
              ))}
            </>
          )}
          {error && (
            <p className="menu-error" role="alert">
              {error}
            </p>
          )}
        </div>
      )}
    </span>
  );
}
