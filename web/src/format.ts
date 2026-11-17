import type { Status } from "./types";

export const STATUS_LABEL: Record<Status, string> = {
  running: "진행 중",
  waiting_approval: "승인 대기",
  waiting_answer: "답변 대기",
  completed: "완료",
  refused: "거절됨",
  budget_exceeded: "예산 초과",
  turn_limit: "반복 한도",
  failed: "실패",
  stopped: "중단됨",
};

export type Tone = "active" | "attention" | "good" | "bad" | "muted";

/** Visual tone of a status: drives the chip color. */
export function statusTone(status: Status): Tone {
  switch (status) {
    case "running":
      return "active";
    case "waiting_approval":
    case "waiting_answer":
      return "attention";
    case "completed":
      return "good";
    case "stopped":
      return "muted";
    default:
      return "bad";
  }
}

export function formatCost(usd: number): string {
  if (usd <= 0) return "$0";
  if (usd < 0.01) return "$0.01 미만";
  return `$${usd.toFixed(2)}`;
}

export function formatTime(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "";
  const sameDay = date.toDateString() === new Date().toDateString();
  return sameDay
    ? date.toLocaleTimeString("ko-KR", { hour: "2-digit", minute: "2-digit" })
    : date.toLocaleDateString("ko-KR", { month: "short", day: "numeric" });
}

export const TOOL_LABEL: Record<string, string> = {
  shell: "셸",
  str_replace_based_edit_tool: "파일",
  ask_user: "질문",
};

const REASON_LABEL: Record<string, string> = {
  delete: "삭제",
  send: "전송",
  payment: "결제",
  publish: "게시",
  "system settings": "시스템 변경",
  "writes outside the working directory": "작업 폴더 밖에 쓰기",
  "every shell command needs approval": "모든 명령 확인",
};

export function reasonLabel(reason: string): string {
  return REASON_LABEL[reason] ?? reason;
}
