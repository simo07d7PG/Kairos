import { useEffect, useRef, useState, type FormEvent, type KeyboardEvent } from "react";
import { Icon } from "./icons";
import { isSendKey, useAutoGrow } from "./useAutoGrow";
import type { Status } from "./types";

interface Props {
  status: Status;
  active: boolean;
  busy: boolean;
  onSend: (text: string) => Promise<boolean>;
  onStop: () => void;
}

function placeholder(status: Status, active: boolean): string {
  if (status === "waiting_approval") return "위의 승인 요청에 먼저 응답해 주세요";
  if (status === "waiting_answer") return "위의 질문에 답해 주세요";
  if (active) return "작업 중입니다. 끝나면 이어서 지시할 수 있어요";
  return "이어서 지시할 내용을 적어 주세요";
}

/** Sticky input under the conversation: follow-up messages, and stop while a task runs. */
export function ChatComposer({ status, active, busy, onSend, onStop }: Props) {
  const [text, setText] = useState("");
  const input = useRef<HTMLTextAreaElement>(null);
  useAutoGrow(input, text, 220);

  // Focus when the conversation opens, and again once it can take input.
  useEffect(() => {
    if (!active && (document.activeElement === document.body || document.activeElement === null)) {
      input.current?.focus();
    }
  }, [active]);

  async function submit(event?: FormEvent) {
    event?.preventDefault();
    if (!text.trim() || active || busy) return;
    if (await onSend(text)) setText("");
  }

  function onKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (isSendKey(event)) {
      event.preventDefault();
      void submit();
    }
  }

  return (
    <form className="chat-composer" onSubmit={submit}>
      <label className="sr-only" htmlFor="follow-up">
        메시지
      </label>
      <textarea
        id="follow-up"
        ref={input}
        value={text}
        onChange={(event) => setText(event.target.value)}
        onKeyDown={onKeyDown}
        placeholder={placeholder(status, active)}
        rows={1}
        disabled={active}
      />
      {active ? (
        <button type="button" className="send-button stop" onClick={onStop} aria-label="중단" title="중단">
          <Icon name="stop" size={18} />
        </button>
      ) : (
        <button
          type="submit"
          className="send-button"
          disabled={!text.trim() || busy}
          aria-label="보내기"
          title="보내기 (Enter)"
        >
          <Icon name="send" size={18} />
        </button>
      )}
    </form>
  );
}
