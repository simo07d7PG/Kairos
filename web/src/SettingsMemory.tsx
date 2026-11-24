// 기억: the notes Kairos keeps between conversations, to read, write, rename,
// delete and restore from their history.

import { useCallback, useEffect, useState } from "react";
import { AuthError, api } from "./api";
import { formatDateTime } from "./format";
import { Icon } from "./icons";
import { HistoryPanel, MarkdownEditor, formatBytes } from "./Library";
import type { DeletedItem, HistoryItem, Info, MemoryFile } from "./types";

type Pane = "edit" | "history";

interface Props {
  info: Info;
  onAuthError: () => void;
}

export function SettingsMemory({ info, onAuthError }: Props) {
  const [files, setFiles] = useState<MemoryFile[] | null>(null);
  const [deleted, setDeleted] = useState<DeletedItem[]>([]);
  /** The open file, or `null` for none, or "" while writing a new one. */
  const [path, setPath] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [name, setName] = useState("");
  const [saved, setSaved] = useState("");
  const [text, setText] = useState("");
  const [loadError, setLoadError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [pane, setPane] = useState<Pane>("edit");
  const [history, setHistory] = useState<HistoryItem[] | null>(null);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);

  const fail = useCallback(
    (err: unknown) => {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    },
    [onAuthError],
  );

  const reload = useCallback(async () => {
    try {
      const list = await api.memory();
      setFiles(list.files);
      setDeleted(list.deleted);
    } catch (err) {
      setFiles((current) => current ?? []);
      fail(err);
    }
  }, [fail]);

  useEffect(() => {
    void reload();
  }, [reload]);

  const dirty = creating ? text !== "" || name !== "" : path !== null && text !== saved;

  function leave(): boolean {
    return !dirty || window.confirm("저장하지 않은 변경이 있습니다. 버릴까요?");
  }

  async function open(next: string) {
    if (!leave()) return;
    setCreating(false);
    setPath(next);
    setPane("edit");
    setError(null);
    setNotice(null);
    setLoadError(null);
    setRenaming(null);
    setConfirmDelete(false);
    setHistory(null);
    setText("");
    setSaved("");
    try {
      const file = await api.memoryFile(next);
      setText(file.text);
      setSaved(file.text);
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setLoadError(err instanceof Error ? err.message : String(err));
    }
  }

  function startNew() {
    if (!leave()) return;
    setCreating(true);
    setPath(null);
    setName("");
    setText("");
    setSaved("");
    setError(null);
    setNotice(null);
    setLoadError(null);
    setPane("edit");
  }

  async function save() {
    const target = creating ? name.trim() : path;
    if (!target || busy) return;
    setBusy(true);
    setError(null);
    try {
      await api.writeMemory(target, text, creating);
      setSaved(text);
      setNotice("저장했습니다.");
      if (creating) {
        setCreating(false);
        setPath(target);
      }
      setHistory(null);
      await reload();
    } catch (err) {
      fail(err);
    } finally {
      setBusy(false);
    }
  }

  async function loadHistory(target: string) {
    setHistory(null);
    try {
      setHistory(await api.memoryHistory(target));
    } catch (err) {
      setHistory([]);
      fail(err);
    }
  }

  function showHistory() {
    if (!path) return;
    setPane("history");
    void loadHistory(path);
  }

  async function restore(version: string) {
    if (!path || busy) return;
    if (dirty && !window.confirm("저장하지 않은 변경은 사라집니다. 이 버전으로 되돌릴까요?")) return;
    setBusy(true);
    setError(null);
    try {
      await api.restoreMemory(path, version);
      const file = await api.memoryFile(path);
      setText(file.text);
      setSaved(file.text);
      setNotice("이전 버전으로 되돌렸습니다.");
      await loadHistory(path);
      await reload();
    } catch (err) {
      fail(err);
    } finally {
      setBusy(false);
    }
  }

  async function rename() {
    if (!path || renaming === null || busy) return;
    const to = renaming.trim();
    if (!to || to === path) {
      setRenaming(null);
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await api.renameMemory(path, to);
      setPath(to);
      setRenaming(null);
      setNotice("이름을 바꿨습니다.");
      setHistory(null);
      await reload();
    } catch (err) {
      fail(err);
    } finally {
      setBusy(false);
    }
  }

  async function remove() {
    if (!path || busy) return;
    setBusy(true);
    setError(null);
    try {
      await api.deleteMemory(path);
      setPath(null);
      setText("");
      setSaved("");
      setConfirmDelete(false);
      setNotice("삭제했습니다. 아래 '삭제한 파일'에서 되살릴 수 있습니다.");
      await reload();
    } catch (err) {
      fail(err);
    } finally {
      setBusy(false);
    }
  }

  async function bringBack(item: DeletedItem) {
    setBusy(true);
    setError(null);
    try {
      const entries = await api.memoryHistory(item.path);
      const last = entries.find((entry) => entry.command === "delete" && entry.restorable && entry.version);
      if (!last?.version) throw new Error("되살릴 수 있는 기록이 없습니다.");
      await api.restoreMemory(item.path, last.version);
      setNotice(`${item.path}을(를) 되살렸습니다.`);
      await reload();
    } catch (err) {
      fail(err);
    } finally {
      setBusy(false);
    }
  }

  const memoryOff = !info.memory;
  return (
    <section className="library">
      <h3>기억</h3>
      <p className="hint">
        Kairos가 대화를 넘어 기억해 두는 메모입니다. 여기서 직접 읽고 고칠 수 있고, 고친 내용은 승인 없이 바로 저장됩니다. 비서가 쓴 변경과 내가 쓴
        변경은 모두 기록에 남습니다.
        {memoryOff && " 지금은 기억 기능이 꺼져 있어서 새 대화에서는 읽거나 쓰지 않습니다."}
      </p>
      {notice && (
        <p className="banner good" role="status">
          {notice}
        </p>
      )}
      {error && (
        <p className="banner bad" role="alert">
          {error}
        </p>
      )}
      <div className="library-grid">
        <div className="library-list">
          <button type="button" className="secondary compact" onClick={startNew}>
            <Icon name="plus" size={14} /> 새 파일
          </button>
          {files === null ? (
            <p className="hint">불러오는 중…</p>
          ) : files.length === 0 ? (
            <p className="hint">저장된 기억이 없습니다.</p>
          ) : (
            <ul>
              {files.map((file) => (
                <li key={file.path}>
                  <button
                    type="button"
                    className={`library-item ${file.path === path ? "current" : ""}`}
                    aria-current={file.path === path ? "true" : undefined}
                    onClick={() => void open(file.path)}
                  >
                    <span className="library-name">{file.path}</span>
                    <span className="library-meta">{formatBytes(file.size)}</span>
                  </button>
                </li>
              ))}
            </ul>
          )}
          {deleted.length > 0 && (
            <details className="deleted">
              <summary>삭제한 파일 {deleted.length}개</summary>
              <ul>
                {deleted.map((item) => (
                  <li key={item.path}>
                    <span className="library-name">{item.path}</span>
                    <span className="library-meta">{formatDateTime(item.time)}</span>
                    <button type="button" className="link" disabled={busy} onClick={() => void bringBack(item)}>
                      되살리기
                    </button>
                  </li>
                ))}
              </ul>
            </details>
          )}
        </div>

        <div className="library-detail">
          {creating ? (
            <>
              <div className="field">
                <label className="label" htmlFor="memory-new-path">
                  파일 이름
                </label>
                <input
                  id="memory-new-path"
                  value={name}
                  onChange={(event) => setName(event.target.value)}
                  placeholder="예: preferences.md 또는 일/보고서-양식.md"
                  spellCheck={false}
                />
              </div>
              <MarkdownEditor id="memory-new-text" label="기억 내용" value={text} onChange={setText} maxBytes={info.memory_max_bytes} />
              <div className="dialog-actions">
                <span className="grow" />
                <button type="button" className="secondary" onClick={() => leave() && setCreating(false)}>
                  취소
                </button>
                <button type="button" className="primary" disabled={busy || !name.trim()} onClick={() => void save()}>
                  만들기
                </button>
              </div>
            </>
          ) : path === null ? (
            <p className="hint">왼쪽에서 파일을 고르거나 새 파일을 만드세요.</p>
          ) : loadError ? (
            <p className="banner bad" role="alert">
              {loadError}
            </p>
          ) : (
            <>
              <div className="library-title">
                {renaming === null ? (
                  <>
                    <h4>{path}</h4>
                    <button type="button" className="link" onClick={() => setRenaming(path)}>
                      이름 바꾸기
                    </button>
                  </>
                ) : (
                  <form
                    className="rename-form"
                    onSubmit={(event) => {
                      event.preventDefault();
                      void rename();
                    }}
                  >
                    <input aria-label="새 이름" value={renaming} onChange={(event) => setRenaming(event.target.value)} autoFocus spellCheck={false} />
                    <button type="submit" className="primary compact" disabled={busy}>
                      바꾸기
                    </button>
                    <button type="button" className="secondary compact" onClick={() => setRenaming(null)}>
                      취소
                    </button>
                  </form>
                )}
              </div>
              <div className="md-tabs pane-tabs" role="tablist" aria-label="파일 보기">
                <button type="button" role="tab" aria-selected={pane === "edit"} className={pane === "edit" ? "current" : ""} onClick={() => setPane("edit")}>
                  내용
                </button>
                <button type="button" role="tab" aria-selected={pane === "history"} className={pane === "history" ? "current" : ""} onClick={showHistory}>
                  <Icon name="clock" size={14} /> 변경 기록
                </button>
              </div>
              {pane === "edit" ? (
                <>
                  <MarkdownEditor
                    id="memory-text"
                    label="기억 내용"
                    value={text}
                    onChange={(value) => {
                      setText(value);
                      setNotice(null);
                    }}
                    maxBytes={info.memory_max_bytes}
                    plain={!/\.(md|markdown)$/i.test(path)}
                  />
                  <div className="dialog-actions">
                    {confirmDelete ? (
                      <>
                        <span className="confirm-text">이 파일을 삭제할까요? 기록에 남아 되살릴 수 있습니다.</span>
                        <button type="button" className="secondary compact" onClick={() => setConfirmDelete(false)}>
                          아니요
                        </button>
                        <button type="button" className="secondary danger" disabled={busy} onClick={() => void remove()}>
                          삭제
                        </button>
                      </>
                    ) : (
                      <>
                        <button type="button" className="secondary danger" disabled={busy} onClick={() => setConfirmDelete(true)}>
                          삭제
                        </button>
                        <span className="grow" />
                        <button type="button" className="secondary" disabled={!dirty} onClick={() => setText(saved)}>
                          되돌리기
                        </button>
                        <button type="button" className="primary" disabled={busy || !dirty} onClick={() => void save()}>
                          저장
                        </button>
                      </>
                    )}
                  </div>
                </>
              ) : (
                <HistoryPanel
                  items={history}
                  busy={busy}
                  loadVersion={async (version) => (await api.memoryVersion(path, version)).text}
                  onRestore={(version) => void restore(version)}
                />
              )}
            </>
          )}
        </div>
      </div>
    </section>
  );
}
