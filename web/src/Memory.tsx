// 기억, framed as "제가 알고 있는 것": everything Kairos keeps about the owner. The profile by
// section, each line with where it came from (his own words, his files, a guess he confirmed,
// the PC, an earlier file) and when; lines waiting for his yes; notes by topic; the procedures
// it learned; and the journal by day. Every line can be corrected, forgotten and put back to
// an earlier version; the procedures open their editor here.

import { useCallback, useEffect, useState } from "react";
import { useAddress } from "./address";
import { AuthError, api } from "./api";
import { CardHead } from "./Cards";
import { formatDateTime } from "./format";
import { Icon } from "./icons";
import { LinesSkeleton } from "./Skeleton";
import { SkillsEditor } from "./SkillsEditor";
import { dayLabel } from "./threadView";
import type { Info, JournalEntryView, LineView, MemoryView, ProposalView, Skill, VersionView } from "./types";

/** The profile's sections, in the order the opener uses. */
export const SECTION_LABEL: Record<string, string> = {
  address: "부르는 말",
  work: "하시는 일",
  people: "사람",
  folders: "자주 쓰는 폴더",
  reports: "보고 방식",
  standing: "늘 하는 일",
  quiet: "알리지 않을 것",
  pc: "이 PC",
};

/** Where a line came from, in his words. */
export function sourceLabel(source: string): string {
  switch (source) {
    case "owner":
      return "직접 말씀하심";
    case "observed":
      return "파일에서 봄";
    case "outside":
      return "바깥에서 읽음";
    case "inferred":
      return "제 추측, 맞다고 하심";
    case "pc":
      return "이 PC에서 봄";
    case "earlier":
      return "예전 메모";
    default:
      return source;
  }
}

const ACTION_LABEL: Record<string, string> = {
  earlier: "처음 적힌 내용",
  added: "적어 둠",
  replaced: "고쳐 적음",
  edited: "직접 고치심",
  forgotten: "잊음",
  restored: "되돌림",
  cancelled: "취소하심",
  imported: "예전 파일에서 옮김",
};

const JOURNAL_KIND: Record<string, string> = { job: "일", desk: "대화 중에 한 일", decision: "확인", promise: "약속" };

const WORK_STATUS: Record<string, string> = {
  done: "완료",
  partial: "일부 완료",
  blocked: "막힘",
  needs_check: "확인 필요",
  failed: "실패",
  stopped: "멈춤",
  refused: "거절됨",
  interrupted: "중단됨",
  budget: "예산 한도",
  turn_limit: "반복 한도",
  ended: "끝남",
};
const DECISION_STATUS: Record<string, string> = {
  approved: "허용하심",
  denied: "거절하심",
  done: "실행함",
  failed: "실행 실패",
  expired: "기한 지남",
  unknown: "결과 모름",
};
const PROMISE_STATUS: Record<string, string> = {
  made: "약속함",
  kept: "지킴",
  due: "때가 됨",
  edited: "고치심",
  snoozed: "미루심",
  cancelled: "취소하심",
  changed: "지켜보던 곳이 바뀜",
};

/** How a journal entry ended, in his words. */
function journalStatus(kind: string, status: string): string {
  const labels = kind === "decision" ? DECISION_STATUS : kind === "promise" ? PROMISE_STATUS : WORK_STATUS;
  return labels[status] ?? status;
}

/** A file's name, for a path written by Windows or anything else. */
function fileName(path: string): string {
  return path.split(/[\\/]/).filter(Boolean).pop() ?? path;
}

/** `2026-11-25` as "11월 25일 수요일", read as his calendar day wherever the browser is. */
function dayName(day: string): string {
  const [year, month, date] = day.split("-").map(Number);
  return year && month && date ? dayLabel(new Date(year, month - 1, date, 12).getTime()) : day;
}

function failure(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function LineRow({ line, onChanged, onAuthError }: { line: LineView; onChanged: () => void; onAuthError: () => void }) {
  const [mode, setMode] = useState<"view" | "edit" | "history">("view");
  const [draft, setDraft] = useState(line.text);
  const [armed, setArmed] = useState(false);
  const [versions, setVersions] = useState<VersionView[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const run = (action: () => Promise<unknown>) => {
    setError(null);
    action()
      .then(() => {
        setMode("view");
        setArmed(false);
        onChanged();
      })
      .catch((reason: unknown) => {
        if (reason instanceof AuthError) onAuthError();
        else setError(failure(reason));
      });
  };
  const openHistory = () => {
    setMode("history");
    setVersions(null);
    api
      .lineHistory(line.id)
      .then(setVersions)
      .catch((reason: unknown) => (reason instanceof AuthError ? onAuthError() : setError(failure(reason))));
  };
  return (
    <li className="k-line">
      {mode === "edit" ? (
        <div className="k-line-edit">
          <textarea value={draft} onChange={(event) => setDraft(event.target.value)} rows={2} aria-label="고칠 내용" />
          <div className="k-line-acts">
            <button type="button" className="k-btn is-small is-primary" disabled={!draft.trim() || draft === line.text} onClick={() => run(() => api.editLine(line.id, draft))}>
              저장
            </button>
            <button type="button" className="k-btn is-small is-quiet" onClick={() => setMode("view")}>
              그만두기
            </button>
          </div>
        </div>
      ) : (
        <p className="k-line-text">{line.text}</p>
      )}
      <p className="k-line-meta">
        <span>{sourceLabel(line.source)}</span>
        <span className="num">{formatDateTime(line.at)}</span>
        {line.seq !== null && line.seq !== undefined && <span className="num">대화 #{line.seq}</span>}
        <span className="k-line-id num">{line.id}</span>
      </p>
      {mode === "view" && (
        <div className="k-line-acts">
          <button type="button" className="k-link" onClick={() => { setDraft(line.text); setMode("edit"); }}>
            고치기
          </button>
          <button type="button" className={armed ? "k-link is-armed" : "k-link"} onClick={() => (armed ? run(() => api.forgetLine(line.id)) : setArmed(true))}>
            {armed ? "정말 잊기" : "잊기"}
          </button>
          <button type="button" className="k-link" onClick={openHistory}>
            이력
          </button>
        </div>
      )}
      {mode === "history" && (
        <div className="k-history">
          {versions === null ? (
            <LinesSkeleton rows={2} />
          ) : (
            <ol>
              {versions.map((version) => (
                <li key={version.version}>
                  <span className="num">{formatDateTime(version.at)}</span> · {ACTION_LABEL[version.action] ?? version.action}
                  {version.source && version.action !== "edited" && ` · ${sourceLabel(version.source)}`}
                  {version.text && <q>{version.text}</q>}
                  {version.text && version.text !== line.text && (
                    <button type="button" className="k-link" onClick={() => run(() => api.restoreLine(line.id, version.version))}>
                      이 내용으로 되돌리기
                    </button>
                  )}
                </li>
              ))}
            </ol>
          )}
          <button type="button" className="k-link" onClick={() => setMode("view")}>
            닫기
          </button>
        </div>
      )}
      {error && <p className="k-error">{error}</p>}
    </li>
  );
}

function Proposals({ proposals, onChanged, onAuthError }: { proposals: ProposalView[]; onChanged: () => void; onAuthError: () => void }) {
  const [error, setError] = useState<string | null>(null);
  const answer = (id: number, accept: boolean) => {
    setError(null);
    api
      .answerProposal(id, accept)
      .then(onChanged)
      .catch((reason: unknown) => (reason instanceof AuthError ? onAuthError() : setError(failure(reason))));
  };
  return (
    <section className="k-mem-section" aria-labelledby="k-mem-proposals">
      <h2 id="k-mem-proposals" className="k-label">
        맞는지 봐 주세요 <span className="num">{proposals.length}</span>
      </h2>
      <ul className="k-proposals">
        {proposals.map((proposal) => (
          <li key={proposal.id} className="k-card k-ask">
            <CardHead chip="제안" icon="bookmark" title={SECTION_LABEL[proposal.section] ?? proposal.section} />
            <p className="k-ask-text">{proposal.text}</p>
            {proposal.why && <p className="k-line-meta">{proposal.why}</p>}
            <div className="k-acts">
              <button type="button" className="k-btn is-primary" onClick={() => answer(proposal.id, true)}>
                맞아요
              </button>
              <button type="button" className="k-btn" onClick={() => answer(proposal.id, false)}>
                틀렸어
              </button>
            </div>
          </li>
        ))}
      </ul>
      {error && <p className="k-error">{error}</p>}
    </section>
  );
}

function JournalDayRow({ day, count, onAuthError }: { day: string; count: number; onAuthError: () => void }) {
  const [entries, setEntries] = useState<JournalEntryView[] | null>(null);
  const [open, setOpen] = useState(false);
  const toggle = () => {
    setOpen((value) => !value);
    if (entries === null) {
      api
        .journal(day)
        .then(setEntries)
        .catch((reason: unknown) => (reason instanceof AuthError ? onAuthError() : setEntries([])));
    }
  };
  return (
    <li className="k-journal-day">
      <button type="button" className="k-journal-head" onClick={toggle} aria-expanded={open}>
        <span>{dayName(day)}</span>
        <small className="num">{count}건</small>
        <Icon name="chevron" size={14} />
      </button>
      {open && (
        <ul className="k-journal">
          {entries === null ? (
            <li className="k-empty">불러오는 중…</li>
          ) : (
            entries.map((entry, index) => (
              <li key={index}>
                <p>
                  <span className="k-journal-kind">{JOURNAL_KIND[entry.kind] ?? entry.kind}</span> {entry.title}
                  {entry.status && <small> · {journalStatus(entry.kind, entry.status)}</small>}
                </p>
                {entry.did && <p className="k-line-meta">{entry.did}</p>}
                {entry.files.length > 0 && (
                  <ul className="k-journal-files">
                    {entry.files.map((file) => (
                      <li key={file} title={file}>
                        {fileName(file)}
                      </li>
                    ))}
                  </ul>
                )}
              </li>
            ))
          )}
        </ul>
      )}
    </li>
  );
}

export function Memory({ info, onAuthError }: { info: Info | null; onAuthError: () => void }) {
  const address = useAddress();
  const [view, setView] = useState<MemoryView | null>(null);
  const [skills, setSkills] = useState<Skill[] | null>(null);
  const [editingSkills, setEditingSkills] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(() => {
    const fail = (reason: unknown) => {
      if (reason instanceof AuthError) onAuthError();
      else setError(failure(reason));
    };
    api.memory().then(setView).catch(fail);
    api.skills().then(setSkills).catch(fail);
  }, [onAuthError]);
  useEffect(load, [load]);

  if (editingSkills && info) {
    return (
      <div className="k-page">
        <header className="k-page-head k-section-head">
          <h1>배운 방법 고치기</h1>
          <button type="button" className="k-btn is-small" onClick={() => { setEditingSkills(false); load(); }}>
            기억으로 돌아가기
          </button>
        </header>
        <SkillsEditor info={info} onAuthError={onAuthError} />
      </div>
    );
  }

  const profile = view?.profile ?? [];
  const notes = view?.notes ?? [];
  const topics = [...new Set(notes.map((note) => note.topic ?? "general"))];
  const empty = view !== null && skills !== null && profile.length === 0 && notes.length === 0 && skills.length === 0 && view.days.length === 0;
  return (
    <div className="k-page">
      <header className="k-page-head">
        <h1>제가 알고 있는 것</h1>
        <p>적어 둔 것마다 어디서 알게 됐는지 적혀 있어요. 틀린 건 고치거나 잊게 해 주세요.</p>
      </header>
      {error && <p className="k-error">{error}</p>}
      {view && !view.on && <p className="k-brief">기억은 지금 꺼져 있어요. 아래 내용은 일할 때 읽지 않아요.</p>}
      {empty && (
        <div className="k-empty-note is-memory">
          <b>아직 적어 둔 게 없어요.</b>
          <span>부르는 이름, 하시는 일, 보고 방식처럼 알려 주시면 출처와 함께 여기 적어 둘게요.</span>
          <small>“보고는 짧게, 숫자는 표로 해 줘”처럼 말해 보세요.</small>
        </div>
      )}

      {view && view.proposals.length > 0 && <Proposals proposals={view.proposals} onChanged={load} onAuthError={onAuthError} />}

      {!empty && (
        <section className="k-mem-section" aria-labelledby="k-mem-profile">
          <div className="k-section-head">
            <h2 id="k-mem-profile" className="k-label">
              {address}에 대해 {view && <span className="num">{profile.length}</span>}
            </h2>
            {view && profile.length > 0 && (
              <small className="k-meta num" title="세션마다 처음에 읽는 분량이에요">
                {Math.min(100, Math.round((view.tokens / view.max_tokens) * 100))}% 찼어요
              </small>
            )}
          </div>
          {view === null ? (
            <LinesSkeleton rows={2} />
          ) : profile.length === 0 ? (
            <p className="k-empty">아직 없어요. 하시는 일, 자주 연락하는 사람, 보고 방식 같은 걸 말씀해 주시면 적어 둘게요.</p>
          ) : (
            Object.keys(SECTION_LABEL)
              .filter((section) => profile.some((line) => line.section === section))
              .map((section) => (
                <article key={section} className="k-mem">
                  <header className="k-mem-head">
                    <h3>{SECTION_LABEL[section]}</h3>
                  </header>
                  <ul className="k-lines">
                    {profile
                      .filter((line) => line.section === section)
                      .map((line) => (
                        <LineRow key={`${line.id}-${line.at}`} line={line} onChanged={load} onAuthError={onAuthError} />
                      ))}
                  </ul>
                </article>
              ))
          )}
        </section>
      )}

      {!empty && (
        <section className="k-mem-section" aria-labelledby="k-mem-notes">
          <h2 id="k-mem-notes" className="k-label">
            메모 {view && <span className="num">{notes.length}</span>}
          </h2>
          {view === null ? (
            <LinesSkeleton rows={2} />
          ) : notes.length === 0 ? (
            <p className="k-empty">적어 둔 메모가 없어요.</p>
          ) : (
            topics.map((topic) => (
              <article key={topic} className="k-mem">
                <header className="k-mem-head">
                  <h3>{topic === "general" ? "그 밖의 메모" : topic}</h3>
                </header>
                <ul className="k-lines">
                  {notes
                    .filter((note) => (note.topic ?? "general") === topic)
                    .map((note) => (
                      <LineRow key={`${note.id}-${note.at}`} line={note} onChanged={load} onAuthError={onAuthError} />
                    ))}
                </ul>
              </article>
            ))
          )}
        </section>
      )}

      <section className="k-mem-section" aria-labelledby="k-mem-skills">
        <div className="k-section-head">
          <h2 id="k-mem-skills" className="k-label">
            배운 방법 {skills && <span className="num">{skills.length}</span>}
          </h2>
          <button type="button" className="k-link" onClick={() => setEditingSkills(true)}>
            배운 방법 고치기
          </button>
        </div>
        {skills === null ? (
          <LinesSkeleton rows={2} />
        ) : skills.length === 0 ? (
          !empty && <p className="k-empty">아직 배운 방법이 없어요.</p>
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

      {!empty && (
        <section className="k-mem-section" aria-labelledby="k-mem-journal">
          <h2 id="k-mem-journal" className="k-label">
            일지 {view && <span className="num">{view.days.length}일</span>}
          </h2>
          {view === null ? (
            <LinesSkeleton rows={2} />
          ) : view.days.length === 0 ? (
            <p className="k-empty">아직 끝낸 일이 없어요. 일과 확인, 약속이 끝날 때마다 여기에 적혀요.</p>
          ) : (
            <ul className="k-journal-days">
              {view.days.map((day) => (
                <JournalDayRow key={day.day} day={day.day} count={day.count} onAuthError={onAuthError} />
              ))}
            </ul>
          )}
        </section>
      )}
    </div>
  );
}
