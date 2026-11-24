import { useEffect, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import { api, isRemote } from "./api";
import {
  AttachButton,
  StagedChips,
  blockedReason,
  pasteImages,
  useAttachments,
  useDropZone,
} from "./Attachments";
import { OptionsControl, isCustomized } from "./ConversationOptions";
import { FolderChip } from "./FolderChip";
import { Icon } from "./icons";
import { VoiceButton, VoiceStatus, useVoice } from "./Voice";
import { KEYS, readStored, rememberFolder, writeStored } from "./storage";
import type { Info, Project, TaskOptions, TaskSummary } from "./types";
import { isSendKey, useAutoGrow } from "./useAutoGrow";

interface Props {
  info: Info | null;
  /** Conversations started here belong to this project and begin in its folder. */
  project: Project | null;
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

export function Home({ info, project, focusSignal, onStarted }: Props) {
  const [prompt, setPrompt] = useState("");
  const [workdir, setWorkdir] = useState(() => readStored(KEYS.workdir) ?? "");
  const [recentSignal, setRecentSignal] = useState(0);
  const [askEveryCommand, setAskEveryCommand] = useState(() => readStored(KEYS.askEveryCommand) === "1");
  const [options, setOptions] = useState<TaskOptions>({});
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const attachments = useAttachments();
  const drop = useDropZone(attachments.add, !busy);
  useAutoGrow(input, prompt, 320);
  const voice = useVoice({ info, input, setText: setPrompt });

  useEffect(() => {
    input.current?.focus();
  }, [focusSignal]);

  // A project's folder is preselected; without one the last folder used comes back.
  const projectId = project?.id ?? null;
  const projectFolder = project?.workdir ?? null;
  useEffect(() => {
    setWorkdir(projectFolder ?? readStored(KEYS.workdir) ?? "");
  }, [projectId, projectFolder]);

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
    if (!prompt.trim() || busy || attachments.uploading || attachments.failed) return;
    voice.stop();
    setBusy(true);
    setError(null);
    try {
      const task = await api.start(
        prompt,
        remote ? "" : workdir,
        askEveryCommand,
        attachments.ids,
        projectId,
        !remote && isCustomized(options) ? options : null,
      );
      if (task.workdir) rememberFolder(task.workdir);
      setRecentSignal((value) => value + 1);
      setPrompt("");
      setOptions({});
      attachments.clear();
      onStarted(task);
    } catch (err) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setBusy(false);
    }
  }

  function onKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (voice.onKey(event)) return;
    if (isSendKey(event)) {
      event.preventDefault();
      void submit();
    }
  }

  const blocked = blockedReason(attachments);
  // A paired phone works in the PC's default folder or a project's; it cannot name folders or tools.
  const remote = isRemote();

  return (
    <div className="home">
      <div className="home-inner">
        <h1>무엇을 맡길까요?</h1>
        {info && <p className="home-sub">{describeTools(info)}</p>}
        {project && (
          <p className="home-project">
            <Icon name="folder" size={14} />
            <span>
              프로젝트 <strong>{project.name}</strong>에서 시작합니다
              {project.instructions.trim() ? " · 프로젝트 지침이 적용됩니다" : ""}
            </span>
          </p>
        )}
        {info?.mcp
          .filter((server) => server.error)
          .map((server) => (
            <p key={server.name} className="banner warn">
              연결 도구 <code>{server.name}</code>를 쓸 수 없습니다: {server.error}
            </p>
          ))}
        {info?.desktop && !remote && <p className="hint">화면 조작이 켜져 있습니다. 언제든 Ctrl+Alt+Esc로 멈출 수 있습니다.</p>}

        <form className={`prompt-card ${drop.dragging ? "dragging" : ""}`} onSubmit={submit} {...drop.handlers}>
          {drop.dragging && (
            <div className="drop-hint" aria-hidden="true">
              <Icon name="paperclip" size={20} /> 여기에 놓으면 첨부합니다
            </div>
          )}
          <StagedChips attachments={attachments} />
          <label className="sr-only" htmlFor="prompt">
            업무 내용
          </label>
          <textarea
            id="prompt"
            ref={input}
            value={prompt}
            onChange={(event) => setPrompt(event.target.value)}
            onKeyDown={onKeyDown}
            onPaste={(event) => pasteImages(event, attachments.add)}
            placeholder="Kairos에게 맡길 업무를 적어 주세요"
            rows={3}
            autoFocus
          />
          <VoiceStatus voice={voice} />
          <div className="prompt-bar">
            <AttachButton onFiles={attachments.add} disabled={busy} />
            <VoiceButton voice={voice} disabled={busy} />
            {!remote && (
              <FolderChip
                info={info}
                workdir={workdir}
                onChange={changeWorkdir}
                onDone={() => input.current?.focus()}
                recentSignal={recentSignal}
              />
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
            {info && !remote && <OptionsControl info={info} value={options} onChange={setOptions} disabled={busy} />}
            <span className="grow" />
            <button
              type="submit"
              className="send-button"
              disabled={!prompt.trim() || busy || blocked !== null}
              aria-label={busy ? "시작하는 중" : "보내기"}
              title={blocked ?? "보내기 (Enter)"}
            >
              <Icon name="send" size={18} />
            </button>
          </div>
        </form>
        <p className="hint home-hint">
          {remote
            ? "보내기 버튼으로 업무를 맡깁니다. 작업 폴더 밖에 파일을 쓸 때는 먼저 묻습니다."
            : "Enter로 보내고 Shift+Enter로 줄을 바꿉니다. 작업 폴더 밖에 파일을 쓸 때는 먼저 묻습니다."}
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
