// Turns a conversation into Markdown for copying and for the exported file.
// Pure: it only reads the timeline, so it is easy to check. It leaves out
// tool output, thinking and image data; steps are listed by summary only.

import { stepCategory, type Item, type Step } from "./timeline";
import { MISMATCH_LABEL, STATUS_LABEL } from "./format";
import type { AttachmentInfo, ReportView } from "./types";

export interface ExportInput {
  title: string;
  /** ISO date the conversation started. */
  createdAt: string;
  prompt: string;
  attachments: AttachmentInfo[];
  items: Item[];
}

const MAX_STEPS_LISTED = 40;
const MAX_STEP_CHARS = 100;

function pad(n: number): string {
  return String(n).padStart(2, "0");
}

/** `2026-11-24 15:05`, in the viewer's time zone; empty when the date is unreadable. */
export function formatStamp(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "";
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}`;
}

/** The run's own report as plain lines: what it did, what it saw, what it did not check. */
function reportLines(report: ReportView): string {
  const lists: [string, string[]][] = [
    ["확인한 것", report.evidence],
    ["확인 못 한 것", report.not_verified],
    ["남은 일", report.pending],
    ["바꾼 파일", report.files],
    ["보고와 맞지 않는 점", report.mismatches.map((m) => `${MISMATCH_LABEL[m.kind] ?? m.kind}: ${m.detail}`)],
  ];
  const parts = [`> 한 일: ${oneLine(report.did, 600)}`];
  for (const [title, items] of lists) {
    if (items.length > 0) parts.push(`> ${title}: ${items.map((item) => oneLine(item, 300)).join("; ")}`);
  }
  return parts.join("\n");
}

function oneLine(text: string, max: number): string {
  const line = text.replace(/\s+/g, " ").trim();
  return line.length > max ? `${line.slice(0, max - 1)}…` : line;
}

function names(files: AttachmentInfo[]): string {
  return files.map((file) => `\`${file.name}\``).join(", ");
}

function userBlock(text: string, attachments: AttachmentInfo[]): string {
  const lines = ["## 나", "", text.trim()];
  if (attachments.length > 0) lines.push("", `첨부: ${names(attachments)}`);
  return lines.join("\n");
}

function stepsBlock(steps: Step[]): string | null {
  const rows: string[] = [];
  for (const step of steps) {
    const category = stepCategory(step);
    if (!category) continue;
    const summary = step.kind === "tool" ? oneLine(step.summary, MAX_STEP_CHARS) : "";
    const failed = step.kind === "tool" && step.ok === false ? " (실패)" : "";
    rows.push(summary ? `- ${category}: ${summary}${failed}` : `- ${category}${failed}`);
  }
  if (rows.length === 0) return null;
  const shown = rows.slice(0, MAX_STEPS_LISTED);
  if (rows.length > shown.length) shown.push(`- … 외 ${rows.length - shown.length}단계`);
  return [`**작업 단계 ${rows.length}개**`, "", ...shown].join("\n");
}

const CARD_TOOLS: ReadonlySet<string> = new Set(["ask_user", "update_plan", "report"]);

export function conversationMarkdown(input: ExportInput): string {
  const parts: string[] = [`# ${oneLine(input.title, 200) || "대화"}`];
  const stamp = formatStamp(input.createdAt);
  if (stamp) parts.push(`날짜: ${stamp}`);
  parts.push(userBlock(input.prompt, input.attachments));

  let steps: Step[] = [];
  let assistantOpen = false;
  const flushSteps = () => {
    const block = stepsBlock(steps);
    steps = [];
    if (block) {
      if (!assistantOpen) {
        parts.push("## Kairos");
        assistantOpen = true;
      }
      parts.push(block);
    }
  };
  const assistant = (text: string) => {
    if (!assistantOpen) {
      parts.push("## Kairos");
      assistantOpen = true;
    }
    parts.push(text);
  };

  for (const item of input.items) {
    switch (item.kind) {
      case "user":
        flushSteps();
        parts.push(userBlock(item.text, item.attachments));
        assistantOpen = false;
        break;
      case "text":
        if (item.text.trim()) {
          flushSteps();
          assistant(item.text.trim());
        }
        break;
      case "tool":
        if (!CARD_TOOLS.has(item.name)) steps.push(item);
        break;
      case "server":
        steps.push(item);
        break;
      case "question":
        flushSteps();
        assistant(`> 질문: ${oneLine(item.question, 300)}\n> 답: ${item.answer ? oneLine(item.answer, 300) : "(답 없음)"}`);
        break;
      case "files": {
        flushSteps();
        const files = item.files.map((file) => `\`${file.relative}\``).join(", ");
        if (files) assistant(`결과 파일: ${files}`);
        break;
      }
      case "result":
        flushSteps();
        if (item.status !== "completed") assistant(`> ${STATUS_LABEL[item.status]}: ${item.message}`);
        if (item.report) assistant(reportLines(item.report));
        break;
      default:
        break;
    }
  }
  flushSteps();
  return `${parts.join("\n\n")}\n`;
}

/** A file name for the exported conversation, safe on Windows. */
export function exportFileName(title: string, createdAt: string): string {
  const base = title
    .replace(/[\\/:*?"<>|\u0000-\u001f]/g, " ")
    .replace(/\s+/g, " ")
    .trim()
    .replace(/[. ]+$/, "")
    .slice(0, 60)
    .trim();
  const day = formatStamp(createdAt).slice(0, 10);
  return `${base || "대화"}${day ? ` ${day}` : ""}.md`;
}
