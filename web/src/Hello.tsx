// The first words: the first run without an API key (one field in the middle of the window),
// and the empty conversation once there is a key (a greeting and three things to try).

import { CONSOLE_URL, KeyForm } from "./KeyForm";
import { Icon, type IconName } from "./icons";
import { Mark } from "./Mark";
import type { Info } from "./types";

/** The first run: no key yet. The rail and the tabs are hidden; this is the only thing to do. */
export function FirstRun({ info, onChanged }: { info: Info; onChanged: () => void }) {
  return (
    <div className="k-hero">
      <div className="k-hero-in">
        <Mark size={44} />
        <h1>
          안녕하세요, Kairos예요.
          <br />
          먼저 Claude API 키를 넣어 주세요.
        </h1>
        {info.can_save_key && <p>키는 이 PC의 자격 증명 관리자에만 저장되고 밖으로 나가지 않아요.</p>}
        <KeyForm info={info} onChanged={onChanged} variant="hero" />
        <p className="k-hero-fine">
          키가 없으신가요?{" "}
          <a href={CONSOLE_URL} target="_blank" rel="noreferrer">
            console.anthropic.com에서 만들기
          </a>{" "}
          · 2분 걸려요
        </p>
      </div>
    </div>
  );
}

const SUGGESTIONS: { text: string; kind: string; icon: IconName }[] = [
  { text: "다운로드 폴더 날짜별로 정리해 줘", kind: "파일", icon: "folder" },
  { text: "내일 아침 9시에 회의자료 확인하라고 알려 줘", kind: "약속", icon: "clock" },
  { text: "이 PDF 세 줄로 요약해 줘", kind: "첨부", icon: "paperclip" },
];

/** The empty thread: a first word and, once Kairos can work, three things to try. On a fresh data
 *  directory the key starts the first run: Kairos checks it, then greets him. */
export function Hello({
  starting,
  startError,
  records,
  onRetry,
  onChangeKey,
  onRecords,
  onSuggest,
}: {
  starting: "idle" | "busy" | "failed";
  startError: string | null;
  records: number;
  onRetry: () => void;
  onChangeKey: () => void;
  onRecords: () => void;
  onSuggest: (text: string) => void;
}) {
  return (
    <div className="k-hello">
      <article className="k-turn">
        <Mark size={28} className={`k-turn-mark ${starting === "busy" ? "is-live" : ""}`} />
        <div className="k-turn-body">
          <p className="k-by">Kairos</p>
          <div className="k-say">
            {starting === "busy" ? (
              <p>키를 확인하고 있어요. 곧 인사드릴게요.</p>
            ) : starting === "failed" ? (
              <p>받은 키로 Claude API에 물어봤는데 답이 오지 않았어요.</p>
            ) : (
              <p>안녕하세요, Kairos예요. 맡기실 일이나 궁금한 걸 아래에 적어 주세요. 파일은 끌어다 놓으시면 돼요.</p>
            )}
          </div>
          {starting === "failed" && (
            <div className="k-card k-ask is-turn k-key">
              <p className="k-ask-text">키가 맞는지, 인터넷에 연결돼 있는지 확인하고 다시 눌러 주세요.</p>
              {startError && <p className="k-meta">{startError}</p>}
              <div className="k-acts">
                <button type="button" className="k-btn is-primary" onClick={onRetry}>
                  다시 확인하기
                </button>
                <button type="button" className="k-btn" onClick={onChangeKey}>
                  키 바꾸기
                </button>
              </div>
            </div>
          )}
          {records > 0 && (
            <p className="k-quiet">
              예전 대화와 끝난 일 {records}개는 설정의 지난 기록에 있어요.{" "}
              <button type="button" className="k-link" onClick={onRecords}>
                지난 기록 열기
              </button>
            </p>
          )}
        </div>
      </article>
      {starting === "idle" && (
        <section className="k-sugs" aria-labelledby="k-sugs-title">
          <h2 id="k-sugs-title">무엇을 맡겨 볼까요?</h2>
          <ul>
            {SUGGESTIONS.map((item) => (
              <li key={item.text}>
                <button type="button" className="k-sug" onClick={() => onSuggest(item.text)}>
                  <Icon name={item.icon} size={18} />
                  <span>{item.text}</span>
                  <small>{item.kind}</small>
                </button>
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}
