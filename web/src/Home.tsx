import { useEffect, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import { api } from "./api";
import { folderName } from "./format";
import { Icon } from "./icons";
import { KEYS, readStored, writeStored } from "./storage";
import type { Info, TaskSummary } from "./types";
import { isSendKey, useAutoGrow } from "./useAutoGrow";

interface Props {
  info: Info | null;
  /** Changes whenever the user asks for a new conversation, to refocus the input. */
  focusSignal: number;
  onStarted: (task: TaskSummary) => void;
}

const SUGGESTIONS = [
  "이 폴더의 PDF 영수증을 읽고 월별 지출을 정리한 summary.csv를 만들어줘",
  "다운로드 폴더에서 30일 넘은 설치 파일 목록을 정리해서 보여줘",
  "이 저장소의 실패하는 테스트를 찾아서 고쳐줘",
];

function describeTools(info: Info): string {
  const parts = [info.model, "업무당 최대 $" + info.per_task_usd.toFixed(2)];
  if (info.desktop) parts.push("화면 조작");
  if (info.web) parts.push("웹 검색");
  const connected = info.mcp.filter((server) => server.tools !== null).length;
  if (connected > 0) parts.push("연결 도구 " + connected + "개");
  return parts.join(" · ");
}

export function Home({ info, focusSignal, onStarted }: Props) {
  const [prompt, setPrompt] = useState("");
  const [workdir, setWorkdir] = useState(() => readStored(KEYS.workdir) ?? "");
  const [editingDir, setEditingDir] = useState(false);
  const [askEveryCommand, setAskEveryCommand] = useState(() => readStored(KEYS.askEveryCommand) === "1");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const dirInput = useRef<HTMLInputElement>(null);
  useAutoGrow(input, prompt, 320);

  useEffect(() => {
    input.current?.focus();
  }, [focusSignal]);

  useEffect(() => {
    if (editingDir) dirInput.current?.select();
  }, [editingDir]);

  function changeWorkdir(value: string) {
    setWorkdir(value);
    writeStored(KEYS.workdir, value.trim() || null);
  }

  function toggleAsk() {
    const next = !askEveryCommand;
    setAskEveryCommand(next);
    writeStored(KEYS.askEveryCommand, next ? "1" : null);
  }

  async function submit(event?: FormEvent) {
    event?.preventDefault();
    if (!prompt.trim() || busy) return;
    setBusy(true);
    setError(null);
    try {
      const task = await api.start(prompt, workdir, askEveryCommand);
      setPrompt("");
      onStarted(task);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  function onKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (isSendKey(event)) {
      event.preventDefault();
      void submit();
    }
  }

  const defaultDir = info?.default_workdir ?? "";
  const shownDir = workdir.trim() || defaultDir;

  return (
    <div className="home">
      <div className="home-inner">
        <h1>무엇을 맡길까요?</h1>
        {info && <p className="home-sub">{describeTools(info)}</p>}
        {info?.mcp
          .filter((server) => server.error)
          .map((server) => (
            <p key={server.name} className="banner warn">
              연결 도구 <code>{server.name}</code>를 쓸 수 없습니다: {server.error}
            </p>
          ))}
        {info?.desktop && <p className="hint">화면 조작이 켜져 있습니다. 언제든 Ctrl+Alt+Esc로 멈출 수 있습니다.</p>}

        <form className="prompt-card" onSubmit={submit}>
          <label className="sr-only" htmlFor="prompt">
            업무 내용
          </label>
          <textarea
            id="prompt"
            ref={input}
            value={prompt}
            onChange={(event) => setPrompt(event.target.value)}
            onKeyDown={onKeyDown}
            placeholder="Kairos에게 맡길 업무를 적어 주세요"
            rows={3}
            autoFocus
          />
          <div className="prompt-bar">
            {editingDir ? (
              <input
                ref={dirInput}
                className="dir-input"
                value={workdir}
                onChange={(event) => changeWorkdir(event.target.value)}
                onBlur={() => setEditingDir(false)}
                onKeyDown={(event) => {
                  if (event.key === "Enter" || event.key === "Escape") {
                    event.preventDefault();
                    event.stopPropagation();
                    setEditingDir(false);
                    input.current?.focus();
                  }
                }}
                placeholder={defaultDir || "기본 폴더"}
                aria-label="작업 폴더 경로"
                spellCheck={false}
              />
            ) : (
              <button
                type="button"
                className="chip-button"
                onClick={() => setEditingDir(true)}
                title={workdir.trim() ? `작업 폴더: ${workdir}` : `기본 작업 폴더: ${defaultDir}`}
                aria-label={`작업 폴더 ${shownDir || "기본 폴더"}, 눌러서 바꾸기`}
              >
                <Icon name="folder" size={15} />
                <span className="chip-text">{shownDir ? folderName(shownDir) : "기본 폴더"}</span>
              </button>
            )}
            <button
              type="button"
              className={`chip-button toggle ${askEveryCommand ? "on" : ""}`}
              aria-pressed={askEveryCommand}
              onClick={toggleAsk}
              title="켜면 모든 명령을 실행하기 전에 확인합니다"
            >
              <Icon name="check" size={14} />
              <span className="chip-text">모든 명령 확인</span>
            </button>
            <span className="grow" />
            <button
              type="submit"
              className="send-button"
              disabled={!prompt.trim() || busy}
              aria-label={busy ? "시작하는 중" : "보내기"}
              title="보내기 (Enter)"
            >
              <Icon name="send" size={18} />
            </button>
          </div>
        </form>
        <p className="hint home-hint">
          Enter로 보내고 Shift+Enter로 줄을 바꿉니다. 작업 폴더 밖에 파일을 쓸 때는 먼저 묻습니다.
        </p>
        {error && (
          <p className="banner bad" role="alert">
            {error}
          </p>
        )}
        {!prompt && (
          <div className="suggestions" aria-label="예시">
            {SUGGESTIONS.map((suggestion) => (
              <button
                type="button"
                key={suggestion}
                className="suggestion"
                onClick={() => {
                  setPrompt(suggestion);
                  input.current?.focus();
                }}
              >
                {suggestion}
              </button>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
