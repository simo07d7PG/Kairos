import { useEffect, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import {
  AttachButton,
  StagedChips,
  blockedReason,
  pasteImages,
  useAttachments,
  useDropZone,
} from "./Attachments";
import { Icon } from "./icons";
import { VoiceButton, VoiceStatus, useVoice } from "./Voice";
import { isSendKey, useAutoGrow } from "./useAutoGrow";
import type { Info, Status } from "./types";

interface Props {
  info: Info | null;
  status: Status;
  active: boolean;
  busy: boolean;
  onSend: (text: string, uploads: string[]) => Promise<boolean>;
  onStop: () => void;
}

export function placeholder(status: Status, active: boolean): string {
  if (status === "waiting_approval") return "승인 요청은 위 카드에서 응답하세요 (메시지는 그 뒤에 전달)";
  if (status === "waiting_answer") return "질문은 위 카드에서 답하세요 (메시지는 그 뒤에 전달)";
  if (active) return "작업 중에도 지시를 보낼 수 있어요";
  return "이어서 지시할 내용을 적어 주세요";
}

/** Sticky input under the conversation: follow-up messages, and stop while a task runs. */
export function ChatComposer({ info, status, active, busy, onSend, onStop }: Props) {
  const [text, setText] = useState("");
  const input = useRef<HTMLTextAreaElement>(null);
  const attachments = useAttachments();
  const drop = useDropZone(attachments.add, true);
  useAutoGrow(input, text, 220);
  const voice = useVoice({ info, input, setText });

  // Focus when the conversation opens, and again once it can take input.
  useEffect(() => {
    if (!active && (document.activeElement === document.body || document.activeElement === null)) {
      input.current?.focus();
    }
  }, [active]);

  async function submit(event?: FormEvent) {
    event?.preventDefault();
    if (!text.trim() || busy || attachments.uploading || attachments.failed) return;
    voice.stop();
    if (await onSend(text, attachments.ids)) {
      setText("");
      attachments.clear();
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

  return (
    <form className={`chat-composer ${drop.dragging ? "dragging" : ""}`} onSubmit={submit} {...drop.handlers}>
      {drop.dragging && (
        <div className="drop-hint" aria-hidden="true">
          <Icon name="paperclip" size={20} /> 여기에 놓으면 첨부합니다
        </div>
      )}
      <StagedChips attachments={attachments} />
      <VoiceStatus voice={voice} />
      <div className="composer-row">
      <AttachButton onFiles={attachments.add} disabled={busy} />
      <VoiceButton voice={voice} disabled={busy} />
      <label className="sr-only" htmlFor="follow-up">
        메시지
      </label>
      <textarea
        id="follow-up"
        ref={input}
        value={text}
        onChange={(event) => setText(event.target.value)}
        onKeyDown={onKeyDown}
        onPaste={(event) => pasteImages(event, attachments.add)}
        placeholder={placeholder(status, active)}
        rows={1}
      />
      {active && (
        <button type="button" className="send-button stop" onClick={onStop} aria-label="중단" title="중단">
          <Icon name="stop" size={18} />
        </button>
      )}
      <button
        type="submit"
        className="send-button"
        disabled={!text.trim() || busy || blocked !== null}
        aria-label={active ? "추가 지시 보내기" : "보내기"}
        title={blocked ?? (active ? "추가 지시 보내기 (Enter)" : "보내기 (Enter)")}
      >
        <Icon name="send" size={18} />
      </button>
      </div>
    </form>
  );
}
