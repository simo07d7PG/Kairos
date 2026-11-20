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
  interrupted: "끊김",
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
    case "interrupted":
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
  computer: "화면",
  ui_elements: "화면 요소",
  mcp: "연결 도구",
  memory: "기억",
  skill: "스킬",
};

const SERVER_TOOL_LABEL: Record<string, string> = {
  web_search: "웹 검색",
  web_fetch: "웹 페이지 읽기",
};

export function serverToolLabel(name: string): string {
  return SERVER_TOOL_LABEL[name] ?? name;
}

const WAITING_LABEL: Record<string, string> = {
  "you are using the mouse or keyboard": "마우스·키보드를 쓰고 계셔서 잠시 기다립니다",
  "another task is using the screen": "다른 업무가 화면을 쓰는 중이라 기다립니다",
};

export function waitingLabel(reason: string): string {
  return WAITING_LABEL[reason] ?? "기다리는 중: " + reason;
}

/** Translates approval actions the server describes in English. */
export function actionLabel(action: string): string {
  if (action === "Look at the screen and use the mouse and keyboard for this task") {
    return "이 업무에서 화면을 보고 마우스·키보드를 사용합니다";
  }
  return action;
}

const REASON_LABEL: Record<string, string> = {
  delete: "삭제",
  send: "전송",
  payment: "결제",
  publish: "게시",
  "system settings": "시스템 변경",
  "writes outside the working directory": "작업 폴더 밖에 쓰기",
  "every shell command needs approval": "모든 명령 확인",
  "screen control": "화면 조작",
  "sensitive window": "민감한 창",
  "connected tool that may change things": "연결 도구 (변경 가능)",
  "every call to this connected tool needs approval": "연결 도구 확인",
  "memory write after reading web pages, connected tools or the screen": "외부 내용을 본 뒤의 기억 쓰기",
  "every memory write needs approval": "기억 쓰기 확인",
  "skill change after reading web pages, connected tools or the screen": "외부 내용을 본 뒤의 스킬 변경",
  "every skill change needs approval": "스킬 변경 확인",
};

export function reasonLabel(reason: string): string {
  return REASON_LABEL[reason] ?? reason;
}
