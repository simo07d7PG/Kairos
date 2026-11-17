import { STATUS_LABEL, formatCost, formatTime, statusTone } from "./format";
import type { TaskSummary } from "./types";

interface Props {
  tasks: TaskSummary[];
  selected: string | null;
  onSelect: (id: string | null) => void;
}

export function Sidebar({ tasks, selected, onSelect }: Props) {
  return (
    <nav className="sidebar" aria-label="업무 목록">
      <button
        type="button"
        className={`new-task ${selected === null ? "current" : ""}`}
        onClick={() => onSelect(null)}
      >
        <span aria-hidden="true">+</span> 새 업무
      </button>
      {tasks.length === 0 ? (
        <p className="empty">아직 맡긴 업무가 없습니다. 서버를 다시 시작하면 목록이 비워지며, 기록은 데이터 폴더에 남습니다.</p>
      ) : (
        <ul>
          {tasks.map((task) => (
            <li key={task.id}>
              <button
                type="button"
                className={`task-link ${selected === task.id ? "current" : ""}`}
                onClick={() => onSelect(task.id)}
              >
                <span className="task-title">{task.prompt.split("\n")[0]}</span>
                <span className="task-meta">
                  <span className={`chip ${statusTone(task.status)}`}>{STATUS_LABEL[task.status]}</span>
                  <span>{formatTime(task.created_at)}</span>
                  <span>{formatCost(task.cost_usd)}</span>
                </span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </nav>
  );
}
