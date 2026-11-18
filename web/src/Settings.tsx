import { useEffect } from "react";
import { KeyForm } from "./KeyForm";
import type { Info } from "./types";

interface Props {
  info: Info;
  onChanged: () => void;
  onClose: () => void;
}

function keyStatus(info: Info): string {
  if (!info.api_key) return "없음";
  if (info.key_source === "env") return "있음 (환경 변수 ANTHROPIC_API_KEY)";
  if (info.key_source === "store") return "있음 (Windows 자격 증명 관리자)";
  return "있음";
}

export function Settings({ info, onChanged, onClose }: Props) {
  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") onClose();
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  return (
    <div className="overlay" onMouseDown={(event) => event.target === event.currentTarget && onClose()}>
      <div className="panel" role="dialog" aria-modal="true" aria-labelledby="settings-title">
        <div className="panel-head">
          <h2 id="settings-title">설정</h2>
          <button type="button" className="secondary" onClick={onClose}>
            닫기
          </button>
        </div>
        <section>
          <h3>Claude API 키</h3>
          <p className="hint">현재: {keyStatus(info)}</p>
          <KeyForm info={info} onChanged={onChanged} compact />
        </section>
        <section>
          <h3>현재 설정</h3>
          <dl className="facts">
            <dt>모델</dt>
            <dd>{info.model}</dd>
            <dt>추론 강도</dt>
            <dd>{info.effort}</dd>
            <dt>업무당 한도</dt>
            <dd>${info.per_task_usd.toFixed(2)}</dd>
            <dt>하루 한도</dt>
            <dd>${info.daily_usd.toFixed(2)}</dd>
            <dt>동시 업무</dt>
            <dd>최대 {info.max_running_tasks}개</dd>
            <dt>작업 폴더</dt>
            <dd>{info.default_workdir}</dd>
            <dt>화면 조작</dt>
            <dd>{info.desktop ? "켜짐" : "꺼짐"}</dd>
            <dt>웹 검색</dt>
            <dd>{info.web ? "켜짐" : "꺼짐"}</dd>
            <dt>버전</dt>
            <dd>{info.version}</dd>
          </dl>
          <p className="hint">이 값들은 설정 파일(<code>config.toml</code>)에서 바꿉니다.</p>
        </section>
      </div>
    </div>
  );
}
