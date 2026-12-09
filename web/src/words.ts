// What an approval is about, in the owner's words. The server sends the raw action (a command,
// a path) and the reasons it was stopped; the sentence comes from the reasons, and the raw
// action stays behind "자세히".

/** What an approval names: why it stopped, the raw action, and what the server recognised the
 *  act as (`메일 발송 요청`, `메일 보내기`) when it did. */
interface Asked {
  reasons: string[];
  action: string;
  headline?: string | null;
  noun?: string | null;
}

/** Per reason: what Kairos asks to do, and the same as a short noun phrase for the answered line. */
const REASON: Record<string, [string, string]> = {
  delete: ["파일 삭제 요청", "파일 지우기"],
  send: ["외부 전송 요청", "밖으로 보내기"],
  payment: ["결제 요청", "결제"],
  publish: ["게시 요청", "게시"],
  "system settings": ["컴퓨터 설정 변경 요청", "컴퓨터 설정 바꾸기"],
  "writes outside the working directory": ["작업 폴더 밖 파일 쓰기 요청", "작업 폴더 밖에 파일 쓰기"],
  "writes outside the working folder": ["작업 폴더 밖 파일 쓰기 요청", "작업 폴더 밖에 파일 쓰기"],
  "every shell command needs approval": ["명령 실행 요청", "명령 실행"],
  "screen control": ["화면 보기와 마우스·키보드 사용 요청", "화면과 마우스·키보드 쓰기"],
  "sensitive window": ["민감한 창에서 입력 요청", "민감한 창에서 입력하기"],
  "submit on the screen": ["화면의 보내기 단추 누르기 요청", "화면에서 보내기"],
  "declared screen action": ["화면에서 외부 전송 요청", "화면에서 보내기"],
  "connected tool that may change things": ["연결된 서비스에서 변경 요청", "연결된 서비스에서 바꾸기"],
  "every call to this connected tool needs approval": ["연결된 서비스 사용 요청", "연결된 서비스 쓰기"],
  "memory write after reading web pages, connected tools or the screen": ["바깥 내용을 본 뒤 기억 수정 요청", "바깥 내용을 본 뒤 기억 고치기"],
  "every memory write needs approval": ["기억 수정 요청", "기억 고치기"],
  "memory write after reading documents": ["문서를 읽은 뒤 기억 수정 요청", "문서를 읽은 뒤 기억 고치기"],
  "skill change after reading documents": ["문서를 읽은 뒤 배운 방법 수정 요청", "문서를 읽은 뒤 배운 방법 고치기"],
  "skill change after reading web pages, connected tools or the screen": ["바깥 내용을 본 뒤 배운 방법 수정 요청", "바깥 내용을 본 뒤 배운 방법 고치기"],
  "every skill change needs approval": ["배운 방법 수정 요청", "배운 방법 고치기"],
  "creates a schedule that runs on its own and spends money": ["혼자 돌아가는 약속 만들기 요청", "혼자 돌아가는 약속 만들기"],
  "promise made after reading documents": ["문서를 읽은 뒤 약속 잡기 요청", "문서를 읽은 뒤 약속 잡기"],
  "promise made after reading web pages, connected tools or the screen": ["바깥 내용을 본 뒤 약속 잡기 요청", "바깥 내용을 본 뒤 약속 잡기"],
  "every promise needs approval": ["약속 잡기 요청", "약속 잡기"],
  "every change to what Kairos keeps needs approval": ["부르는 말 변경 요청", "부르는 말 바꾸기"],
  "change asked after reading documents": ["문서를 읽은 뒤 부르는 말 변경 요청", "문서를 읽은 뒤 부르는 말 바꾸기"],
  "change asked after reading web pages, connected tools or the screen": ["바깥 내용을 본 뒤 부르는 말 변경 요청", "바깥 내용을 본 뒤 부르는 말 바꾸기"],
  "erasing conversation history always needs his yes": ["대화 기록 삭제 요청", "대화 기록 지우기"],
  "touches Kairos's own state": ["Kairos 자체 설정 접근 요청", "Kairos 설정에 손대기"],
  "obfuscated command": ["알아보기 어렵게 쓴 명령 실행 요청", "알아보기 어려운 명령 실행"],
  "inline code that cannot be checked": ["미리 확인할 수 없는 코드 실행 요청", "확인할 수 없는 코드 실행"],
  "script that cannot be checked": ["미리 확인할 수 없는 스크립트 실행 요청", "확인할 수 없는 스크립트 실행"],
  "downloads and runs code": ["내려받은 코드 실행 요청", "내려받은 코드 실행"],
  "credential store or browser profile": ["비밀번호 저장소나 브라우저 정보 접근 요청", "비밀번호 저장소나 브라우저 정보 열기"],
};

const SCREEN_ACTION = "Look at the screen and use the mouse and keyboard for this job";

/** One sentence per distinct reason; unknown reasons say only that it asks. */
export function approvalSentences(item: Asked): string[] {
  // What the act actually does comes first when the server recognised it ("메일 발송 요청"),
  // instead of the general line its reason gives.
  if (item.headline) return [item.headline];
  const sentences = [...new Set(item.reasons.map((reason) => REASON[reason]?.[0]).filter((s): s is string => !!s))];
  if (sentences.length > 0) return sentences;
  if (item.action === SCREEN_ACTION) return ["이 일에서 화면 보기와 마우스·키보드 사용 요청"];
  return ["허락이 필요한 일 요청"];
}

/** A short line for the 확인 필요 index. */
export function approvalTitle(item: Asked): string {
  return approvalSentences(item)[0] ?? "허락 필요";
}

/** What was asked, as a noun phrase: "작업 폴더 밖에 파일 쓰기". */
export function approvalNoun(item: Asked): string {
  if (item.noun) return item.noun;
  const nouns = [...new Set(item.reasons.map((reason) => REASON[reason]?.[1]).filter((s): s is string => !!s))];
  if (nouns.length > 0) return nouns.join(", ");
  if (item.action === SCREEN_ACTION) return "화면과 마우스·키보드 쓰기";
  return "허락이 필요한 일";
}
