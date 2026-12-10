// What the screens derive from the server's thread: the messages in order with their real
// times, what waits on the owner, the job lane, and the day's ledger. Every time shown comes
// from the entry itself, so work done while the window was closed shows when it happened.

import { STATUS_LABEL } from "./format";
import { planProgress, type PlanProgress } from "./plan";
import { apply, emptyTimeline, type Item } from "./timeline";
import type {
  AttachmentInfo,
  ExtensionPreview,
  FollowUpView,
  JobView,
  PendingView,
  Remember,
  ReportView,
  ReviewLine,
  RuleOffer,
  Status,
  SuggestionView,
  TaskEvent,
  ThreadEntry,
  ThreadState,
  UndoRef,
  UndoView,
} from "./types";

export function atMs(at: string): number {
  const ms = Date.parse(at);
  return Number.isNaN(ms) ? 0 : ms;
}

export function dayKey(ms: number): string {
  const date = new Date(ms);
  return `${date.getFullYear()}-${date.getMonth() + 1}-${date.getDate()}`;
}

const WEEKDAY = ["일", "월", "화", "수", "목", "금", "토"];

/** "11월 25일 수요일", with the year when it is not this one. */
export function dayLabel(ms: number, now = Date.now()): string {
  const date = new Date(ms);
  const year = date.getFullYear() === new Date(now).getFullYear() ? "" : `${date.getFullYear()}년 `;
  return `${year}${date.getMonth() + 1}월 ${date.getDate()}일 ${WEEKDAY[date.getDay()]}요일`;
}

export function clock(ms: number): string {
  const date = new Date(ms);
  return `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
}

/** The first line of a text, short enough for a card title. */
export function headline(text: string, max = 44): string {
  const line = text.split("\n").find((part) => part.trim() !== "")?.trim() ?? "";
  if (!line) return "맡긴 일";
  return line.length > max ? `${line.slice(0, max - 1).trimEnd()}…` : line;
}

// ---------------------------------------------------------------------------------------
// Messages.

/** How the owner answered a card. */
export interface Resolution {
  approved: boolean | null;
  remember: Remember | null;
  answer: string | null;
  /** `card` or `typed`. */
  by: string | null;
  /** The grant he gave with it. */
  grant: string | null;
  at: number;
}

/** Where a decision went after his answer: `executing`, `done`, `failed`, `expired`,
 *  `superseded` or `unknown`, with what the act said. */
export interface DecisionState {
  state: string;
  result: string | null;
  at: number;
}

/** One proposed step, with his answer once he gave it (`do`, `later`, `stop`). */
export interface SuggestionItem extends SuggestionView {
  answer: string | null;
}

/** A report's undo: what it recorded, and how 되돌리기 went once pressed. */
export interface UndoInfo {
  ref: UndoRef;
  done: { view: UndoView; at: number } | null;
}

interface Base {
  key: string;
  seq: number;
  at: number;
}

/** What a job says in the thread is labelled with the job. */
interface FromJob {
  job: string | null;
  jobTitle: string | null;
}

export type Message =
  | (Base & { kind: "owner"; text: string; attachments: AttachmentInfo[] })
  | (Base & { kind: "desk"; items: Item[]; finished: boolean; undo: UndoInfo | null })
  | (Base & { kind: "job"; job: string; title: string })
  | (Base & { kind: "jobline"; job: string; title: string; state: string })
  | (Base &
      FromJob & {
        kind: "approval";
        id: number;
        action: string;
        reasons: string[];
        offer: RuleOffer | null;
        /** `outward`, `irreversible`, ... (none on cards of earlier versions). */
        effect: string | null;
        /** The exact call the card is drawn from. */
        tool: string | null;
        input: unknown;
        /** What a recognisable act is about to do, as a sentence and as a noun phrase. */
        headline: string | null;
        noun: string | null;
        grantable: boolean;
        expiresAt: number | null;
        resolved: Resolution | null;
        decision: DecisionState | null;
      })
  | (Base & FromJob & { kind: "question"; id: number; question: string; resolved: Resolution | null })
  | (Base & {
      kind: "report";
      job: string;
      title: string;
      status: Status;
      message: string;
      report: ReportView | null;
      reason: string | null;
      undo: UndoInfo | null;
      reviewed: boolean;
    })
  | (Base & FromJob & { kind: "note"; title: string; body: string })
  | (Base & {
      kind: "promise";
      id: number;
      /** `made`, `edited`, `snoozed`, `cancelled`, `due`, `changed` or `kept`. */
      action: string;
      what: string;
      by: "owner" | "kairos";
      next: number | null;
      every: string | null;
      watch: string | null;
      /** `due`: the time it was set for, and whether the app was off then. */
      setFor: number | null;
      missed: boolean;
      change: string | null;
    })
  | (Base & { kind: "returned"; ended: number; waiting: number; due: number; held: number; kept: number; newFiles: number; calendar: boolean })
  | (Base &
      FromJob & {
        kind: "remembered";
        /** `P3` or `N12`. */
        id: string;
        /** `added` or `replaced` by Kairos; `cancelled`, `edited` or `forgotten` by him. */
        action: string;
        by: "owner" | "kairos";
        text: string;
        before: string | null;
        source: string;
        section: string | null;
        topic: string | null;
        /** He took it back afterwards. */
        cancelled: boolean;
      })
  | (Base & { kind: "proposal"; id: number; section: string; text: string; why: string; answer: { accepted: boolean; line: string | null } | null })
  /** Next steps Kairos proposes; `plan` is the day's plan at his first return. */
  | (Base & { kind: "suggestions"; id: number; plan: boolean; items: SuggestionItem[] })
  | (Base &
      FromJob & {
        kind: "goal";
        id: number;
        /** `added`, `updated`, `done`, `dropped` by Kairos; `cancelled`, `closed` by him; `ended`. */
        action: string;
        by: "owner" | "kairos";
        text: string;
        horizon: string;
        until: string | null;
        /** He took it back or closed it afterwards. */
        closed: boolean;
      })
  | (Base & FromJob & { kind: "skill"; id: number; name: string; description: string; content: string; turns: number; replaces: boolean; answer: boolean | null })
  | (Base & {
      kind: "extension";
      /** The draft's number (`XD-n`). */
      id: number;
      /** `panel`, `automation` or `skill`. */
      what: string;
      name: string;
      why: string;
      /** Drafted after reading outside content. */
      outside: boolean;
      /** The extension it would change, and its name. */
      replaces: number | null;
      replacesName: string | null;
      preview: ExtensionPreview;
      /** `added`, `dismissed` or `revised`; none while it waits. */
      answer: string | null;
      /** The extension it became. */
      extension: number | null;
    })
  | (Base & { kind: "review"; lines: ReviewLine[]; cannotSee: string[] })
  | (Base & { kind: "offer"; offer: string })
  | (Base & {
      kind: "addressed";
      before: string;
      after: string;
      by: "owner" | "kairos";
      /** The latest change, the one a 되돌리기 can still take back. */
      current: boolean;
    })
  | (Base & { kind: "model"; name: string; chosen: boolean })
  | (Base & FromJob & { kind: "tamper"; id: number; fileKind: string; files: string[]; canRestore: boolean; outcome: "kept" | "restored" | null });

/** Events of the desk that belong to its turn (its words and steps). */
function deskStep(event: TaskEvent): boolean {
  switch (event.type) {
    case "text":
    case "thinking":
    case "tool_started":
    case "tool_finished":
    case "server_tool":
    case "waiting":
    case "plan":
    case "files_changed":
    case "screenshot":
    case "auto_approved":
    case "finished":
      return true;
    default:
      return false;
  }
}

/** The thread as messages, oldest first. */
export function messagesOf(entries: readonly ThreadEntry[]): Message[] {
  const titles = new Map<string, string>();
  const resolved = new Map<number, Resolution>();
  const decisions = new Map<number, DecisionState>();
  const tampers = new Map<number, "kept" | "restored">();
  const undone = new Map<string, { view: UndoView; at: number }>();
  const reviewed = new Set<string>();
  const proposals = new Map<number, { accepted: boolean; line: string | null }>();
  const drafts = new Map<number, boolean>();
  const built = new Map<number, { answer: string; extension: number | null }>();
  // His answer to each proposed step, by the step.
  const suggested = new Map<number, string>();
  // The newest change he made to a goal, by its seq: Kairos's card for it then reads as past.
  const goalClosedAfter = new Map<number, number>();
  // The newest change he made to a line, by its seq: a 취소 after Kairos kept it takes it back.
  const cancelledAfter = new Map<string, number>();
  let lastAddressed = -1;
  for (const entry of entries) {
    const event = entry.event;
    const at = atMs(entry.at);
    if (event.type === "job") titles.set(event.job, event.title);
    else if (event.type === "approval_resolved")
      resolved.set(event.id, {
        approved: event.approved,
        remember: event.remember ?? null,
        answer: null,
        by: event.by ?? null,
        grant: event.grant ?? null,
        at,
      });
    else if (event.type === "question_answered")
      resolved.set(event.id, { approved: null, remember: null, answer: event.answer, by: null, grant: null, at });
    else if (event.type === "decision") decisions.set(event.id, { state: event.state, result: event.result ?? null, at });
    else if (event.type === "tamper_resolved") tampers.set(event.id, event.outcome === "restored" ? "restored" : "kept");
    else if (event.type === "undone") undone.set(event.key, { view: event.report, at });
    else if (event.type === "reviewed") reviewed.add(event.job);
    else if (event.type === "proposal_resolved") proposals.set(event.id, { accepted: event.accepted, line: event.line ?? null });
    else if (event.type === "skill_draft_resolved") drafts.set(event.id, event.saved);
    else if (event.type === "extension_draft_resolved") built.set(event.id, { answer: event.answer, extension: event.extension ?? null });
    else if (event.type === "suggestion_answered") suggested.set(event.id, event.answer);
    else if (event.type === "goal" && entry.from === "owner") goalClosedAfter.set(event.id, entry.seq);
    else if (event.type === "remembered" && entry.from === "owner" && event.action === "cancelled") cancelledAfter.set(event.id, entry.seq);
    else if (event.type === "addressed") lastAddressed = entry.seq;
  }
  const undoOf = (ref: UndoRef | null | undefined): UndoInfo | null => (ref ? { ref, done: undone.get(ref.key) ?? null } : null);

  const out: Message[] = [];
  let turn: { key: string; seq: number; at: number } | null = null;
  let timeline = emptyTimeline;
  let turnUndo: UndoInfo | null = null;
  // What comes while the desk is mid-turn (the job it just started, his next words) is shown
  // after that turn, so a turn is never cut in two.
  let held: ThreadEntry[] = [];
  const close = (finished: boolean) => {
    if (turn) out.push({ kind: "desk", key: turn.key, seq: turn.seq, at: turn.at, items: timeline.items, finished, undo: turnUndo });
    turn = null;
    turnUndo = null;
    timeline = emptyTimeline;
    const later = held;
    held = [];
    for (const entry of later) other(entry);
  };

  const other = (entry: ThreadEntry) => {
    const event = entry.event;
    const at = atMs(entry.at);
    const base = { key: `e${entry.seq}`, seq: entry.seq, at };
    const job = entry.job ?? null;
    const jobTitle = job ? (titles.get(job) ?? null) : null;
    switch (event.type) {
      case "user_message":
        if (entry.from === "owner") out.push({ ...base, kind: "owner", text: event.text, attachments: event.attachments ?? [] });
        break;
      case "job":
        if (event.state === "queued") out.push({ ...base, kind: "job", job: event.job, title: event.title });
        else if (["started", "resumed", "told", "pausing", "paused"].includes(event.state))
          out.push({ ...base, kind: "jobline", job: event.job, title: event.title, state: event.state });
        break;
      case "approval_requested":
        out.push({
          ...base,
          kind: "approval",
          job,
          jobTitle,
          id: event.id,
          action: event.action,
          reasons: event.reasons,
          offer: event.offer ?? null,
          effect: event.effect ?? null,
          tool: event.tool ?? null,
          input: event.input ?? null,
          headline: event.headline ?? null,
          noun: event.noun ?? null,
          grantable: event.grantable ?? false,
          expiresAt: event.expires_at ? atMs(event.expires_at) : null,
          resolved: resolved.get(event.id) ?? null,
          decision: decisions.get(event.id) ?? null,
        });
        break;
      case "question_asked":
        out.push({ ...base, kind: "question", job, jobTitle, id: event.id, question: event.question, resolved: resolved.get(event.id) ?? null });
        break;
      case "finished":
        if (job)
          out.push({
            ...base,
            kind: "report",
            job,
            title: jobTitle ?? "맡은 일",
            status: event.status,
            message: event.message,
            report: event.report ?? null,
            reason: event.reason ?? null,
            undo: undoOf(event.undo),
            reviewed: reviewed.has(job),
          });
        break;
      case "notice":
        out.push({ ...base, kind: "note", job, jobTitle, title: event.title, body: event.body });
        break;
      case "promise":
        out.push({
          ...base,
          kind: "promise",
          id: event.id,
          action: event.action,
          what: event.what,
          by: entry.from === "owner" ? "owner" : "kairos",
          next: event.next ? atMs(event.next) : null,
          every: event.every ?? null,
          watch: event.watch ?? null,
          setFor: event.at ? atMs(event.at) : null,
          missed: event.missed,
          change: event.change ?? null,
        });
        break;
      case "returned":
        out.push({
          ...base,
          kind: "returned",
          ended: event.ended,
          waiting: event.waiting,
          due: event.due,
          held: event.held,
          kept: event.kept,
          newFiles: event.new_files ?? 0,
          calendar: event.calendar ?? false,
        });
        break;
      case "remembered":
        out.push({
          ...base,
          kind: "remembered",
          job,
          jobTitle,
          id: event.id,
          action: event.action,
          by: entry.from === "owner" ? "owner" : "kairos",
          text: event.text,
          before: event.before ?? null,
          source: event.source,
          section: event.section ?? null,
          topic: event.topic ?? null,
          cancelled: (cancelledAfter.get(event.id) ?? 0) > entry.seq,
        });
        break;
      case "proposal":
        out.push({ ...base, kind: "proposal", id: event.id, section: event.section, text: event.text, why: event.why, answer: proposals.get(event.id) ?? null });
        break;
      case "suggestions":
        out.push({
          ...base,
          kind: "suggestions",
          id: event.id,
          plan: event.kind === "today",
          items: event.items.map((item) => ({ ...item, answer: suggested.get(item.id) ?? null })),
        });
        break;
      case "goal":
        out.push({
          ...base,
          kind: "goal",
          job,
          jobTitle,
          id: event.id,
          action: event.action,
          by: entry.from === "owner" ? "owner" : "kairos",
          text: event.text,
          horizon: event.horizon,
          until: event.until ?? null,
          closed: (goalClosedAfter.get(event.id) ?? 0) > entry.seq,
        });
        break;
      case "skill_draft":
        out.push({
          ...base,
          kind: "skill",
          job,
          jobTitle,
          id: event.id,
          name: event.name,
          description: event.description,
          content: event.content,
          turns: event.turns,
          replaces: event.replaces ?? false,
          answer: drafts.get(event.id) ?? null,
        });
        break;
      case "extension_draft": {
        const answered = built.get(event.id);
        out.push({
          ...base,
          kind: "extension",
          id: event.id,
          what: event.kind,
          name: event.name,
          why: event.why,
          outside: event.outside,
          replaces: event.replaces ?? null,
          replacesName: event.replaces_name ?? null,
          preview: event.preview,
          answer: answered?.answer ?? null,
          extension: answered?.extension ?? null,
        });
        break;
      }
      case "review":
        out.push({ ...base, kind: "review", lines: event.lines, cannotSee: event.cannot_see });
        break;
      case "offer":
        out.push({ ...base, kind: "offer", offer: event.kind });
        break;
      case "model_changed":
        out.push({ ...base, kind: "model", name: event.name || event.after, chosen: event.chosen });
        break;
      case "addressed":
        out.push({
          ...base,
          kind: "addressed",
          before: event.before,
          after: event.after,
          by: entry.from === "owner" ? "owner" : "kairos",
          current: entry.seq === lastAddressed,
        });
        break;
      case "tamper":
        out.push({
          ...base,
          kind: "tamper",
          job,
          jobTitle,
          id: event.id,
          fileKind: event.kind,
          files: event.files,
          canRestore: event.can_restore,
          outcome: tampers.get(event.id) ?? null,
        });
        break;
      default:
        break;
    }
  };

  for (const entry of entries) {
    const event = entry.event;
    if (entry.from === "desk" && deskStep(event)) {
      if (!turn) turn = { key: `d${entry.seq}`, seq: entry.seq, at: atMs(entry.at) };
      timeline = apply(timeline, event);
      if (event.type === "finished") {
        turnUndo = undoOf(event.undo);
        close(true);
      }
      continue;
    }
    if (turn) held.push(entry);
    else other(entry);
  }
  close(false);
  return out;
}

/** Number of the entry that raised card `id`, for jumping to it. */
export function cardAnchor(id: number): string {
  return `k-card-${id}`;
}

export function jobAnchor(job: string): string {
  return `k-job-${job}`;
}

// ---------------------------------------------------------------------------------------
// Outcomes.

export const OUTCOME_LABEL: Partial<Record<Status, string>> = {
  completed: "완료",
  partial: "일부 완료",
  blocked: "막힘",
  needs_confirmation: "확인 필요",
  stopped: "멈춤",
  interrupted: "멈춤",
  paused: "쉬는 중",
  failed: "끝내지 못함",
  refused: "하지 않음",
  budget_exceeded: "한도에 닿아 멈춤",
  turn_limit: "한도에 닿아 멈춤",
};

export type Outcome = "done" | "partial" | "blocked" | "check" | "stopped" | "failed";

export function outcomeOf(status: Status): Outcome {
  switch (status) {
    case "completed":
      return "done";
    case "partial":
      return "partial";
    case "blocked":
      return "blocked";
    case "needs_confirmation":
      return "check";
    case "stopped":
    case "interrupted":
      return "stopped";
    default:
      return "failed";
  }
}

export function outcomeLabel(status: Status): string {
  return OUTCOME_LABEL[status] ?? STATUS_LABEL[status];
}

/** A short line for lists: what the report says was done, else the status. */
export function reportLine(report: ReportView | null, status: Status): string {
  const did = report?.did.split("\n").find((line) => line.trim() !== "")?.trim();
  return did || outcomeLabel(status);
}

// ---------------------------------------------------------------------------------------
// 확인 필요: the server's open cards, each pointing at the message that raised it.

export interface Need {
  /** The card's number; for a report, its entry's number; for a proposal or a skill draft, its own. */
  id: number;
  label: string;
  kind: "approval" | "question" | "checkpoint" | "report" | "proposal" | "skill" | "extension";
  title: string;
  /** The job it is for; none for the desk's own. */
  job: string | null;
  jobTitle: string | null;
  at: number;
}

export function needsOf(state: ThreadState | null, messages: readonly Message[], describe: (reasons: string[], action: string) => string): Need[] {
  if (!state) return [];
  const reasons = new Map<number, string[]>();
  for (const message of messages) if (message.kind === "approval") reasons.set(message.id, message.reasons);
  const cards: Need[] = state.pending.map((card: PendingView) => {
    const kind = card.kind === "question" ? "question" : card.kind === "checkpoint" ? "checkpoint" : "approval";
    const title =
      kind === "approval" ? (card.headline ?? describe(reasons.get(card.id) ?? card.reasons, card.text)) : headline(card.text, 60);
    return { id: card.id, label: card.label, kind, title, job: card.job ?? null, jobTitle: card.job_title ?? null, at: atMs(card.created_at) };
  });
  // A job's last report that did not come out done waits until he has seen it.
  const active = new Set(state.jobs.map((job) => job.id));
  const last = new Map<string, Extract<Message, { kind: "report" }>>();
  for (const message of messages) if (message.kind === "report") last.set(message.job, message);
  const reports: Need[] = [...last.values()]
    .filter((report) => !active.has(report.job) && !report.reviewed && needsLook(report.status))
    .map((report) => ({
      id: report.seq,
      label: "",
      kind: "report",
      title: `${outcomeLabel(report.status)}: ${headline(report.title, 40)}`,
      job: report.job,
      jobTitle: null,
      at: report.at,
    }));
  // His word on a proposed profile line or a drafted skill is asked for too; a proposal lapses
  // after three days, as the server has it.
  const now = Date.now();
  const words: Need[] = messages.flatMap((message): Need[] => {
    if (message.kind === "proposal" && !message.answer && now - message.at < PROPOSAL_DAYS * 86_400_000) {
      return [{ id: message.id, label: "", kind: "proposal", title: `맞는지 확인: ${headline(message.text, 40)}`, job: null, jobTitle: null, at: message.at }];
    }
    if (message.kind === "skill" && message.answer === null) {
      return [{ id: message.id, label: "", kind: "skill", title: `배운 방법 저장 제안: ${headline(message.description, 36)}`, job: message.job, jobTitle: message.jobTitle, at: message.at }];
    }
    if (message.kind === "extension" && message.answer === null && !draftLapsed(message.at, now)) {
      return [{ id: message.id, label: "", kind: "extension", title: `확장 추가 확인: ${headline(message.name, 36)}`, job: null, jobTitle: null, at: message.at }];
    }
    return [];
  });
  return [...cards, ...reports, ...words];
}

/** A proposal unanswered this long lapses (the server's `LAPSE_DAYS`). */
const PROPOSAL_DAYS = 3;

/** An extension draft unanswered this long lapses (the server's `DRAFT_LAPSE_DAYS`). */
const DRAFT_DAYS = 3;

export function draftLapsed(at: number, now = Date.now()): boolean {
  return now - at >= DRAFT_DAYS * 86_400_000;
}

/** Where a proposal, a skill draft or an extension draft is in the thread, for jumping to it. */
export function wordAnchor(kind: "proposal" | "skill" | "extension", id: number): string {
  return `k-${kind}-${id}`;
}

/** A report he should look at: not done, and not ended on his own word. */
export function needsLook(status: Status): boolean {
  return !["completed", "stopped", "interrupted", "paused"].includes(status);
}

/** Where a report is in the thread, for jumping to it. */
export function reportAnchor(seq: number): string {
  return `k-report-${seq}`;
}

// ---------------------------------------------------------------------------------------
// 지금 하는 일.

const DOING: Record<string, string> = {
  shell: "명령 실행 중",
  read_file: "문서 읽는 중",
  computer: "화면 보며 작업 중",
  ui_elements: "화면 살펴보는 중",
  memory: "기억 정리 중",
  skill: "배운 방법 찾는 중",
  report: "한 일 정리 중",
  build_extension: "확장 만드는 중",
  update_plan: "순서 정하는 중",
  start_job: "일 맡기는 중",
  tell_job: "하는 일에 보낸 말 전달 중",
  "웹 검색": "웹 검색 중",
  "웹 페이지 읽기": "웹 페이지 읽는 중",
};

/** What a tool step is, in words. */
export function doingOf(step: { name: string; summary: string } | null | undefined): string {
  if (!step) return "생각 중";
  if (step.name === "str_replace_based_edit_tool") return step.summary.startsWith("view ") ? "파일 읽는 중" : "파일 고치는 중";
  if (step.name.startsWith("mcp__") || step.name === "mcp") return "연결된 서비스 사용 중";
  return DOING[step.name] ?? "도구 사용 중";
}

/** What a step is on, short: the file it reads, the words it searches. None for commands and
 *  services, whose summaries are not for reading. */
export function doingDetail(step: { name: string; summary: string } | null | undefined): string | null {
  if (!step || !step.summary.trim()) return null;
  const short = (text: string) => headline(text, 36);
  const base = (path: string) => path.split(/[\\/]/).filter(Boolean).pop() ?? path;
  switch (step.name) {
    case "read_file":
      return short(base(step.summary.trim()));
    case "str_replace_based_edit_tool": {
      const path = step.summary.replace(/^\w+\s+/, "").trim();
      return path ? short(base(path)) : null;
    }
    case "웹 검색":
      return `‘${short(step.summary.trim())}’`;
    default:
      return null;
  }
}

export interface JobLine {
  view: JobView;
  /** The words for its state. */
  doing: string;
  progress: PlanProgress | null;
  waiting: "approval" | "question" | null;
  paused: boolean;
}

export function jobLines(state: ThreadState | null): JobLine[] {
  if (!state) return [];
  return state.jobs.map((view) => {
    const progress = view.plan.length > 0 ? planProgress(view.plan) : null;
    const waiting = view.status === "waiting_approval" ? "approval" : view.status === "waiting_answer" ? "question" : null;
    let doing: string;
    if (view.status === "queued") doing = "차례 대기";
    else if (view.status === "paused") doing = "쉬는 중 · 이어서 하기로 다시 시작";
    else if (waiting === "approval") doing = "허락 대기 중";
    else if (waiting === "question") doing = "답 대기 중";
    else if (view.pausing) doing = "이 단계가 끝나면 쉼";
    else doing = progress?.current ? `‘${headline(progress.current, 40)}’ 단계` : doingOf(view.step);
    return { view, doing, progress, waiting, paused: view.status === "paused" };
  });
}

// ---------------------------------------------------------------------------------------
// 오늘.

export interface DoneEntry {
  key: string;
  job: string;
  title: string;
  line: string;
  status: Status;
  at: number;
}

/** The jobs that ended today, from their reports in the thread. */
export function doneToday(messages: readonly Message[], now = Date.now()): DoneEntry[] {
  const today = dayKey(now);
  const done: DoneEntry[] = [];
  for (const message of messages) {
    if (message.kind !== "report" || dayKey(message.at) !== today) continue;
    done.push({
      key: message.key,
      job: message.job,
      title: headline(message.title),
      line: reportLine(message.report, message.status),
      status: message.status,
      at: message.at,
    });
  }
  return done;
}

/** A promise that came due today, from the thread. */
export interface DueEntry {
  key: string;
  what: string;
  line: string;
  at: number;
}

export function dueToday(messages: readonly Message[], now = Date.now()): DueEntry[] {
  const today = dayKey(now);
  const due: DueEntry[] = [];
  for (const message of messages) {
    if (message.kind !== "promise" || dayKey(message.at) !== today) continue;
    if (message.action !== "due" && message.action !== "changed") continue;
    const line =
      message.action === "changed" ? "지켜보던 곳에 새 것 있었음" : message.missed ? "앱이 꺼져 있어 늦게 알림" : "약속 시간";
    due.push({ key: message.key, what: message.what, line, at: message.at });
  }
  return due;
}

/** A 약속 as the day's time line lists it. */
export interface Appointment {
  id: number;
  label: string;
  what: string;
  /** When it comes due next; none for one kept by what it watches. */
  at: number | null;
  /** It came due in quiet hours and waits for them to end. */
  held: boolean;
  every: string | null;
  watch: string | null;
  watchError: string | null;
  /** A one-time promise's local time, `YYYY-MM-DDTHH:MM`, for editing. */
  when: string | null;
  snoozed: boolean;
}

export function appointments(items: readonly FollowUpView[]): Appointment[] {
  return items
    .filter((item) => item.state === "active")
    .map((item) => {
      const at = item.next ? atMs(item.next) : null;
      return {
        id: item.id,
        label: item.label,
        what: item.what,
        at,
        held: item.held,
        every: item.every ?? null,
        watch: item.watch ?? null,
        watchError: item.watch_error ?? null,
        when: item.when ?? null,
        snoozed: !!item.snoozed_until,
      };
    })
    .sort((a, b) => (a.at ?? Number.MAX_SAFE_INTEGER) - (b.at ?? Number.MAX_SAFE_INTEGER) || a.id - b.id);
}
