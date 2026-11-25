import type { RuleSpec, Status } from "./types";

export const STATUS_LABEL: Record<Status, string> = {
  running: "진행 중",
  waiting_approval: "승인 대기",
  waiting_answer: "답변 대기",
  completed: "완료",
  partial: "일부 완료",
  blocked: "막힘",
  needs_confirmation: "확인 필요",
  refused: "거절됨",
  budget_exceeded: "예산 초과",
  turn_limit: "반복 한도",
  failed: "실패",
  stopped: "중단됨",
  interrupted: "끊김",
};

/** What a check that disagreed with the report found. */
export const MISMATCH_LABEL: Record<string, string> = {
  missing_file: "적어 둔 파일이 없어요",
  untouched_file: "이번 작업에서 바뀌지 않은 파일이에요",
  unlisted_change: "바뀌었는데 적지 않은 파일이에요",
  pending_with_done: "완료라고 했지만 남은 일로 적혀 있어요",
  unverified_with_done: "완료라고 했지만 확인 못 한 것으로 적혀 있어요",
  no_evidence: "완료라고 했지만 확인한 근거가 없어요",
};

export type Tone = "active" | "attention" | "good" | "bad" | "muted";

/** Visual tone of a status: drives the chip color. */
export function statusTone(status: Status): Tone {
  switch (status) {
    case "running":
      return "active";
    case "waiting_approval":
    case "waiting_answer":
    case "partial":
    case "needs_confirmation":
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
  update_plan: "계획",
  report: "보고",
  backlog_add: "할 일 제안",
  schedule_create: "예약 만들기",
  watcher_create: "감시 만들기",
  delegate: "도우미",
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
  // `Run in PowerShell 7 (outside isolation): cmd` says where the command runs.
  const outside = /^Run in (.+?) \(outside isolation\): ([\s\S]*)$/.exec(action);
  if (outside) return `${outside[1]}에서 실행 (격리 밖에서 실행): ${outside[2]}`;
  return action;
}

/** What kind of file a tamper notice is about, in Korean. */
export const TAMPER_KIND_LABEL: Record<string, string> = {
  rules: "승인 규칙",
  schedules: "예약",
  watchers: "감시",
  config: "설정 파일",
  skills: "스킬",
  memory: "기억",
};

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
  "creates a schedule that runs on its own and spends money": "예약 만들기 (직접 돌아가며 비용이 듦)",
  "creates a watcher that runs on its own and may spend money": "감시 만들기 (직접 돌아가며 비용이 들 수 있음)",
  "touches Kairos's own state": "Kairos 자체 상태 접근",
  "obfuscated command": "난독화된 명령",
  "inline code that cannot be checked": "확인할 수 없는 인라인 코드",
  "script that cannot be checked": "확인할 수 없는 스크립트",
  "downloads and runs code": "내려받아 실행",
  "writes outside the working folder": "작업 폴더 밖에 쓰기",
  "credential store or browser profile": "자격 증명·브라우저 프로필",
  "runs outside isolation": "격리 밖에서 실행",
};

export function reasonLabel(reason: string): string {
  return REASON_LABEL[reason] ?? reason;
}

/** The first non-empty line of a prompt: the conversation's title. */
export function titleOf(prompt: string): string {
  const line = prompt.split("\n").find((l) => l.trim() !== "");
  return (line ?? "").trim() || "제목 없음";
}

export type DateGroup = "오늘" | "어제" | "지난 7일" | "이전";

export const DATE_GROUPS: readonly DateGroup[] = ["오늘", "어제", "지난 7일", "이전"];

function startOfDay(date: Date): number {
  return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
}

/** Which sidebar group a conversation started at `iso` belongs to. */
export function dateGroup(iso: string, now: Date = new Date()): DateGroup {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "이전";
  const days = Math.round((startOfDay(now) - startOfDay(date)) / 86_400_000);
  if (days <= 0) return "오늘";
  if (days === 1) return "어제";
  if (days <= 7) return "지난 7일";
  return "이전";
}

/** Last path segment, for showing a folder compactly. Handles both separators. */
export function folderName(path: string): string {
  const parts = path.split(/[\\/]/).filter(Boolean);
  return parts[parts.length - 1] ?? path;
}

/** How a task shows in the sidebar: nothing for finished work, a dot otherwise. */
export function sidebarMark(status: Status): { tone: Tone; label: string; pulse: boolean } | null {
  switch (status) {
    case "running":
      return { tone: "active", label: STATUS_LABEL[status], pulse: true };
    case "waiting_approval":
    case "waiting_answer":
      return { tone: "attention", label: STATUS_LABEL[status], pulse: true };
    case "completed":
      return null;
    case "partial":
    case "needs_confirmation":
      return { tone: "attention", label: STATUS_LABEL[status], pulse: false };
    case "stopped":
    case "interrupted":
      return { tone: "muted", label: STATUS_LABEL[status], pulse: false };
    default:
      return { tone: "bad", label: STATUS_LABEL[status], pulse: false };
  }
}

/** "12 KB", "3.4 MB". */
export function formatSize(bytes: number): string {
  if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  if (bytes >= 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${bytes} B`;
}

/** Files that run code when opened; the server refuses to open them, so no 열기 button is offered. */
const PROGRAM = /\.(exe|com|scr|bat|cmd|ps1|psm1|vbs|vbe|js|jse|wsf|wsh|msi|msp|lnk|url|hta|cpl|reg|jar|dll|sh|desktop|appimage|app|command|pif|gadget|inf|scf)$/i;

export function runsCode(name: string): boolean {
  return PROGRAM.test(name);
}

/** Splits "out/report.pdf" into the folder part ("out/") and the file name. */
export function splitPath(relative: string): { dir: string; base: string } {
  const index = relative.lastIndexOf("/");
  return index < 0 ? { dir: "", base: relative } : { dir: relative.slice(0, index + 1), base: relative.slice(index + 1) };
}

/** What lists and the header call a conversation: its title, or the prompt's first line for old data. */
export function displayTitle(task: { title?: string; prompt: string }): string {
  return task.title?.trim() || titleOf(task.prompt);
}

/** A line of the timeline for something a rule allowed, and the same for the rules list. */
export function describeRule(rule: RuleSpec): { kind: string; what: string; limits: string } {
  switch (rule.kind) {
    case "shell":
      return {
        kind: "명령",
        what: rule.words.join(" "),
        limits: `"${rule.words.join(" ")}"(으)로 시작하는 한 줄짜리 명령이고 승인 이유가 "${reasonLabel(rule.reason)}"일 때만. ;, &&, | 로 이어진 명령과 --force 같은 강제·삭제 옵션은 해당되지 않습니다.`,
      };
    case "wsl_shell":
      return {
        kind: "bash 명령 (WSL)",
        what: rule.words.join(" "),
        limits: `WSL의 bash에서 "${rule.words.join(" ")}"(으)로 시작하는 한 줄짜리 명령이고 승인 이유가 "${reasonLabel(rule.reason)}"일 때만. PowerShell 명령에는 적용되지 않습니다.`,
      };
    case "mcp":
      return { kind: "연결 도구", what: `${rule.server} › ${rule.tool}`, limits: "이 서버의 이 도구만." };
    case "folder":
      return {
        kind: "파일 쓰기",
        what: rule.path,
        limits: "이 폴더와 그 아래에 파일을 쓸 때만. 작업 폴더 밖의 다른 폴더는 계속 묻습니다.",
      };
    case "screen":
      return { kind: "화면 조작", what: "마우스·키보드 동작", limits: "민감한 창에서는 계속 묻습니다." };
    case "memory":
      return { kind: "기억·스킬", what: "기억과 스킬 변경", limits: "외부 내용을 본 뒤의 변경은 계속 묻습니다." };
  }
}

/** "5월 3일 14:20", with the year when it is not this one. */
export function formatDateTime(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "";
  const year = date.getFullYear() === new Date().getFullYear() ? undefined : "numeric";
  return date.toLocaleString("ko-KR", { year, month: "long", day: "numeric", hour: "2-digit", minute: "2-digit" });
}

/** Short names for the model picker: the ID without the `claude-` prefix. */
export function modelLabel(model: string): string {
  return model.replace(/^claude-/, "");
}

export const EFFORT_LABEL: Record<string, string> = {
  low: "낮음",
  medium: "보통",
  high: "높음",
  xhigh: "매우 높음",
  max: "최대",
};
