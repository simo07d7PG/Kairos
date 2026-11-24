// 스킬 가져오기: shows everything an uploaded .zip or SKILL.md holds before anything is saved.
// Imported skills are instructions every later task trusts, so the full text is on screen and each
// skill is confirmed on its own, with a choice for names that already exist.

import { useEffect, useMemo, useRef, useState } from "react";
import { AuthError, api } from "./api";
import { formatSize } from "./format";
import { Icon } from "./icons";
import type { ImportPreview, ImportResult, ImportSkill } from "./types";

type Action = "import" | "skip" | "overwrite" | "rename";

interface Choice {
  action: Action;
  newName: string;
}

const NAME_PATTERN = /^[a-z0-9]+(-[a-z0-9]+)*$/;

function suggestName(name: string, taken: Set<string>): string {
  for (let n = 2; n < 100; n++) {
    const candidate = `${name}-${n}`.slice(0, 64);
    if (!taken.has(candidate)) return candidate;
  }
  return "";
}

/** Why a new name cannot be used, or null. */
function nameProblem(name: string, taken: Set<string>): string | null {
  const text = name.trim();
  if (text === "") return "새 이름을 입력하세요.";
  if (text.length > 64 || !NAME_PATTERN.test(text)) return "영문 소문자, 숫자, 하이픈(-)만 쓸 수 있습니다.";
  if (taken.has(text)) return "이미 있는 이름입니다.";
  return null;
}

export function SkillImportDialog({
  preview,
  existing,
  onDone,
  onClose,
  onAuthError,
}: {
  preview: ImportPreview;
  /** Names of the skills that exist now. */
  existing: string[];
  onDone: (result: ImportResult) => void;
  onClose: () => void;
  onAuthError: () => void;
}) {
  const dialog = useRef<HTMLDivElement>(null);
  const taken = useMemo(() => new Set([...existing, ...preview.skills.map((s) => s.name)]), [existing, preview.skills]);
  const [choices, setChoices] = useState<Record<string, Choice>>(() =>
    Object.fromEntries(
      preview.skills.map((skill) => [
        skill.name,
        { action: skill.error ? "skip" : skill.conflict ? "skip" : "import", newName: suggestName(skill.name, new Set([...existing, ...preview.skills.map((s) => s.name)])) } satisfies Choice,
      ]),
    ),
  );
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    }
    window.addEventListener("keydown", onKey, true);
    dialog.current?.focus();
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  const importable = preview.skills.filter((skill) => !skill.error);
  const wanted = importable.filter((skill) => (choices[skill.name]?.action ?? "skip") !== "skip");
  const blocked = wanted.some((skill) => {
    const choice = choices[skill.name];
    return choice?.action === "rename" && nameProblem(choice.newName, taken) !== null;
  });

  function choose(name: string, change: Partial<Choice>) {
    setChoices((current) => ({ ...current, [name]: { ...(current[name] as Choice), ...change } }));
  }

  async function confirm() {
    if (busy || blocked || wanted.length === 0) return;
    setBusy(true);
    setError(null);
    try {
      const decisions = importable.map((skill) => {
        const choice = choices[skill.name] as Choice;
        return {
          name: skill.name,
          action: choice.action,
          new_name: choice.action === "rename" ? choice.newName.trim() : null,
        };
      });
      onDone(await api.importSkills({ id: preview.id, decisions }));
    } catch (err) {
      if (err instanceof AuthError) onAuthError();
      else setError(err instanceof Error ? err.message : String(err));
      setBusy(false);
    }
  }

  return (
    <div className="overlay" onMouseDown={(event) => event.target === event.currentTarget && onClose()}>
      <div
        className="dialog import-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="import-title"
        tabIndex={-1}
        ref={dialog}
      >
        <h2 id="import-title">스킬 가져오기</h2>
        <p className="hint">
          <code>{preview.source}</code>에서 스킬 {preview.skills.length}개를 찾았습니다. 가져온 스킬은 이후 모든 업무가 믿고 따르는 지침이 되므로,
          아래 내용을 끝까지 읽고 믿을 수 있는 것만 가져오세요. 아직 아무것도 저장하지 않았습니다.
        </p>

        {preview.skipped.length > 0 && (
          <details className="import-skipped" open>
            <summary>
              <Icon name="shield" size={14} /> 가져오지 않는 항목 {preview.skipped.length}개
            </summary>
            <ul>
              {preview.skipped.map((item, index) => (
                <li key={index}>
                  <code>{item.path}</code>
                  <span>{item.reason}</span>
                </li>
              ))}
            </ul>
          </details>
        )}

        <ul className="import-list">
          {preview.skills.map((skill) => (
            <ImportCard
              key={skill.name}
              skill={skill}
              choice={choices[skill.name] as Choice}
              taken={taken}
              onChoose={(change) => choose(skill.name, change)}
            />
          ))}
        </ul>

        {error && (
          <p className="banner bad" role="alert">
            {error}
          </p>
        )}
        <div className="dialog-actions">
          <span className="grow" />
          <button type="button" className="secondary" onClick={onClose}>
            취소
          </button>
          <button type="button" className="primary" disabled={busy || blocked || wanted.length === 0} onClick={() => void confirm()}>
            {wanted.length > 0 ? `${wanted.length}개 가져오기` : "가져오기"}
          </button>
        </div>
      </div>
    </div>
  );
}

function ImportCard({
  skill,
  choice,
  taken,
  onChoose,
}: {
  skill: ImportSkill;
  choice: Choice;
  taken: Set<string>;
  onChoose: (change: Partial<Choice>) => void;
}) {
  const problem = choice.action === "rename" ? nameProblem(choice.newName, taken) : null;
  return (
    <li className={`import-skill ${skill.error ? "invalid" : ""}`}>
      <div className="import-head">
        <span className="library-name">{skill.name}</span>
        {skill.error ? (
          <span className="chip bad">가져올 수 없음</span>
        ) : skill.conflict ? (
          <span className="chip attention">같은 이름이 이미 있음</span>
        ) : (
          <span className="chip good">새 스킬</span>
        )}
      </div>
      {skill.error ? (
        <p className="banner bad">{skill.error}</p>
      ) : (
        <>
          <p className="import-desc">{skill.description}</p>
          {skill.warnings.map((warning) => (
            <p key={warning} className="import-warning">
              <Icon name="info" size={13} /> {warning}
            </p>
          ))}
          <details className="import-body" open>
            <summary>지시문 전체 ({skill.content.length.toLocaleString("ko-KR")}자)</summary>
            <pre className="import-text" tabIndex={0}>
              {skill.content}
            </pre>
          </details>
          {skill.files.map((file) => (
            <details key={file.path} className="import-body">
              <summary>
                보조 파일 <code>{file.path}</code> ({formatSize(file.size)})
              </summary>
              <pre className="import-text" tabIndex={0}>
                {file.text}
              </pre>
            </details>
          ))}
          {skill.conflict ? (
            <fieldset className="import-choice">
              <legend>같은 이름의 스킬이 있습니다</legend>
              <label>
                <input type="radio" name={`c-${skill.name}`} checked={choice.action === "skip"} onChange={() => onChoose({ action: "skip" })} /> 건너뛰기
              </label>
              <label>
                <input type="radio" name={`c-${skill.name}`} checked={choice.action === "overwrite"} onChange={() => onChoose({ action: "overwrite" })} /> 덮어쓰기
              </label>
              <label>
                <input type="radio" name={`c-${skill.name}`} checked={choice.action === "rename"} onChange={() => onChoose({ action: "rename" })} /> 새 이름으로
              </label>
              {choice.action === "overwrite" && (
                <p className="hint">기존 스킬의 내용과 보조 파일이 바뀝니다. 이전 내용은 변경 기록에서 되돌릴 수 있습니다.</p>
              )}
              {choice.action === "rename" && (
                <div className="import-rename">
                  <input
                    aria-label="새 이름"
                    value={choice.newName}
                    maxLength={64}
                    spellCheck={false}
                    aria-invalid={problem !== null || undefined}
                    onChange={(event) => onChoose({ newName: event.target.value })}
                  />
                  {problem && <span className="bad-text">{problem}</span>}
                </div>
              )}
            </fieldset>
          ) : (
            <label className="import-choice inline">
              <input type="checkbox" checked={choice.action === "import"} onChange={(event) => onChoose({ action: event.target.checked ? "import" : "skip" })} />
              이 스킬 가져오기
            </label>
          )}
        </>
      )}
    </li>
  );
}
