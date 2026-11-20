import { useEffect, useRef, useState } from "react";
import { api } from "./api";
import { formatTime } from "./format";
import { Icon, type IconName } from "./icons";
import { KeyForm } from "./KeyForm";
import type { Info, Skill } from "./types";

interface Props {
  info: Info;
  onChanged: () => void;
  onClose: () => void;
}

type Section = "general" | "key" | "skills" | "about";

const SECTIONS: { id: Section; label: string; icon: IconName }[] = [
  { id: "general", label: "일반", icon: "sliders" },
  { id: "key", label: "API 키", icon: "key" },
  { id: "skills", label: "배운 절차", icon: "book" },
  { id: "about", label: "정보", icon: "info" },
];

function keyStatus(info: Info): string {
  if (!info.api_key) return "없음";
  if (info.key_source === "env") return "있음 (환경 변수 ANTHROPIC_API_KEY)";
  if (info.key_source === "store") return "있음 (Windows 자격 증명 관리자)";
  return "있음";
}

const onOff = (value: boolean) => (value ? "켜짐" : "꺼짐");

export function Settings({ info, onChanged, onClose }: Props) {
  const [section, setSection] = useState<Section>("general");
  const dialog = useRef<HTMLDivElement>(null);

  useEffect(() => {
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.stopPropagation();
        onClose();
      }
    }
    window.addEventListener("keydown", onKey, true);
    dialog.current?.focus();
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  return (
    <div className="overlay" onMouseDown={(event) => event.target === event.currentTarget && onClose()}>
      <div className="panel" role="dialog" aria-modal="true" aria-labelledby="settings-title" ref={dialog} tabIndex={-1}>
        <nav className="panel-nav" aria-label="설정 항목">
          <h2 id="settings-title">설정</h2>
          <ul>
            {SECTIONS.map((entry) => (
              <li key={entry.id}>
                <button
                  type="button"
                  className={section === entry.id ? "current" : ""}
                  aria-current={section === entry.id ? "page" : undefined}
                  onClick={() => setSection(entry.id)}
                >
                  <Icon name={entry.icon} size={16} />
                  {entry.label}
                </button>
              </li>
            ))}
          </ul>
        </nav>
        <div className="panel-body">
          <button type="button" className="icon-button panel-close" onClick={onClose} aria-label="닫기" title="닫기 (Esc)">
            <Icon name="x" />
          </button>
          {section === "general" && <General info={info} />}
          {section === "key" && (
            <section>
              <h3>Claude API 키</h3>
              <p className="hint">현재: {keyStatus(info)}</p>
              <KeyForm info={info} onChanged={onChanged} compact />
            </section>
          )}
          {section === "skills" && <Skills />}
          {section === "about" && <About info={info} />}
        </div>
      </div>
    </div>
  );
}

function General({ info }: { info: Info }) {
  return (
    <>
      <section>
        <h3>추론</h3>
        <dl className="facts">
          <dt>모델</dt>
          <dd>{info.model}</dd>
          <dt>추론 강도</dt>
          <dd>{info.effort}</dd>
        </dl>
      </section>
      <section>
        <h3>한도</h3>
        <dl className="facts">
          <dt>업무당 한도</dt>
          <dd>${info.per_task_usd.toFixed(2)}</dd>
          <dt>하루 한도</dt>
          <dd>${info.daily_usd.toFixed(2)}</dd>
          <dt>동시 업무</dt>
          <dd>최대 {info.max_running_tasks}개</dd>
        </dl>
      </section>
      <section>
        <h3>폴더</h3>
        <dl className="facts">
          <dt>작업 폴더</dt>
          <dd>{info.default_workdir}</dd>
        </dl>
      </section>
      <section>
        <h3>도구</h3>
        <dl className="facts">
          <dt>화면 조작</dt>
          <dd>{onOff(info.desktop)}</dd>
          <dt>웹 검색</dt>
          <dd>{onOff(info.web)}</dd>
          {info.mcp.map((server) => (
            <div className="fact-row" key={server.name}>
              <dt>{server.name}</dt>
              <dd>{server.error ? <span className="bad-text">{server.error}</span> : `연결됨 (도구 ${server.tools ?? 0}개)`}</dd>
            </div>
          ))}
        </dl>
        <p className="hint">이 값들은 설정 파일(<code>config.toml</code>)에서 바꿉니다.</p>
      </section>
    </>
  );
}

function Skills() {
  const [skills, setSkills] = useState<Skill[] | null>(null);
  useEffect(() => {
    let cancelled = false;
    api
      .skills()
      .then((list) => !cancelled && setSkills(list))
      .catch(() => !cancelled && setSkills([]));
    return () => {
      cancelled = true;
    };
  }, []);
  return (
    <section>
      <h3>배운 절차 (스킬)</h3>
      {skills === null ? null : skills.length === 0 ? (
        <p className="hint">아직 배운 절차가 없습니다. 힘들게 해결한 업무는 비서가 절차로 저장해 다음에 다시 씁니다.</p>
      ) : (
        <ul className="skills">
          {skills.map((skill) => (
            <li key={skill.name}>
              <div className="skill-head">
                <span className="skill-name">{skill.name}</span>
                <span className="skill-time">{formatTime(skill.updated)}</span>
              </div>
              {skill.description && <div className="skill-desc">{skill.description}</div>}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

function About({ info }: { info: Info }) {
  return (
    <>
      <section>
        <h3>Kairos</h3>
        <dl className="facts">
          <dt>버전</dt>
          <dd>{info.version}</dd>
          <dt>데이터 폴더</dt>
          <dd>{info.data_dir}</dd>
        </dl>
        <p className="hint">대화 기록, 배운 절차, 로그가 데이터 폴더에 저장됩니다.</p>
      </section>
      <section>
        <h3>단축키</h3>
        <dl className="facts">
          <dt>새 대화</dt>
          <dd>
            <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>O</kbd> 또는 <kbd>Ctrl</kbd> + <kbd>N</kbd>
          </dd>
          <dt>보내기</dt>
          <dd>
            <kbd>Enter</kbd> (줄 바꿈은 <kbd>Shift</kbd> + <kbd>Enter</kbd>)
          </dd>
          <dt>닫기</dt>
          <dd>
            <kbd>Esc</kbd>
          </dd>
          {info.desktop && (
            <>
              <dt>화면 조작 중단</dt>
              <dd>
                <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>Esc</kbd>
              </dd>
            </>
          )}
        </dl>
      </section>
    </>
  );
}
