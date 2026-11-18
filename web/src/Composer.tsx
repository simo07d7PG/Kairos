import { useState, type FormEvent, type KeyboardEvent } from "react";
import { api } from "./api";
import type { Info, TaskSummary } from "./types";

interface Props {
  info: Info | null;
  onStarted: (task: TaskSummary) => void;
}

const EXAMPLES = [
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

export function Composer({ info, onStarted }: Props) {
  const [prompt, setPrompt] = useState("");
  const [workdir, setWorkdir] = useState("");
  const [askEveryCommand, setAskEveryCommand] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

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
    if (event.key === "Enter" && (event.ctrlKey || event.metaKey)) {
      event.preventDefault();
      void submit();
    }
  }

  return (
    <form className="composer" onSubmit={submit}>
      <h1>무엇을 맡길까요?</h1>
      {info?.mcp
        .filter((server) => server.error)
        .map((server) => (
          <p key={server.name} className="banner warn">
            연결 도구 <code>{server.name}</code>를 쓸 수 없습니다: {server.error}
          </p>
        ))}
      {info?.desktop && <p className="hint">화면 조작이 켜져 있습니다. 언제든 Ctrl+Alt+Esc로 멈출 수 있습니다.</p>}
      {info && !info.api_key && (
        <p className="banner warn" role="alert">
          API 키가 없습니다. 위의 설정에서 키를 저장하거나 <code>ANTHROPIC_API_KEY</code>를 설정한 뒤 다시 시도하세요.
        </p>
      )}
      <label className="field">
        <span className="label">업무</span>
        <textarea
          id="prompt"
          value={prompt}
          onChange={(event) => setPrompt(event.target.value)}
          onKeyDown={onKeyDown}
          placeholder={EXAMPLES[0]}
          rows={6}
          autoFocus
        />
      </label>
      <div className="examples" aria-label="예시">
        {EXAMPLES.map((example) => (
          <button type="button" key={example} className="example" onClick={() => setPrompt(example)}>
            {example}
          </button>
        ))}
      </div>
      <label className="field">
        <span className="label">작업 폴더</span>
        <input
          id="workdir"
          value={workdir}
          onChange={(event) => setWorkdir(event.target.value)}
          placeholder={info?.default_workdir ?? "기본 폴더"}
          spellCheck={false}
        />
        <span className="hint">비워 두면 기본 폴더에서 작업합니다. 이 폴더 밖에 파일을 쓸 때는 먼저 묻습니다.</span>
      </label>
      <label className="check">
        <input
          id="ask-every-command"
          type="checkbox"
          checked={askEveryCommand}
          onChange={(event) => setAskEveryCommand(event.target.checked)}
        />
        <span>모든 명령을 실행 전에 확인</span>
      </label>
      {error && (
        <p className="banner bad" role="alert">
          {error}
        </p>
      )}
      <div className="actions">
        <span className="hint">{info ? describeTools(info) : ""}</span>
        <button type="submit" className="primary" disabled={!prompt.trim() || busy}>
          {busy ? "시작하는 중…" : "맡기기"}
          <kbd>Ctrl+Enter</kbd>
        </button>
      </div>
    </form>
  );
}
