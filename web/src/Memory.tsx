// 기억, framed as "제가 알고 있는 것": the notes Kairos keeps and the procedures it learned,
// read from the memory and skills the server already has. Editing opens the existing editors
// in the drawer, which keep each change's history.

import { useEffect, useState } from "react";
import { AuthError, api } from "./api";
import { formatDateTime } from "./format";
import { Icon } from "./icons";
import type { Info, MemoryFile, Skill } from "./types";

interface Note {
  file: MemoryFile;
  lines: { text: string; heading: boolean }[];
}

/** A memory file's lines as plain sentences: list marks and heading marks removed. */
export function noteLines(text: string, title: string): Note["lines"] {
  const lines: Note["lines"] = [];
  let fenced = false;
  for (const raw of text.split("\n")) {
    if (raw.trim().startsWith("```")) {
      fenced = !fenced;
      continue;
    }
    if (fenced) continue;
    const heading = /^\s*#{1,6}\s+/.test(raw);
    const clean = raw
      .replace(/^\s*#{1,6}\s+/, "")
      .replace(/^\s*(?:[-*+]|\d+[.)])\s+/, "")
      .replace(/^\s*>\s?/, "")
      .replace(/\*\*(.+?)\*\*/g, "$1")
      .replace(/`([^`]+)`/g, "$1")
      .trim();
    if (!clean) continue;
    if (heading && clean.replace(/\s/g, "") === title.replace(/\s/g, "")) continue;
    lines.push({ text: clean, heading });
  }
  return lines;
}

/** "업무/보고서-양식.md" reads as "업무 › 보고서 양식". */
export function noteTitle(path: string): string {
  return path
    .replace(/\.md$/i, "")
    .split("/")
    .map((part) => part.replace(/[-_]+/g, " ").trim())
    .join(" › ");
}

const SHOWN = 6;

function NoteCard({ note, onEdit }: { note: Note; onEdit: () => void }) {
  const [all, setAll] = useState(false);
  const title = noteTitle(note.file.path);
  const lines = all ? note.lines : note.lines.slice(0, SHOWN);
  return (
    <article className="k-mem">
      <header className="k-mem-head">
        <h3>{title}</h3>
        <button type="button" className="k-icon-btn" onClick={onEdit} aria-label={`${title} 고치기`} title="고치기">
          <Icon name="pencil" size={16} />
        </button>
      </header>
      {lines.length === 0 ? (
        <p className="k-empty">비어 있어요.</p>
      ) : (
        <ul>
          {lines.map((line, index) => (
            <li key={index} className={line.heading ? "is-heading" : ""}>
              {line.text}
            </li>
          ))}
        </ul>
      )}
      <footer className="k-mem-foot">
        {note.file.updated && <span className="num">{formatDateTime(note.file.updated)}</span>}
        {note.lines.length > SHOWN && (
          <button type="button" className="k-link" onClick={() => setAll((value) => !value)}>
            {all ? "접기" : `${note.lines.length - SHOWN}줄 더 보기`}
          </button>
        )}
      </footer>
    </article>
  );
}

export function Memory({ info, onAuthError, onEdit }: { info: Info | null; onAuthError: () => void; onEdit: (what: "memory" | "skills") => void }) {
  const [notes, setNotes] = useState<Note[] | null>(null);
  const [skills, setSkills] = useState<Skill[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let live = true;
    const fail = (failure: unknown) => {
      if (failure instanceof AuthError) onAuthError();
      else if (live) setError(failure instanceof Error ? failure.message : String(failure));
    };
    api
      .memory()
      .then(async (list) => {
        const files = list.files.slice(0, 30);
        const texts = await Promise.all(files.map((file) => api.memoryFile(file.path).catch(() => null)));
        if (!live) return;
        setNotes(
          files.map((file, index) => ({
            file,
            lines: noteLines(texts[index]?.text ?? "", noteTitle(file.path).split(" › ").pop() ?? ""),
          })),
        );
      })
      .catch(fail);
    api
      .skills()
      .then((list) => live && setSkills(list))
      .catch(fail);
    return () => {
      live = false;
    };
  }, [onAuthError]);

  const empty = notes !== null && skills !== null && notes.length === 0 && skills.length === 0;
  return (
    <div className="k-page">
      <header className="k-page-head">
        <h1>제가 알고 있는 것</h1>
        <p>일할 때 참고하는 메모와 배운 방법이에요. 틀린 게 있으면 고쳐 주세요.</p>
      </header>
      {error && <p className="k-error">{error}</p>}
      {info && !info.memory && <p className="k-brief">기억은 지금 꺼져 있어요. 아래 메모는 일할 때 읽지 않아요.</p>}
      {empty && <p className="k-brief">아직 적어 둔 게 없어요.</p>}

      <section className="k-mem-section" aria-labelledby="k-mem-notes">
        <div className="k-section-head">
          <h2 id="k-mem-notes" className="k-label">
            메모 {notes && <span className="num">{notes.length}</span>}
          </h2>
          <button type="button" className="k-link" onClick={() => onEdit("memory")}>
            메모 고치기
          </button>
        </div>
        {notes === null ? (
          <p className="k-empty">불러오는 중…</p>
        ) : notes.length === 0 ? (
          <p className="k-empty">적어 둔 메모가 없어요.</p>
        ) : (
          <div className="k-mem-grid">
            {notes.map((note) => (
              <NoteCard key={note.file.path} note={note} onEdit={() => onEdit("memory")} />
            ))}
          </div>
        )}
      </section>

      <section className="k-mem-section" aria-labelledby="k-mem-skills">
        <div className="k-section-head">
          <h2 id="k-mem-skills" className="k-label">
            배운 방법 {skills && <span className="num">{skills.length}</span>}
          </h2>
          <button type="button" className="k-link" onClick={() => onEdit("skills")}>
            배운 방법 고치기
          </button>
        </div>
        {skills === null ? (
          <p className="k-empty">불러오는 중…</p>
        ) : skills.length === 0 ? (
          <p className="k-empty">아직 배운 방법이 없어요.</p>
        ) : (
          <ul className="k-skill-list">
            {skills.map((skill) => (
              <li key={skill.name}>
                <p>{skill.description}</p>
                <small className="num">{formatDateTime(skill.updated)}</small>
              </li>
            ))}
          </ul>
        )}
      </section>
    </div>
  );
}
