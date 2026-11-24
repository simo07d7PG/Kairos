import { useEffect, useRef, useState } from "react";
import { KeyForm } from "./KeyForm";
import { SettingsConnections } from "./SettingsConnections";
import { Icon, type IconName } from "./icons";
import { About } from "./SettingsAbout";
import { SettingsApp } from "./SettingsApp";
import { SettingsGeneral } from "./SettingsGeneral";
import { SettingsMemory } from "./SettingsMemory";
import { SettingsProactive } from "./SettingsProactive";
import { SettingsRemote } from "./SettingsRemote";
import { SettingsRules } from "./SettingsRules";
import { SettingsSecurity } from "./SettingsSecurity";
import { SettingsSkills } from "./SettingsSkills";
import { SettingsUsage } from "./SettingsUsage";
import type { Info } from "./types";

interface Props {
  info: Info;
  onChanged: () => void;
  onClose: () => void;
  onAuthError: () => void;
  /** Opens a conversation (from the usage list) and closes the settings. */
  onOpenTask: (id: string) => void;
  /** The section to show first. */
  initial?: Section;
}

export type Section = "general" | "connections" | "proactive" | "app" | "remote" | "security" | "key" | "memory" | "skills" | "rules" | "usage" | "about";

const SECTIONS: { id: Section; label: string; icon: IconName }[] = [
  { id: "general", label: "일반", icon: "sliders" },
  { id: "connections", label: "연결", icon: "plug" },
  { id: "proactive", label: "능동성", icon: "spark" },
  { id: "app", label: "앱", icon: "bell" },
  { id: "remote", label: "원격 접속", icon: "phone" },
  { id: "security", label: "보안", icon: "shield" },
  { id: "key", label: "API 키", icon: "key" },
  { id: "memory", label: "기억", icon: "bookmark" },
  { id: "skills", label: "배운 절차", icon: "book" },
  { id: "rules", label: "승인 규칙", icon: "shield" },
  { id: "usage", label: "사용량", icon: "chart" },
  { id: "about", label: "정보", icon: "info" },
];

function keyStatus(info: Info): string {
  if (!info.api_key) return "없음";
  if (info.key_source === "env") return "있음 (환경 변수 ANTHROPIC_API_KEY)";
  if (info.key_source === "store") return "있음 (Windows 자격 증명 관리자)";
  return "있음";
}

export function Settings({ info, onChanged, onClose, onAuthError, onOpenTask, initial = "general" }: Props) {
  const [section, setSection] = useState<Section>(initial);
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
          {section === "general" && <SettingsGeneral info={info} onChanged={onChanged} onAuthError={onAuthError} />}
          {section === "connections" && <SettingsConnections info={info} onChanged={onChanged} onAuthError={onAuthError} />}
          {section === "proactive" && (
            <SettingsProactive onChanged={onChanged} onAuthError={onAuthError} onOpenTask={onOpenTask} onGoToApp={() => setSection("app")} />
          )}
          {section === "app" && <SettingsApp info={info} onChanged={onChanged} onAuthError={onAuthError} />}
          {section === "remote" && <SettingsRemote onAuthError={onAuthError} />}
          {section === "security" && <SettingsSecurity info={info} onChanged={onChanged} onAuthError={onAuthError} />}
          {section === "key" && (
            <section>
              <h3>Claude API 키</h3>
              <p className="hint">현재: {keyStatus(info)}</p>
              <KeyForm info={info} onChanged={onChanged} compact />
            </section>
          )}
          {section === "memory" && <SettingsMemory info={info} onAuthError={onAuthError} />}
          {section === "skills" && <SettingsSkills info={info} onAuthError={onAuthError} />}
          {section === "rules" && <SettingsRules onAuthError={onAuthError} />}
          {section === "usage" && <SettingsUsage onAuthError={onAuthError} onOpenTask={onOpenTask} />}
          {section === "about" && <About info={info} onChanged={onChanged} onAuthError={onAuthError} />}
        </div>
      </div>
    </div>
  );
}
