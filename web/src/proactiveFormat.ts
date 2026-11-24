// Plain-language text for schedules, the backlog and the heartbeat.

import type { BacklogItem, RuleBody, TaskOrigin, TickView } from "./types";

const DAY_NAMES = ["월", "화", "수", "목", "금", "토", "일"] as const;

/** `09:30` as `오전 9:30`. */
export function clockText(time: string): string {
  const [h, m] = time.split(":").map(Number);
  if (h === undefined || m === undefined || Number.isNaN(h) || Number.isNaN(m)) return time;
  const period = h < 12 ? "오전" : "오후";
  const hour = h % 12 === 0 ? 12 : h % 12;
  return `${period} ${hour}:${String(m).padStart(2, "0")}`;
}

export function intervalText(minutes: number): string {
  if (minutes % 1440 === 0) return `${minutes / 1440}일마다`;
  if (minutes % 60 === 0) return `${minutes / 60}시간마다`;
  if (minutes > 60) return `${Math.floor(minutes / 60)}시간 ${minutes % 60}분마다`;
  return `${minutes}분마다`;
}

export function daysText(days: number[]): string {
  const sorted = [...new Set(days)].sort((a, b) => a - b);
  if (sorted.length === 7) return "매일";
  if (sorted.join() === "1,2,3,4,5") return "평일";
  if (sorted.join() === "6,7") return "주말";
  return sorted.map((d) => DAY_NAMES[d - 1] ?? "?").join("·");
}

/** The rule in a sentence the user can check at a glance. */
export function describeSchedule(rule: RuleBody): string {
  switch (rule.kind) {
    case "once": {
      const [date, time] = rule.at.split("T");
      const parsed = date ? new Date(`${date}T00:00:00`) : null;
      const day =
        parsed && !Number.isNaN(parsed.getTime())
          ? `${parsed.getFullYear()}년 ${parsed.getMonth() + 1}월 ${parsed.getDate()}일`
          : (date ?? "");
      return `${day} ${clockText(time ?? "")}에 한 번`;
    }
    case "daily":
      return `매일 ${clockText(rule.time)}`;
    case "weekly": {
      if (rule.days.length === 0) return "요일을 고르세요";
      const days = daysText(rule.days);
      const label = days === "매일" ? "매일" : days === "평일" || days === "주말" ? `매주 ${days}` : `매주 ${days}요일`;
      return `${label} ${clockText(rule.time)}`;
    }
    case "interval":
      return intervalText(rule.minutes);
  }
}

/** A moment as `오늘 오전 9:00`, `내일 …` or a date. */
export function whenText(iso: string | null | undefined, now = new Date()): string {
  if (!iso) return "";
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return "";
  const clock = date.toLocaleTimeString("ko-KR", { hour: "numeric", minute: "2-digit", hour12: true });
  const dayDiff = Math.round(
    (new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime() -
      new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime()) /
      86_400_000,
  );
  if (dayDiff === 0) return `오늘 ${clock}`;
  if (dayDiff === 1) return `내일 ${clock}`;
  if (dayDiff === -1) return `어제 ${clock}`;
  return `${date.getMonth() + 1}월 ${date.getDate()}일 ${clock}`;
}

export function originTag(origin: TaskOrigin | undefined): { label: string; title: string } | null {
  switch (origin) {
    case "scheduled":
      return { label: "예약", title: "예약으로 시작된 대화입니다" };
    case "self_started":
      return { label: "스스로 시작", title: "Kairos가 스스로 시작한 대화입니다" };
    case "watcher":
      return { label: "감시", title: "감시 점검이 시작한 대화입니다" };
    default:
      return null;
  }
}

export const SOURCE_LABEL: Record<BacklogItem["source"], string> = {
  user: "내가 추가",
  claude: "Claude 제안",
  heartbeat: "점검이 찾음",
  watcher: "감시가 찾음",
};

export const ITEM_STATUS_LABEL: Record<BacklogItem["status"], string> = {
  suggested: "제안",
  todo: "할 일",
  in_progress: "진행 중",
  done: "완료",
  dismissed: "무시",
};

const SKIP_REASON: Record<string, string> = {
  unchanged: "바뀐 것이 없어 건너뜀 (모델 호출 없음)",
  quiet_hours: "방해 금지 시간이라 건너뜀",
  daily_cap: "점검의 하루 한도에 도달해 건너뜀",
  day_budget: "하루 예산에 도달해 건너뜀",
  proposals_cap: "오늘 제안 한도를 채워 건너뜀",
  off: "꺼져 있음",
  no_key: "API 키가 없어 건너뜀",
  busy: "다른 점검이 진행 중",
  model_error: "모델 요청이 실패함 (다음 점검에서 다시 시도)",
  unreadable: "답을 읽지 못함 (바뀔 때까지 다시 묻지 않음)",
};

/** What a tick did, in a few words. */
export function tickText(tick: TickView): string {
  switch (tick.outcome) {
    case "nothing":
      return "살펴봤지만 알릴 것이 없었습니다";
    case "suggested":
      return `제안 ${tick.suggestions}건을 추가했습니다`;
    case "asked":
      return tick.suggestions > 0 ? `질문과 제안 ${tick.suggestions}건을 보냈습니다` : "질문을 보냈습니다";
    case "started":
      return "업무를 스스로 시작했습니다";
    default:
      return SKIP_REASON[tick.reason ?? ""] ?? (tick.outcome === "failed" ? "실패했습니다" : "건너뜀");
  }
}

export const MODE_TEXT: Record<string, { name: string; short: string; long: string }> = {
  off: {
    name: "끔",
    short: "스스로 확인하지 않음",
    long: "주기적인 점검을 하지 않습니다. 예약과 감시 점검은 따로 켜 둔 만큼 계속 실행됩니다.",
  },
  suggest: {
    name: "제안",
    short: "제안과 질문만",
    long: "정해진 간격으로 상황을 살펴보고, 할 일을 제안하거나 질문·알림을 하나 보냅니다. 제안은 목록에 올라갈 뿐 내가 누르기 전에는 아무것도 시작하지 않습니다.",
  },
  act: {
    name: "실행",
    short: "작은 일은 스스로 시작",
    long: "제안 단계에 더해, 읽기·조사·초안 작성처럼 승인이 필요 없는 작은 일은 스스로 시작할 수 있습니다. 시작할 때마다 알리고, 하루 횟수와 업무당 예산이 작게 제한됩니다. 승인이 필요한 일은 평소처럼 내게 먼저 묻고, '항상 허용' 규칙은 이런 업무에 적용되지 않으며, 화면 조작은 쓰지 않습니다.",
  },
};
