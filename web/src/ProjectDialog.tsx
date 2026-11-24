import { useEffect, useRef, useState, type FormEvent } from "react";
import { AuthError, api } from "./api";
import { Icon } from "./icons";
import type { Info, Project } from "./types";

/** Longest project instructions; the server enforces the same cap. */
export const MAX_INSTRUCTIONS = 4000;

interface Props {
  /** The project being edited, or null to create one. */
  project: Project | null;
  info: Info | null;
  onSaved: (project: Project) => void;
  onDeleted: (id: string) => void;
  onAuthError: () => void;
  onClose: () => void;
}

export function ProjectDialog({ project, info, onSaved, onDeleted, onAuthError, onClose }: Props) {
  const [name, setName] = useState(project?.name ?? "");
  const [workdir, setWorkdir] = useState(project?.workdir ?? "");
  const [instructions, setInstructions] = useState(project?.instructions ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const dialog = useRef<HTMLFormElement>(null);

  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    }
    window.addEventListener("keydown", onKey, true);
    dialog.current?.querySelector<HTMLInputElement>("input")?.focus();
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  function fail(err: unknown) {
    if (err instanceof AuthError) onAuthError();
    else setError(err instanceof Error ? err.message : String(err));
  }

  async function submit(event: FormEvent) {
    event.preventDefault();
    if (busy) return;
    if (!name.trim()) {
      setError("프로젝트 이름을 입력하세요.");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const body = { name, workdir, instructions };
      onSaved(project ? await api.updateProject(project.id, body) : await api.createProject(body));
    } catch (err) {
      fail(err);
      setBusy(false);
    }
  }

  async function remove() {
    if (!project || busy) return;
    if (!window.confirm("이 프로젝트를 삭제할까요? 안에 있던 대화는 지워지지 않고 '프로젝트 없음'이 됩니다.")) return;
    setBusy(true);
    try {
      await api.deleteProject(project.id);
      onDeleted(project.id);
    } catch (err) {
      fail(err);
      setBusy(false);
    }
  }

  async function pickFolder() {
    try {
      const { path } = await api.pickFolder(workdir.trim() || info?.default_workdir || null);
      if (path) setWorkdir(path);
    } catch (err) {
      fail(err);
    }
  }

  return (
    <div className="overlay" onMouseDown={(event) => event.target === event.currentTarget && onClose()}>
      <form
        className="dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="project-title"
        ref={dialog}
        onSubmit={(event) => void submit(event)}
      >
        <h2 id="project-title">{project ? "프로젝트 설정" : "새 프로젝트"}</h2>
        <p className="hint">프로젝트는 대화를 묶는 이름표입니다. 기본 폴더와 지침을 정해 두면 새 대화에 적용됩니다.</p>

        <label className="field">
          <span className="label">이름</span>
          <input value={name} maxLength={60} onChange={(event) => setName(event.target.value)} placeholder="예: 세금 신고 2026" />
        </label>

        <div className="field">
          <label className="label" htmlFor="project-folder">
            기본 작업 폴더 (선택)
          </label>
          <div className="folder-input">
            <input
              id="project-folder"
              value={workdir}
              onChange={(event) => setWorkdir(event.target.value)}
              placeholder="비워 두면 기본 폴더를 씁니다"
              spellCheck={false}
            />
            {info?.folder_dialog && (
              <button type="button" className="secondary compact" onClick={() => void pickFolder()}>
                <Icon name="folder" size={15} /> 선택
              </button>
            )}
          </div>
        </div>

        <div className="field">
          <label className="label" htmlFor="project-instructions">
            지침 (선택)
          </label>
          <textarea
            id="project-instructions"
            value={instructions}
            maxLength={MAX_INSTRUCTIONS}
            rows={6}
            onChange={(event) => setInstructions(event.target.value)}
            placeholder="예: 항상 존댓말로 답하고, 금액은 원 단위로 적어 줘."
          />
          <span className="hint counter">
            {instructions.length.toLocaleString("ko-KR")} / {MAX_INSTRUCTIONS.toLocaleString("ko-KR")}자
          </span>
          <p className="hint">
            지침은 대화를 시작할 때 읽어 갑니다. 나중에 고치면 이미 시작한 대화에는 적용되지 않고 새 대화부터 적용됩니다.
          </p>
        </div>

        {error && (
          <p className="banner bad" role="alert">
            {error}
          </p>
        )}
        <div className="dialog-actions">
          {project && (
            <button type="button" className="secondary danger" onClick={() => void remove()} disabled={busy}>
              삭제
            </button>
          )}
          <span className="grow" />
          <button type="button" className="secondary" onClick={onClose}>
            취소
          </button>
          <button type="submit" className="primary" disabled={busy || !name.trim()}>
            {project ? "저장" : "만들기"}
          </button>
        </div>
      </form>
    </div>
  );
}
