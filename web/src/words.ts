// What an approval is about, in the owner's words. The server sends the raw action (a command,
// a path) and the reasons it was stopped; the sentence comes from the reasons, and the raw
// action stays behind "자세히".

/** What an approval names: why it stopped, the raw action, and what the server recognised the
 *  act as (`메일을 보내려고 해요`, `메일 보내기`) when it did. */
interface Asked {
  reasons: string[];
  action: string;
  headline?: string | null;
  noun?: string | null;
}

/** Per reason: what Kairos asks to do, and the same as a short noun phrase for the answered line. */
const REASON: Record<string, [string, string]> = {
  delete: ["파일을 지우려고 해요", "파일 지우기"],
  send: ["밖으로 보내려고 해요", "밖으로 보내기"],
  payment: ["결제하려고 해요", "결제"],
  publish: ["게시하려고 해요", "게시"],
  "system settings": ["컴퓨터 설정을 바꾸려고 해요", "컴퓨터 설정 바꾸기"],
  "writes outside the working directory": ["작업 폴더 밖에 파일을 쓰려고 해요", "작업 폴더 밖에 파일 쓰기"],
  "writes outside the working folder": ["작업 폴더 밖에 파일을 쓰려고 해요", "작업 폴더 밖에 파일 쓰기"],
  "every shell command needs approval": ["명령을 실행하려고 해요", "명령 실행"],
  "screen control": ["화면을 보고 마우스와 키보드를 쓰려고 해요", "화면과 마우스·키보드 쓰기"],
  "sensitive window": ["민감한 창에서 입력하려고 해요", "민감한 창에서 입력하기"],
  "submit on the screen": ["화면에서 보내는 단추를 누르려고 해요", "화면에서 보내기"],
  "declared screen action": ["화면에서 밖으로 보내려고 해요", "화면에서 보내기"],
  "connected tool that may change things": ["연결된 서비스에서 무언가를 바꾸려고 해요", "연결된 서비스에서 바꾸기"],
  "every call to this connected tool needs approval": ["연결된 서비스를 쓰려고 해요", "연결된 서비스 쓰기"],
  "memory write after reading web pages, connected tools or the screen": ["바깥 내용을 본 뒤에 기억을 고치려고 해요", "바깥 내용을 본 뒤 기억 고치기"],
  "every memory write needs approval": ["기억을 고치려고 해요", "기억 고치기"],
  "memory write after reading documents": ["문서를 읽은 뒤에 기억을 고치려고 해요", "문서를 읽은 뒤 기억 고치기"],
  "skill change after reading documents": ["문서를 읽은 뒤에 배운 방법을 고치려고 해요", "문서를 읽은 뒤 배운 방법 고치기"],
  "skill change after reading web pages, connected tools or the screen": ["바깥 내용을 본 뒤에 배운 방법을 고치려고 해요", "바깥 내용을 본 뒤 배운 방법 고치기"],
  "every skill change needs approval": ["배운 방법을 고치려고 해요", "배운 방법 고치기"],
  "creates a schedule that runs on its own and spends money": ["혼자 돌아가는 약속을 만들려고 해요", "혼자 돌아가는 약속 만들기"],
  "promise made after reading documents": ["문서를 읽은 뒤에 약속을 잡으려고 해요", "문서를 읽은 뒤 약속 잡기"],
  "promise made after reading web pages, connected tools or the screen": ["바깥 내용을 본 뒤에 약속을 잡으려고 해요", "바깥 내용을 본 뒤 약속 잡기"],
  "every promise needs approval": ["약속을 잡으려고 해요", "약속 잡기"],
  "every change to what Kairos keeps needs approval": ["부르는 말을 바꾸려고 해요", "부르는 말 바꾸기"],
  "change asked after reading documents": ["문서를 읽은 뒤에 부르는 말을 바꾸려고 해요", "문서를 읽은 뒤 부르는 말 바꾸기"],
  "change asked after reading web pages, connected tools or the screen": ["바깥 내용을 본 뒤에 부르는 말을 바꾸려고 해요", "바깥 내용을 본 뒤 부르는 말 바꾸기"],
  "erasing conversation history always needs his yes": ["대화 기록을 지우려고 해요", "대화 기록 지우기"],
  "touches Kairos's own state": ["Kairos 자신의 설정에 손대려고 해요", "Kairos 설정에 손대기"],
  "obfuscated command": ["알아보기 어렵게 쓴 명령을 실행하려고 해요", "알아보기 어려운 명령 실행"],
  "inline code that cannot be checked": ["미리 확인할 수 없는 코드를 실행하려고 해요", "확인할 수 없는 코드 실행"],
  "script that cannot be checked": ["미리 확인할 수 없는 스크립트를 실행하려고 해요", "확인할 수 없는 스크립트 실행"],
  "downloads and runs code": ["내려받은 코드를 실행하려고 해요", "내려받은 코드 실행"],
  "credential store or browser profile": ["비밀번호 저장소나 브라우저 정보에 손대려고 해요", "비밀번호 저장소나 브라우저 정보 열기"],
};

const SCREEN_ACTION = "Look at the screen and use the mouse and keyboard for this job";

/** One sentence per distinct reason; unknown reasons say only that it asks. */
export function approvalSentences(item: Asked): string[] {
  // What the act actually does comes first when the server recognised it ("메일을 보내려고 해요"),
  // instead of the general line its reason gives.
  if (item.headline) return [item.headline];
  const sentences = [...new Set(item.reasons.map((reason) => REASON[reason]?.[0]).filter((s): s is string => !!s))];
  if (sentences.length > 0) return sentences;
  if (item.action === SCREEN_ACTION) return ["이 일에서 화면을 보고 마우스와 키보드를 쓰려고 해요"];
  return ["허락이 필요한 일을 하려고 해요"];
}

/** A short line for the 확인이 필요해요 index. */
export function approvalTitle(item: Asked): string {
  return approvalSentences(item)[0] ?? "허락이 필요해요";
}

/** What was asked, as a noun phrase: "작업 폴더 밖에 파일 쓰기". */
export function approvalNoun(item: Asked): string {
  if (item.noun) return item.noun;
  const nouns = [...new Set(item.reasons.map((reason) => REASON[reason]?.[1]).filter((s): s is string => !!s))];
  if (nouns.length > 0) return nouns.join(", ");
  if (item.action === SCREEN_ACTION) return "화면과 마우스·키보드 쓰기";
  return "허락이 필요한 일";
}
