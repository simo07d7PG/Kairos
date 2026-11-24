// 배운 절차: skills Kairos saved from earlier work, to read, edit, rename,
// delete and restore from their history.

import { useCallback, useEffect, useRef, useState } from "react";
import { AuthError, api } from "./api";
import { downloadBlob } from "./download";
import { formatDateTime, formatSize, formatTime } from "./format";
import { Icon } from "./icons";
import { HistoryPanel, MarkdownEditor } from "./Library";
import { SkillImportDialog } from "./SkillImportDialog";
import type { DeletedItem, HistoryItem, ImportPreview, ImportResult, Info, Skill, SkillFile } from "./types";

type Pane = "edit" | "history";

interface Props {
  info: Info;
  onAuthError: () => void;
}

export function SettingsSkills({ info, onAuthError }: Props) {
  const [skills, setSkills] = useState<Skill[] | null>(null);
  const [deleted, setDeleted] = useState<DeletedItem[]>([]);
  const [name, setName] = useState<string | null>(null);
  const [creating, setCreating] = useState(false);
  const [newName, setNewName] = useState("");
  const [description, setDescription] = useState("");
  const [content, setContent] = useState("");
  const [saved, setSaved] = useState({ description: "", content: "" });
  const [loadError, setLoadError] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [pane, setPane] = useState<Pane>("edit");
  const [history, setHistory] = useState<HistoryItem[] | null>(null);
  const [renaming, setRenaming] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [importing, setImporting] = useState<ImportPreview | null>(null);
  const [files, setFiles] = useState<SkillFile[]>([]);
  const picker = useRef<HTMLInputElement>(null);

  const fail = useCallback(
    (err: unknown) => {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
    },
    [onAuthError],
  );

  const reload = useCallback(async () => {
    try {
      const [list, gone] = await Promise.all([api.skills(), api.deletedSkills()]);
      setSkills(list);
      setDeleted(gone.deleted);
    } catch (err) {
      setSkills((current) => current ?? []);
      fail(err);
    }
  }, [fail]);

  useEffect(() => {
    void reload();
  }, [reload]);

  const dirty = creating
    ? newName !== "" || description !== "" || content !== ""
    : name !== null && (description !== saved.description || content !== saved.content);

  function leave(): boolean {
    return !dirty || window.confirm("저장하지 않은 변경이 있습니다. 버릴까요?");
  }

  async function open(next: string) {
    if (!leave()) return;
    setCreating(false);
    setName(next);
    setPane("edit");
    setError(null);
    setNotice(null);
    setLoadError(null);
    setRenaming(null);
    setConfirmDelete(false);
    setHistory(null);
    setDescription("");
    setContent("");
    setFiles([]);
    try {
      const detail = await api.skill(next);
      setDescription(detail.description);
      setContent(detail.content);
      setSaved({ description: detail.description, content: detail.content });
      setFiles(detail.files);
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setLoadError(err instanceof Error ? err.message : String(err));
    }
  }

  function startNew() {
    if (!leave()) return;
    setCreating(true);
    setName(null);
    setNewName("");
    setDescription("");
    setContent("");
    setSaved({ description: "", content: "" });
    setError(null);
    setNotice(null);
    setLoadError(null);
  }

  async function save() {
    const target = creating ? newName.trim() : name;
    if (!target || busy) return;
    setBusy(true);
    setError(null);
    try {
      await api.writeSkill(target, description, content, creating);
      setSaved({ description, content });
      setNotice("저장했습니다.");
      if (creating) {
        setCreating(false);
        setName(target);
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
      setHistory(await api.skillHistory(target));
    } catch (err) {
      setHistory([]);
      fail(err);
    }
  }

  function showHistory() {
    if (!name) return;
    setPane("history");
    void loadHistory(name);
  }

  async function restore(version: string) {
    if (!name || busy) return;
    if (dirty && !window.confirm("저장하지 않은 변경은 사라집니다. 이 버전으로 되돌릴까요?")) return;
    setBusy(true);
    setError(null);
    try {
      await api.restoreSkill(name, version);
      const detail = await api.skill(name);
      setDescription(detail.description);
      setContent(detail.content);
      setSaved({ description: detail.description, content: detail.content });
      setNotice("이전 버전으로 되돌렸습니다.");
      await loadHistory(name);
      await reload();
    } catch (err) {
      fail(err);
    } finally {
      setBusy(false);
    }
  }

  async function rename() {
    if (!name || renaming === null || busy) return;
    const to = renaming.trim();
    if (!to || to === name) {
      setRenaming(null);
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await api.renameSkill(name, to);
      setName(to);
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
    if (!name || busy) return;
    setBusy(true);
    setError(null);
    try {
      await api.deleteSkill(name);
      setName(null);
      setConfirmDelete(false);
      setNotice("삭제했습니다. 아래 '삭제한 스킬'에서 되살릴 수 있습니다.");
      await reload();
    } catch (err) {
      fail(err);
    } finally {
      setBusy(false);
    }
  }

  async function exportSkills(target: string[] | "all") {
    if (busy) return;
    setBusy(true);
    setError(null);
    try {
      const { blob, name: file } = await api.exportSkills(target);
      downloadBlob(file, blob);
      setNotice(`${file} 파일로 내보냈습니다. 폴더마다 SKILL.md가 들어 있어 다른 Claude 제품의 Agent Skills와 같은 형식입니다.`);
    } catch (err) {
      fail(err);
    } finally {
      setBusy(false);
    }
  }

  async function chooseFile(file: File | undefined) {
    if (!file || busy) return;
    if (!leave()) return;
    setBusy(true);
    setError(null);
    setNotice(null);
    try {
      setImporting(await api.previewSkillImport(file));
    } catch (err) {
      fail(err);
    } finally {
      setBusy(false);
    }
  }

  async function imported(result: ImportResult) {
    setImporting(null);
    const done = result.outcomes.filter((o) => o.result !== "skipped" && o.result !== "failed");
    const failed = result.outcomes.filter((o) => o.result === "failed");
    const skipped = result.outcomes.filter((o) => o.result === "skipped").length;
    setNotice(`스킬 ${done.length}개를 가져왔습니다${skipped > 0 ? ` (건너뜀 ${skipped}개)` : ""}. 변경 기록에 '가져옴'으로 남았습니다.`);
    if (failed.length > 0) setError(failed.map((o) => `${o.name}: ${o.detail}`).join(" / "));
    setHistory(null);
    setName(null);
    await reload();
  }

  async function bringBack(item: DeletedItem) {
    setBusy(true);
    setError(null);
    try {
      const entries = await api.skillHistory(item.path);
      const last = entries.find((entry) => entry.command === "delete" && entry.restorable && entry.version);
      if (!last?.version) throw new Error("되살릴 수 있는 기록이 없습니다.");
      await api.restoreSkill(item.path, last.version);
      setNotice(`${item.path}을(를) 되살렸습니다.`);
      await reload();
    } catch (err) {
      fail(err);
    } finally {
      setBusy(false);
    }
  }

  const form = (
    <>
      <div className="field">
        <label className="label" htmlFor="skill-description">
          설명 (언제 쓰는 절차인지 한 줄로)
        </label>
        <input
          id="skill-description"
          value={description}
          maxLength={info.skill_max_description}
          onChange={(event) => {
            setDescription(event.target.value);
            setNotice(null);
          }}
          placeholder="예: 영수증 PDF에서 월별 합계를 뽑을 때 쓴다"
        />
        <span className="hint counter">
          {description.length} / {info.skill_max_description}자
        </span>
      </div>
      <MarkdownEditor
        id="skill-content"
        label="절차 내용"
        value={content}
        onChange={(value) => {
          setContent(value);
          setNotice(null);
        }}
        maxBytes={info.skill_max_bytes}
      />
    </>
  );

  return (
    <section className="library">
      <h3>배운 절차 (스킬)</h3>
      <p className="hint">
        어려웠던 업무를 해결하면 Kairos가 절차로 저장해 다음에 다시 씁니다. 여기서 직접 고치거나 지울 수 있고, 모든 변경은 기록에 남아 되돌릴 수
        있습니다. 파일(.zip 또는 SKILL.md)로 가져오고 내보낼 수도 있습니다. 가져오기는 이 화면에서 직접 할 때만 되며, Claude는 할 수 없습니다.
        {!info.skills && " 지금은 스킬 기능이 꺼져 있어서 새 대화에서는 쓰지 않습니다."}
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
            <Icon name="plus" size={14} /> 새 스킬
          </button>
          <div className="exchange-row">
            <button type="button" className="secondary compact" disabled={busy} onClick={() => picker.current?.click()}>
              <Icon name="upload" size={14} /> 가져오기
            </button>
            <button
              type="button"
              className="secondary compact"
              disabled={busy || !skills || skills.length === 0}
              onClick={() => void exportSkills("all")}
            >
              <Icon name="download" size={14} /> 모두 내보내기
            </button>
            <input
              ref={picker}
              type="file"
              hidden
              accept=".zip,.md,application/zip,text/markdown"
              aria-label="가져올 스킬 파일"
              onChange={(event) => {
                const file = event.target.files?.[0];
                event.target.value = "";
                void chooseFile(file);
              }}
            />
          </div>
          {skills === null ? (
            <p className="hint">불러오는 중…</p>
          ) : skills.length === 0 ? (
            <p className="hint">아직 배운 절차가 없습니다.</p>
          ) : (
            <ul>
              {skills.map((skill) => (
                <li key={skill.name}>
                  <button
                    type="button"
                    className={`library-item ${skill.name === name ? "current" : ""}`}
                    aria-current={skill.name === name ? "true" : undefined}
                    onClick={() => void open(skill.name)}
                  >
                    <span className="library-name">{skill.name}</span>
                    <span className="library-meta">{formatTime(skill.updated)}</span>
                    {skill.description && <span className="library-desc">{skill.description}</span>}
                  </button>
                </li>
              ))}
            </ul>
          )}
          {deleted.length > 0 && (
            <details className="deleted">
              <summary>삭제한 스킬 {deleted.length}개</summary>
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
                <label className="label" htmlFor="skill-new-name">
                  이름 (영문 소문자, 숫자, 하이픈)
                </label>
                <input
                  id="skill-new-name"
                  value={newName}
                  maxLength={64}
                  onChange={(event) => setNewName(event.target.value)}
                  placeholder="예: monthly-receipts"
                  spellCheck={false}
                />
              </div>
              {form}
              <div className="dialog-actions">
                <span className="grow" />
                <button type="button" className="secondary" onClick={() => leave() && setCreating(false)}>
                  취소
                </button>
                <button
                  type="button"
                  className="primary"
                  disabled={busy || !newName.trim() || !description.trim() || !content.trim()}
                  onClick={() => void save()}
                >
                  만들기
                </button>
              </div>
            </>
          ) : name === null ? (
            <p className="hint">왼쪽에서 스킬을 고르거나 새로 만드세요.</p>
          ) : loadError ? (
            <p className="banner bad" role="alert">
              {loadError}
            </p>
          ) : (
            <>
              <div className="library-title">
                {renaming === null ? (
                  <>
                    <h4>{name}</h4>
                    <button type="button" className="link" onClick={() => setRenaming(name)}>
                      이름 바꾸기
                    </button>
                    <button type="button" className="link" disabled={busy} onClick={() => void exportSkills([name])}>
                      내보내기 (.zip)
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
                    <input aria-label="새 이름" value={renaming} maxLength={64} onChange={(event) => setRenaming(event.target.value)} autoFocus spellCheck={false} />
                    <button type="submit" className="primary compact" disabled={busy}>
                      바꾸기
                    </button>
                    <button type="button" className="secondary compact" onClick={() => setRenaming(null)}>
                      취소
                    </button>
                  </form>
                )}
              </div>
              <div className="md-tabs pane-tabs" role="tablist" aria-label="스킬 보기">
                <button type="button" role="tab" aria-selected={pane === "edit"} className={pane === "edit" ? "current" : ""} onClick={() => setPane("edit")}>
                  내용
                </button>
                <button type="button" role="tab" aria-selected={pane === "history"} className={pane === "history" ? "current" : ""} onClick={showHistory}>
                  <Icon name="clock" size={14} /> 변경 기록
                </button>
              </div>
              {pane === "edit" ? (
                <>
                  {form}
                  {files.length > 0 && <SupportFiles name={name} files={files} />}
                  <div className="dialog-actions">
                    {confirmDelete ? (
                      <>
                        <span className="confirm-text">이 스킬을 삭제할까요? 기록에 남아 되살릴 수 있습니다.</span>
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
                        <button
                          type="button"
                          className="secondary"
                          disabled={!dirty}
                          onClick={() => {
                            setDescription(saved.description);
                            setContent(saved.content);
                          }}
                        >
                          되돌리기
                        </button>
                        <button type="button" className="primary" disabled={busy || !dirty || !description.trim() || !content.trim()} onClick={() => void save()}>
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
                  loadVersion={async (version) => (await api.skillVersion(name, version)).text}
                  onRestore={(version) => void restore(version)}
                />
              )}
            </>
          )}
        </div>
      </div>
      {importing && (
        <SkillImportDialog
          preview={importing}
          existing={(skills ?? []).map((skill) => skill.name)}
          onDone={(result) => void imported(result)}
          onClose={() => setImporting(null)}
          onAuthError={onAuthError}
        />
      )}
    </section>
  );
}

/** Text files saved with a skill (from an import). Claude reads them with the skill; here they are read-only. */
function SupportFiles({ name, files }: { name: string; files: SkillFile[] }) {
  const [texts, setTexts] = useState<Record<string, string>>({});
  async function load(path: string) {
    if (texts[path] !== undefined) return;
    try {
      const file = await api.skillFile(name, path);
      setTexts((current) => ({ ...current, [path]: file.text }));
    } catch (err) {
      setTexts((current) => ({ ...current, [path]: err instanceof Error ? err.message : String(err) }));
    }
  }
  return (
    <div className="support-files">
      <h5>보조 파일 {files.length}개</h5>
      <p className="hint">스킬과 함께 저장된 글자 파일입니다. Claude가 스킬을 열 때 목록을 보고 필요하면 읽습니다. 여기서는 읽기만 할 수 있습니다.</p>
      {files.map((file) => (
        <details key={file.path} onToggle={(event) => event.currentTarget.open && void load(file.path)}>
          <summary>
            <code>{file.path}</code> <span className="muted">({formatSize(file.size)})</span>
          </summary>
          <pre className="import-text" tabIndex={0}>
            {texts[file.path] ?? "불러오는 중…"}
          </pre>
        </details>
      ))}
    </div>
  );
}
