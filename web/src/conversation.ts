// The one conversation the new shell is built around, and what the screens derive from it.
//
// The server has no notion of "the thread" yet (WP3 adds it). Until then the thread is an
// ordinary task the shell started and renamed to `THREAD_TITLE` (a manual title is never
// replaced). The oldest such task wins, so two windows that started one at the same moment
// still agree. A paired phone cannot rename tasks; the id it started is remembered locally.

import { STATUS_LABEL, displayTitle } from "./format";
import { planProgress } from "./plan";
import type { Item } from "./timeline";
import type { PlanStep, ReportView, ScheduleView, Status, TaskSummary } from "./types";

export const THREAD_TITLE = "Kairos와의 대화";

/** The pinned thread among the server's tasks, or null before the first message. */
export function findThread(tasks: readonly TaskSummary[], cachedId: string | null): string | null {
  const marked = tasks
    .filter((task) => task.title_manual && task.title === THREAD_TITLE)
    .sort((a, b) => a.created_at.localeCompare(b.created_at));
  if (marked[0]) return marked[0].id;
  if (cachedId && tasks.some((task) => task.id === cachedId)) return cachedId;
  return null;
}

/** Tasks shown as 기록: everything that is not the thread. Quiet watcher checks stay out. */
export function records(tasks: readonly TaskSummary[], threadId: string | null): TaskSummary[] {
  return tasks.filter((task) => task.id !== threadId && !task.quiet);
}

// ---------------------------------------------------------------------------------------
// Time. Events carry no timestamps (WP3 adds them). What is known: the thread's start, and
// the moments this device saw items arrive. An item lies between the last known time before
// it and the first known time after it, so its day is certain only when both agree.

export type Stamps = ReadonlyMap<number, number>;

export interface ItemTime {
  /** Exact time this device saw the item arrive, if it did. */
  at: number | null;
  /** The calendar day, when it is certain. */
  day: string | null;
}

export function dayKey(ms: number): string {
  const date = new Date(ms);
  return `${date.getFullYear()}-${date.getMonth() + 1}-${date.getDate()}`;
}

/** Index -1 is the first prompt, at `startedAt`. */
export function itemTimes(count: number, stamps: Stamps, startedAt: number, now: number): ItemTime[] {
  const lower: number[] = [];
  let floor = startedAt;
  for (let i = 0; i < count; i++) {
    const at = stamps.get(i);
    if (at !== undefined) floor = Math.max(floor, at);
    lower.push(floor);
  }
  const times: ItemTime[] = new Array<ItemTime>(count);
  let ceiling = now;
  for (let i = count - 1; i >= 0; i--) {
    const at = stamps.get(i);
    if (at !== undefined) ceiling = Math.min(ceiling, at);
    const low = lower[i] ?? startedAt;
    const certain = dayKey(low) === dayKey(ceiling);
    times[i] = { at: at ?? null, day: certain ? dayKey(low) : null };
  }
  return times;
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

// ---------------------------------------------------------------------------------------
// Turns: the owner's words, and everything Kairos did between them.

export type ResultItem = Extract<Item, { kind: "result" }>;
export type ApprovalItem = Extract<Item, { kind: "approval" }>;
export type QuestionItem = Extract<Item, { kind: "question" }>;
export type TamperItem = Extract<Item, { kind: "tamper" }>;

export interface OwnerTurn {
  kind: "owner";
  /** Item index; -1 for the first prompt. */
  index: number;
  text: string;
  attachments: Extract<Item, { kind: "user" }>["attachments"];
  steered: boolean;
}

export interface KairosTurn {
  kind: "kairos";
  /** Item indexes in order, each with its item. */
  items: { index: number; item: Item }[];
}

export type Turn = OwnerTurn | KairosTurn;

export function turnsOf(prompt: string, attachments: OwnerTurn["attachments"], items: readonly Item[]): Turn[] {
  const turns: Turn[] = [{ kind: "owner", index: -1, text: prompt, attachments, steered: false }];
  items.forEach((item, index) => {
    if (item.kind === "user") {
      turns.push({ kind: "owner", index, text: item.text, attachments: item.attachments, steered: item.steered });
      return;
    }
    const tail = turns[turns.length - 1];
    if (tail?.kind === "kairos") tail.items.push({ index, item });
    else turns.push({ kind: "kairos", items: [{ index, item }] });
  });
  return turns;
}

/** Index of the item that opened the current run: the last owner message that was not steering. */
export function runStart(items: readonly Item[]): number {
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i];
    if (item?.kind === "user" && !item.steered) return i;
  }
  return -1;
}

/** The first line of what the owner asked, short enough for a card title. */
export function headline(text: string, max = 44): string {
  const line = text.split("\n").find((part) => part.trim() !== "")?.trim() ?? "";
  if (!line) return "말씀하신 일";
  return line.length > max ? `${line.slice(0, max - 1).trimEnd()}…` : line;
}

// ---------------------------------------------------------------------------------------
// What Kairos is doing, in words. Tool summaries (commands, paths) stay behind "어떻게 했는지".

const DOING: Record<string, string> = {
  shell: "명령을 실행하고 있어요",
  bash: "명령을 실행하고 있어요",
  read_file: "문서를 읽고 있어요",
  computer: "화면을 보며 일하고 있어요",
  ui_elements: "화면을 살펴보고 있어요",
  mcp: "연결된 서비스를 쓰고 있어요",
  memory: "기억을 정리하고 있어요",
  skill: "배운 방법을 찾아보고 있어요",
  delegate: "여럿으로 나눠서 하고 있어요",
  report: "한 일을 정리하고 있어요",
  update_plan: "순서를 정하고 있어요",
  "웹 검색": "웹에서 찾아보고 있어요",
  "웹 페이지 읽기": "웹 페이지를 읽고 있어요",
};

export function doingNow(items: readonly Item[]): string {
  const start = runStart(items);
  for (let i = items.length - 1; i > start; i--) {
    const item = items[i];
    if (!item) continue;
    if (item.kind === "tool" && item.ok === null) {
      if (item.name === "str_replace_based_edit_tool") {
        return item.summary.startsWith("view ") ? "파일을 읽고 있어요" : "파일을 고치고 있어요";
      }
      return DOING[item.name] ?? "도구를 쓰고 있어요";
    }
    if (item.kind === "server") return DOING[item.name] ?? "찾아보고 있어요";
    if (item.kind === "text" && i === items.length - 1) return "답을 쓰고 있어요";
    if (item.kind === "thinking" && i === items.length - 1) return "생각하고 있어요";
    if (item.kind === "tool" || item.kind === "text") break;
  }
  return "생각하고 있어요";
}

// ---------------------------------------------------------------------------------------
// Reports.

export const OUTCOME_LABEL: Partial<Record<Status, string>> = {
  completed: "완료",
  partial: "일부 완료",
  blocked: "막힘",
  needs_confirmation: "확인 필요",
  stopped: "멈춤",
  interrupted: "멈춤",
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

/** A finished run worth the owner's look: not plainly done. */
export function needsReview(status: Status): boolean {
  return status === "partial" || status === "blocked" || status === "needs_confirmation";
}

/** The last result of the thread, if the run after it has not started yet. */
export function latestResult(items: readonly Item[]): { index: number; item: ResultItem } | null {
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i];
    if (item?.kind === "user") return null;
    if (item?.kind === "result") return { index: i, item };
  }
  return null;
}

/** A short line for lists: what the report says was done, else the status. */
export function reportLine(report: ReportView | null, status: Status): string {
  const did = report?.did.split("\n").find((line) => line.trim() !== "")?.trim();
  return did || outcomeLabel(status);
}

// ---------------------------------------------------------------------------------------
// 확인이 필요해요: one entry per thing that waits on the owner, each pointing at the message
// that raised it (the only place to answer).

export type NeedKind = "approval" | "question" | "review" | "change" | "elsewhere";

export interface Need {
  key: string;
  kind: NeedKind;
  title: string;
  taskId: string;
  /** DOM id of the message that answers it. */
  anchor: string;
  at: number | null;
  /** A second word for the kind, e.g. what another conversation waits for. */
  sub?: string;
}

export function anchorId(taskId: string, index: number): string {
  return `k-item-${taskId}-${index}`;
}

export function needsOf(
  taskId: string,
  items: readonly Item[],
  active: boolean,
  times: readonly ItemTime[],
  acknowledged: ReadonlySet<string>,
  describe: (item: ApprovalItem) => string,
): Need[] {
  const needs: Need[] = [];
  items.forEach((item, index) => {
    const at = times[index]?.at ?? null;
    const base = { taskId, anchor: anchorId(taskId, index), at };
    if (item.kind === "approval" && item.approved === null && active) {
      needs.push({ ...base, key: `${taskId}:a${item.id}`, kind: "approval", title: describe(item) });
    } else if (item.kind === "question" && !item.answered && active) {
      needs.push({ ...base, key: `${taskId}:q${item.id}`, kind: "question", title: headline(item.question, 60) });
    } else if (item.kind === "tamper" && item.outcome === null) {
      needs.push({ ...base, key: `${taskId}:t${item.id}`, kind: "change", title: "보호된 파일이 바뀌었어요" });
    }
  });
  const latest = latestResult(items);
  if (latest && needsReview(latest.item.status)) {
    const key = reviewKey(taskId, latest.index);
    if (!acknowledged.has(key)) {
      needs.push({
        key,
        kind: "review",
        title: `${outcomeLabel(latest.item.status)}: ${headline(reportLine(latest.item.report, latest.item.status), 40)}`,
        taskId,
        anchor: anchorId(taskId, latest.index),
        at: times[latest.index]?.at ?? null,
      });
    }
  }
  return needs;
}

export function reviewKey(taskId: string, index: number): string {
  return `${taskId}:r${index}`;
}

/** Other conversations that wait on the owner; their cards are seen by opening them. */
export function needsElsewhere(tasks: readonly TaskSummary[], threadId: string | null): Need[] {
  return tasks
    .filter((task) => task.id !== threadId && (task.status === "waiting_approval" || task.status === "waiting_answer"))
    .map((task) => ({
      key: `${task.id}:open`,
      kind: "elsewhere" as const,
      title: headline(displayTitle(task), 40),
      sub: task.status === "waiting_approval" ? "허락" : "질문",
      taskId: task.id,
      anchor: "",
      at: null,
    }));
}

// ---------------------------------------------------------------------------------------
// 지금 하는 일.

export interface Job {
  title: string;
  doing: string;
  /** Plan progress, when the run keeps a plan; never invented. */
  progress: { finished: number; total: number; current: string | null } | null;
  startedAt: number | null;
  waiting: "approval" | "question" | null;
  /** Latest screenshot of this run. */
  screen: string | null;
  files: Extract<Item, { kind: "files" }>["files"];
}

export function currentJob(
  summary: TaskSummary,
  items: readonly Item[],
  plan: readonly PlanStep[],
  stamps: Stamps,
): Job {
  const start = runStart(items);
  const opener = items[start];
  const title = headline(opener?.kind === "user" ? opener.text : summary.prompt);
  const run = items.slice(start + 1);
  const screens = run.flatMap((item) => (item.kind === "tool" ? item.screens : []));
  const files = new Map<string, Extract<Item, { kind: "files" }>["files"][number]>();
  for (const item of run) if (item.kind === "files") for (const file of item.files) files.set(file.path, file);
  const progress = plan.length > 0 ? planProgress(plan) : null;
  return {
    title,
    doing: doingNow(items),
    progress,
    startedAt: start >= 0 ? (stamps.get(start) ?? null) : Date.parse(summary.created_at) || null,
    waiting: summary.status === "waiting_approval" ? "approval" : summary.status === "waiting_answer" ? "question" : null,
    screen: screens[screens.length - 1] ?? null,
    files: [...files.values()],
  };
}

// ---------------------------------------------------------------------------------------
// 오늘.

export interface DoneEntry {
  key: string;
  title: string;
  line: string;
  status: Status;
  at: number | null;
  taskId: string;
  anchor: string;
  files: number;
}

export function doneToday(
  threadId: string | null,
  thread: { summary: TaskSummary; items: readonly Item[]; times: readonly ItemTime[] } | null,
  tasks: readonly TaskSummary[],
  now = Date.now(),
): DoneEntry[] {
  const today = dayKey(now);
  const entries: DoneEntry[] = [];
  if (thread && threadId) {
    let opener = thread.summary.prompt;
    let files = 0;
    thread.items.forEach((item, index) => {
      if (item.kind === "user" && !item.steered) {
        opener = item.text;
        files = 0;
      }
      if (item.kind === "files") files += item.files.length;
      if (item.kind !== "result") return;
      if (thread.times[index]?.day !== today) return;
      // A plain reply to a plain message is talk, not work.
      if (item.status === "completed" && !item.report && files === 0) return;
      entries.push({
        key: `${threadId}:${index}`,
        title: headline(opener),
        line: reportLine(item.report, item.status),
        status: item.status,
        at: thread.times[index]?.at ?? null,
        taskId: threadId,
        anchor: anchorId(threadId, index),
        files,
      });
    });
  }
  for (const task of tasks) {
    if (task.id === threadId || task.quiet) continue;
    const started = Date.parse(task.created_at);
    if (Number.isNaN(started) || dayKey(started) !== today) continue;
    if (task.status === "running" || task.status === "waiting_approval" || task.status === "waiting_answer") continue;
    // A scheduled run's title ends with its date and time; the time column already says it.
    const title = task.origin === "user" ? displayTitle(task) : displayTitle(task).replace(/ · [^·]*$/, "");
    entries.push({
      key: task.id,
      title: headline(title),
      line: outcomeLabel(task.status),
      status: task.status,
      at: started,
      taskId: task.id,
      anchor: "",
      files: 0,
    });
  }
  return entries.sort((a, b) => (a.at ?? 0) - (b.at ?? 0));
}

/** A 약속: a schedule that is on and has a next time. */
export interface Appointment {
  id: string;
  name: string;
  at: number;
  today: boolean;
  pending: boolean;
}

export function appointments(schedules: readonly ScheduleView[], now = Date.now()): Appointment[] {
  const today = dayKey(now);
  return schedules
    .filter((schedule) => schedule.enabled && (schedule.next_run || schedule.pending))
    .map((schedule) => {
      const at = schedule.next_run ? Date.parse(schedule.next_run) : now;
      return { id: schedule.id, name: schedule.name, at, today: dayKey(at) === today, pending: schedule.pending };
    })
    .filter((item) => !Number.isNaN(item.at))
    .sort((a, b) => a.at - b.at);
}

/** The last finished piece of work in the thread (plain talk does not count). */
export interface LastJob {
  title: string;
  status: Status;
  line: string;
  anchor: string;
}

export function lastJob(taskId: string, summary: TaskSummary, items: readonly Item[]): LastJob | null {
  for (let i = items.length - 1; i >= 0; i--) {
    const item = items[i];
    if (item?.kind !== "result") continue;
    let opener = summary.prompt;
    let files = 0;
    for (let j = i - 1; j >= 0; j--) {
      const before = items[j];
      if (before?.kind === "files") files += before.files.length;
      if (before?.kind === "user" && !before.steered) {
        opener = before.text;
        break;
      }
    }
    if (item.status === "completed" && !item.report && files === 0) continue;
    return { title: headline(opener), status: item.status, line: reportLine(item.report, item.status), anchor: anchorId(taskId, i) };
  }
  return null;
}
