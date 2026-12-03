// The one input. It is never disabled: what is typed goes to the desk, which answers at once
// even while a job runs and passes words meant for the job on as they are. After 답하기 on a
// question card, what is typed answers that card.

import { useEffect, useRef, useState, type FormEvent, type KeyboardEvent, type ReactNode } from "react";
import { AttachButton, StagedChips, blockedReason, pasteImages, useAttachments, useDropZone } from "./Attachments";
import { ComposerFoot } from "./ComposerFoot";
import { Icon } from "./icons";
import { headline } from "./threadView";
import type { DeskView, Info } from "./types";
import { isSendKey, useAutoGrow } from "./useAutoGrow";
import { VoiceButton, VoiceStatus, useVoice } from "./Voice";

interface Props {
  info: Info | null;
  /** The question the next send answers, if any. */
  reply: { question: string } | null;
  onPlainMessage: () => void;
  /** A job is at work: the desk still answers, and can pass words on to it. */
  jobRunning: boolean;
  placeholder: string;
  /** Changes when something asks the composer to take the focus. */
  focusSignal: number;
  error: string | null;
  /** Text to put in the box (a suggestion pressed), with a nonce so the same one can come again. */
  fill?: { text: string; nonce: number } | null;
  /** The server is away: plain words wait and go when it is back; an answer cannot wait. */
  offline?: boolean;
  /** Shown above the input, e.g. that this is an older conversation. */
  context?: ReactNode;
  /** `answering`: the text answers the question card the composer is set to. */
  onSend: (text: string, uploads: string[], answering: boolean) => Promise<boolean>;
  /** The desk's live state: the model and the context shown under the box. */
  desk?: DeskView | null;
  onOpenModelSettings?: () => void;
  onAuthError?: () => void;
}

export function Composer({
  info,
  reply,
  onPlainMessage,
  jobRunning,
  placeholder,
  focusSignal,
  error,
  fill = null,
  offline = false,
  context,
  onSend,
  desk = null,
  onOpenModelSettings = () => undefined,
  onAuthError = () => undefined,
}: Props) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const input = useRef<HTMLTextAreaElement>(null);
  const attachments = useAttachments();
  const drop = useDropZone(attachments.add, true);
  useAutoGrow(input, text, 200);
  const voice = useVoice({ info, input, setText });

  useEffect(() => {
    if (focusSignal > 0) input.current?.focus();
  }, [focusSignal]);

  useEffect(() => {
    if (!fill) return;
    setText(fill.text);
    const element = input.current;
    if (!element) return;
    element.focus();
    window.requestAnimationFrame(() => element.setSelectionRange(fill.text.length, fill.text.length));
  }, [fill]);

  const answering = reply !== null && attachments.items.length === 0;

  async function submit(event?: FormEvent) {
    event?.preventDefault();
    if (!text.trim() || busy || attachments.uploading || attachments.failed) return;
    voice.stop();
    setBusy(true);
    try {
      if (await onSend(text, attachments.ids, answering)) {
        setText("");
        attachments.clear();
      }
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
  let note: ReactNode = null;
  if (reply && answering && offline) {
    note = (
      <p className="k-composer-note is-error">
        <Icon name="clock" size={14} />
        <span>연결이 끊겨 있어서 답은 다시 이어진 뒤에 보낼 수 있어요.</span>
        <button type="button" className="k-link" onClick={onPlainMessage}>
          답 말고 그냥 말하기
        </button>
      </p>
    );
  } else if (reply && answering) {
    note = (
      <p className="k-composer-note is-reply">
        <Icon name="ask" size={15} />
        <span>
          질문에 답하는 중: <b>{headline(reply.question, 48)}</b>
        </span>
        <button type="button" className="k-link" onClick={onPlainMessage}>
          답 말고 그냥 말하기
        </button>
      </p>
    );
  } else if (reply) {
    note = <p className="k-composer-note">파일이 있어서 답이 아니라 말로 보낼게요. 질문은 그대로 남아 있어요.</p>;
  } else if (offline) {
    note = (
      <p className="k-composer-note is-offline">
        <Icon name="clock" size={14} />
        연결이 끊겨 있어요. 보내시면 다시 이어지는 대로 보낼게요.
      </p>
    );
  } else if (jobRunning) {
    note = <p className="k-composer-note">일하는 중에도 말씀하시면 바로 답해요.</p>;
  }

  return (
    <div className="k-composer-wrap">
      <form className={`k-composer ${drop.dragging ? "is-dragging" : ""} ${answering ? "is-answering" : ""}`} onSubmit={submit} {...drop.handlers}>
        {drop.dragging && (
          <div className="k-drop" aria-hidden="true">
            <Icon name="paperclip" size={20} /> 여기에 놓으면 붙여요
          </div>
        )}
        {context}
        {note}
        {error && (
          <p className="k-composer-note is-error" role="alert">
            {error}
          </p>
        )}
        <StagedChips attachments={attachments} />
        <VoiceStatus voice={voice} />
        <div className="k-composer-row">
          <AttachButton onFiles={attachments.add} />
          <label className="sr-only" htmlFor="k-say">
            {answering ? "질문에 답하기" : "Kairos에게 말하기"}
          </label>
          <textarea
            id="k-say"
            ref={input}
            value={text}
            rows={1}
            placeholder={answering ? "답을 적어 주세요" : placeholder}
            onChange={(event) => setText(event.target.value)}
            onKeyDown={onKeyDown}
            onPaste={(event) => pasteImages(event, attachments.add)}
          />
          <VoiceButton voice={voice} />
          <button
            type="submit"
            className="k-send"
            disabled={!text.trim() || busy || blocked !== null}
            aria-label={answering ? "답 보내기" : "보내기"}
            title={blocked ?? (answering ? "답 보내기 (Enter)" : "보내기 (Enter)")}
          >
            <Icon name="send" size={18} />
          </button>
        </div>
      </form>
      <ComposerFoot desk={desk} onOpenSettings={onOpenModelSettings} onAuthError={onAuthError} />
    </div>
  );
}
