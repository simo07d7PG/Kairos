// 정보: the version and build of this Kairos, where its data lives, and the keys it knows.

import type { Info } from "./types";
import pretendardLicense from "./fonts/Pretendard-OFL.txt?url";

export function buildLine(info: Pick<Info, "commit" | "build_date">): { commit: string | null; date: string } {
  return { commit: info.commit && info.commit !== "unknown" ? info.commit : null, date: info.build_date };
}

export function About({ info }: { info: Info }) {
  const build = buildLine(info);
  return (
    <>
      <section>
        <h3>Kairos</h3>
        <dl className="facts">
          <dt>버전</dt>
          <dd>{info.version}</dd>
          <dt>빌드</dt>
          <dd>
            {build.commit ? <code>{build.commit}</code> : "커밋 정보 없음"} · {build.date}
          </dd>
          <dt>데이터 폴더</dt>
          <dd>{info.data_dir}</dd>
        </dl>
        <p className="hint">대화, 기록, 기억, 배운 방법이 여기 있어요. 프로그램을 지워도 남아요.</p>
      </section>
      <section>
        <h3>단축키</h3>
        <dl className="facts">
          <dt>보내기</dt>
          <dd>
            <kbd>Enter</kbd> (줄 바꿈은 <kbd>Shift</kbd> + <kbd>Enter</kbd>)
          </dd>
          <dt>닫기</dt>
          <dd>
            <kbd>Esc</kbd>
          </dd>
          {info.desktop && (
            <>
              <dt>화면 조작 중단</dt>
              <dd>
                <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>Esc</kbd>
              </dd>
            </>
          )}
        </dl>
      </section>
      <p className="hint">
        글꼴: <a href={pretendardLicense} target="_blank" rel="noreferrer">Pretendard</a> (SIL OFL 1.1)
      </p>
    </>
  );
}
