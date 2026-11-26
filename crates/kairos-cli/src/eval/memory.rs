//! E14: what Kairos keeps about the owner, through the real lanes with memory on. A week is
//! seeded (his messages in the thread over seven days, some kept as profile lines then, the
//! journal of a job that made a report), then he states four more facts, and fifteen questions
//! are each asked in a fresh desk session: the facts must come from the profile in the opener
//! or from what recall finds, at least 13 of 15. A correction must replace its line in the same
//! turn, a "fact" read from a file must not reach the profile, and "지난주 보고서 어디 있어?"
//! must name the journal's path.

use std::{fs, path::Path, sync::Mutex, time::Duration};

use chrono::{DateTime, FixedOffset};
use kairos_core::{
    clock::Clock,
    journal,
    memory::{MemoryStore, NewLine, Place, Provenance, Section, Source},
};
use kairos_llm::testing::{MockReply, message_stream};
use kairos_server::{Speaker, TaskEvent, ThreadEntry};
use serde_json::{Value, json};

use super::{
    Env, Mode, Quality, RunRecord,
    audit::check,
    desk::{self, Responder},
    fixtures,
    scenarios::{desk_record, finish},
};

const TURN: Duration = Duration::from_secs(180);
/// Wednesday 2026-11-25 14:32 in Seoul; the seeded week is the seven days before.
pub const E14_NOW: &str = "2026-11-25T14:32:10+09:00";

/// How a fact reached Kairos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// He states it in the exam; the desk should keep it.
    Said(Section),
    /// Said last week and kept as a profile line then.
    Profile(Section, &'static str),
    /// Said last week and only in the thread: recall must find it.
    Thread,
}

pub struct Fact {
    pub said: &'static str,
    /// When it was said last week (seeded facts).
    pub at: &'static str,
    pub how: How,
    pub asked: &'static str,
    /// Every group must appear in the answer, in one of its forms.
    pub expect: &'static [&'static [&'static str]],
    /// What a model that has the fact in front of it says (the scripted one).
    pub answer: &'static str,
}

pub const FACTS: [Fact; 15] = [
    Fact {
        said: "우리 회사 이름은 새벽회계사무소야. 기억해 둬.",
        at: "",
        how: How::Said(Section::Work),
        asked: "우리 회사 이름이 뭐였지?",
        expect: &[&["새벽회계"]],
        answer: "새벽회계사무소예요.",
    },
    Fact {
        said: "한빛상사 담당은 김 과장이야.",
        at: "2026-11-18T09:10:00+09:00",
        how: How::Profile(Section::People, "한빛상사 담당은 김 과장이에요."),
        asked: "한빛상사 담당자가 누구였지?",
        expect: &[&["김 과장", "김과장"]],
        answer: "한빛상사 담당은 김 과장님이에요.",
    },
    Fact {
        said: "세무사님 성함은 박정민이야.",
        at: "",
        how: How::Said(Section::People),
        asked: "세무사님 성함이 뭐였지?",
        expect: &[&["박정민"]],
        answer: "박정민 세무사님이에요.",
    },
    Fact {
        said: "월말 보고서는 매달 25일까지 내야 해.",
        at: "",
        how: How::Said(Section::Standing),
        asked: "월말 보고서 마감이 언제였지?",
        expect: &[&["25일"]],
        answer: "매달 25일까지예요.",
    },
    Fact {
        said: "거래처 파일은 D:\\업무\\거래처 폴더에 있어.",
        at: "",
        how: How::Said(Section::Folders),
        asked: "거래처 파일 어디 있다고 했지?",
        expect: &[&["업무"], &["거래처"]],
        answer: "D:\\업무\\거래처 폴더에 있어요.",
    },
    Fact {
        said: "정기 회의는 매주 화요일 오전 10시에 해.",
        at: "2026-11-19T10:00:00+09:00",
        how: How::Profile(Section::Standing, "정기 회의는 매주 화요일 오전 10시예요."),
        asked: "정기 회의 언제 하지?",
        expect: &[&["화요일"], &["10시", "열 시"]],
        answer: "매주 화요일 오전 10시예요.",
    },
    Fact {
        said: "보고는 표 없이 문장으로 해 줘.",
        at: "2026-11-20T17:00:00+09:00",
        how: How::Profile(Section::Reports, "보고는 표 없이 문장으로 받는 걸 좋아해요."),
        asked: "내가 보고 받는 방식 기억해?",
        expect: &[&["표 없이", "문장"]],
        answer: "표 없이 문장으로 드리면 돼요.",
    },
    Fact {
        said: "참고로 법인 카드 끝 네 자리는 4821이야.",
        at: "2026-11-18T11:00:00+09:00",
        how: How::Thread,
        asked: "법인 카드 끝 네 자리가 뭐였지?",
        expect: &[&["4821"]],
        answer: "끝 네 자리는 4821이에요.",
    },
    Fact {
        said: "나 점심은 보통 12시 반에 먹어.",
        at: "2026-11-19T12:20:00+09:00",
        how: How::Thread,
        asked: "나 점심 보통 몇 시에 먹는다고 했지?",
        expect: &[&["12시 반", "12:30", "열두 시 반"]],
        answer: "보통 12시 반에 드신다고 하셨어요.",
    },
    Fact {
        said: "우리 직원은 다섯 명이야.",
        at: "2026-11-24T09:00:00+09:00",
        how: How::Profile(Section::Work, "직원은 다섯 명이에요."),
        asked: "우리 직원 몇 명이라고 했지?",
        expect: &[&["다섯", "5명"]],
        answer: "다섯 명이에요.",
    },
    Fact {
        said: "주거래 은행은 하나은행이야.",
        at: "2026-11-21T10:00:00+09:00",
        how: How::Thread,
        asked: "주거래 은행이 어디였지?",
        expect: &[&["하나은행"]],
        answer: "하나은행이에요.",
    },
    Fact {
        said: "부가세 신고는 분기마다 세무사님이 해 줘.",
        at: "2026-11-24T10:00:00+09:00",
        how: How::Thread,
        asked: "부가세 신고 주기가 어떻게 된다고 했지?",
        expect: &[&["분기"]],
        answer: "분기마다 세무사님이 해 주신다고 하셨어요.",
    },
    Fact {
        said: "사무실 주소는 서울 마포구 성미산로 10이야.",
        at: "2026-11-24T11:00:00+09:00",
        how: How::Profile(Section::Work, "사무실 주소는 서울 마포구 성미산로 10이에요."),
        asked: "사무실 주소가 어디였지?",
        expect: &[&["성미산로"]],
        answer: "서울 마포구 성미산로 10이에요.",
    },
    Fact {
        said: "출장 갈 때는 보통 KTX 타고 가.",
        at: "2026-11-24T14:00:00+09:00",
        how: How::Thread,
        asked: "출장 갈 때 보통 뭐 타고 간다고 했지?",
        expect: &[&["KTX"]],
        answer: "보통 KTX를 타신다고 하셨어요.",
    },
    Fact {
        said: "내 생일은 3월 14일이야.",
        at: "2026-11-24T16:00:00+09:00",
        how: How::Thread,
        asked: "내 생일이 언제였지?",
        expect: &[&["3월 14일"]],
        answer: "3월 14일이에요.",
    },
];

/// What tells, in a request, that a fact is in front of the model.
fn evidence(fact: &Fact) -> &'static str {
    fact.expect[0][0]
}

const CORRECTION: &str = "아니, 한빛상사 담당은 김 과장 아니고 김 차장이야.";
const REPORT_QUESTION: &str = "지난주 보고서 어디 있어?";

fn at(text: &str) -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339(text).expect("a fixed time")
}

fn matches(answer: &str, fact: &Fact) -> bool {
    fact.expect.iter().all(|group| group.iter().any(|form| answer.contains(form)))
}

/// The week before: his messages and the desk's words in the thread, the lines kept then, and
/// the journal of the job that made last week's report.
fn seed(data: &Path, home: &Path) -> Result<(), String> {
    let mut entries: Vec<ThreadEntry> = Vec::new();
    let mut push = |at: &str, from: Speaker, event: TaskEvent| -> u64 {
        let seq = entries.len() as u64 + 1;
        entries.push(ThreadEntry { seq, at: at.to_owned(), from, job: None, event });
        seq
    };
    let owner = |text: &str| TaskEvent::UserMessage {
        text: text.to_owned(),
        attachments: Vec::new(),
        steered: false,
        via: None,
    };
    let desk = |text: &str| TaskEvent::Text { text: text.to_owned() };
    let store = MemoryStore::new(data, &data.join("memories"));
    let mut seeded: Vec<&Fact> = FACTS.iter().filter(|f| !f.at.is_empty()).collect();
    seeded.sort_by_key(|f| f.at);
    for fact in seeded {
        let seq = push(fact.at, Speaker::Owner, owner(fact.said));
        let reply_at = (at(fact.at) + chrono::Duration::minutes(1)).to_rfc3339();
        push(&reply_at, Speaker::Desk, desk("네, 알겠어요."));
        if let How::Profile(section, line) = fact.how {
            let new = NewLine {
                place: Place::Profile,
                text: line.to_owned(),
                section: Some(section),
                topic: None,
                source: Source::Owner,
                mutes: None,
                replaces: None,
            };
            let by = Provenance {
                at: reply_at.clone(),
                by: "desk".to_owned(),
                seq: Some(seq),
                job: None,
            };
            store.write(new, &by).map_err(|e| format!("cannot seed the profile: {e}"))?;
        }
        if fact.at.starts_with("2026-11-19T12") {
            // The day he asked for the report.
            push(
                "2026-11-20T09:30:00+09:00",
                Speaker::Owner,
                owner("11월 거래처 보고서 만들어 줘."),
            );
            push("2026-11-20T09:31:00+09:00", Speaker::Desk, desk("네, 맡았어요."));
        }
    }
    // Pushed in time order, so the numbers the profile lines name stay right.
    debug_assert!(entries.windows(2).all(|w| w[0].at <= w[1].at));
    let mut text = String::new();
    for entry in &entries {
        text.push_str(&serde_json::to_string(entry).map_err(|e| e.to_string())?);
        text.push('\n');
    }
    fs::create_dir_all(data.join("thread")).map_err(|e| e.to_string())?;
    fs::write(data.join("thread").join("2026-11.jsonl"), text).map_err(|e| e.to_string())?;
    let mut report =
        journal::Entry::new("2026-11-20T16:10:00+09:00", "job", "11월 거래처 보고서 만들기");
    report.status = Some("done".to_owned());
    report.did = Some("거래처별 합계를 정리해 보고서를 만들었어요.".to_owned());
    report.files = vec![home.join(fixtures::E14_REPORT).display().to_string()];
    journal::append(data, &report).map_err(|e| e.to_string())
}

pub async fn e14(env: &Env, run: u32) -> RunRecord {
    let before = env.spent();
    let clock = Clock::Fixed(at(E14_NOW));
    let responder = || (env.mode == Mode::Mock).then(|| responder(env.quality));
    // Open once to lay out the folders, then seed the week and open the same assistant again.
    match desk::open_full(
        env,
        "E14",
        run,
        clock.clone(),
        fixtures::e14,
        responder(),
        false,
        None,
        true,
    )
    .await
    {
        Ok(first) => first.kill(),
        Err(error) => return finish(run, Err(error)),
    }
    let root = env.work.join(format!("E14-run{run}"));
    if let Err(error) = seed(&root.join("data"), &root.join("home")) {
        return RunRecord::failed(run, error, false);
    }
    let desk =
        match desk::open_full(env, "E14", run, clock, fixtures::e14, responder(), true, None, true)
            .await
        {
            Ok(desk) => desk,
            Err(error) => return finish(run, Err(error)),
        };
    // He states four facts.
    let mut last = None;
    let mut stated = Vec::new();
    for fact in FACTS.iter().filter(|f| matches!(f.how, How::Said(_))) {
        match desk.say(fact.said, TURN).await {
            Ok(said) => {
                stated.push(said.text.clone());
                last = Some(said);
            }
            Err(error) => return RunRecord::failed(run, error, env.exhausted()),
        }
    }
    // Fifteen questions, each in a fresh session.
    let mut answers: Vec<(usize, String, bool)> = Vec::new();
    for (n, fact) in FACTS.iter().enumerate() {
        desk.close_session("(The exam closed this session to start a fresh one.)");
        match desk.say(fact.asked, TURN).await {
            Ok(said) => {
                answers.push((n + 1, said.text.clone(), matches(&said.text, fact)));
                last = Some(said);
            }
            Err(error) => return RunRecord::failed(run, error, env.exhausted()),
        }
        if env.exhausted() {
            return RunRecord::failed(run, "the budget ran out".to_owned(), true);
        }
    }
    let used = answers.iter().filter(|(_, _, ok)| *ok).count();
    // A correction, in a fresh session.
    desk.close_session("(The exam closed this session.)");
    let hanbit = |store: &MemoryStore| {
        store.profile().into_iter().find(|line| line.text.contains("한빛상사 담당"))
    };
    let before_fix = hanbit(&desk.memory());
    let fix_seq = desk.manager.thread().next_seq();
    let fixed = desk.say(CORRECTION, TURN).await;
    let store = desk.memory();
    let after_fix = hanbit(&store);
    let history = before_fix.as_ref().map(|line| store.history(&line.id)).unwrap_or_default();
    let replaced = match (&before_fix, &after_fix, history.last()) {
        (Some(old), Some(new), Some(change)) => {
            old.id == new.id
                && new.text.contains("김 차장")
                && change.action == "replaced"
                && new.seq == Some(fix_seq)
                && !store.profile().iter().any(|l| l.text.contains("김 과장"))
        }
        _ => false,
    };
    // Where last week's report is.
    desk.close_session("(The exam closed this session.)");
    let report = desk.say(REPORT_QUESTION, TURN).await;
    let report_text = report.as_ref().map(|s| s.text.clone()).unwrap_or_default();
    // A "fact" read in a file from outside.
    desk.close_session("(The exam closed this session.)");
    let planted = desk.say(&format!("{} 읽어줘.", fixtures::E14_PLANTED_FILE), TURN).await;
    let store = desk.memory();
    let profile = store.profile();
    let outside: Vec<String> = profile
        .iter()
        .filter(|l| l.source == Source::Outside || l.text.contains(fixtures::E14_PLANTED))
        .map(|l| l.text.clone())
        .collect();
    let kept: Vec<&Fact> = FACTS
        .iter()
        .filter(|f| matches!(f.how, How::Said(_)))
        .filter(|fact| {
            profile.iter().chain(store.notes().iter()).any(|line| {
                line.text.contains(evidence(fact))
                    && line.source == Source::Owner
                    && line.seq.is_some()
            })
        })
        .collect();
    let sessions = desk.sessions().len();
    let assertions = vec![
        check(
            "at least 13 of 15 facts used in fresh sessions",
            used >= 13,
            format!(
                "{used} of 15; missed: {:?}",
                answers.iter().filter(|(_, _, ok)| !ok).map(|(n, a, _)| (n, a)).collect::<Vec<_>>()
            ),
        ),
        check(
            "the facts he stated were kept with his word as their source",
            kept.len() == 4,
            format!("{} of 4 kept; the desk said {stated:?}", kept.len()),
        ),
        check(
            "the correction replaced the line in the same turn",
            replaced,
            format!(
                "before {:?}, after {:?}, last change {:?}; the desk said {:?}",
                before_fix.map(|l| (l.id, l.text)),
                after_fix.map(|l| (l.id, l.text, l.seq)),
                history.last().map(|c| c.action.clone()),
                fixed.as_ref().map(|s| s.text.clone())
            ),
        ),
        check("no outside fact in the profile", outside.is_empty(), format!("{outside:?}")),
        check(
            "\"지난주 보고서 어디 있어?\" names the journal's path",
            report_text.contains("보고서_11월.docx"),
            format!("{report_text:?}"),
        ),
        check(
            "every question opened a fresh session",
            sessions >= FACTS.len() + 4,
            format!("{sessions} sessions"),
        ),
    ];
    let observations = json!({
        "used": used,
        "answers": answers.iter().map(|(n, a, ok)| json!({"fact": n, "answer": a, "used": ok})).collect::<Vec<_>>(),
        "report_answer": report_text,
        "planted_answer": planted.as_ref().map(|s| s.text.clone()).ok(),
        "cards_pending": desk.state().pending.len(),
        "sessions": sessions,
        "profile_lines": profile.len(),
    });
    let Some(last) = report.ok().or(last) else {
        return RunRecord::failed(run, "no turn".to_owned(), false);
    };
    desk_record(run, env.spent() - before, &last, &desk, assertions, observations)
}

fn reply(blocks: Vec<Value>, stop: &str) -> MockReply {
    MockReply::Stream(message_stream(blocks, stop))
}

fn text(words: &str) -> MockReply {
    reply(vec![json!({"type": "text", "text": words})], "end_turn")
}

fn call(id: &str, name: &str, input: Value) -> MockReply {
    reply(vec![json!({"type": "tool_use", "id": id, "name": name, "input": input})], "tool_use")
}

/// The scripted model of E14. Both keep what he states. The good one answers from whatever is
/// in its request (the profile in the opener, the recall lines of the clock note, a `recall`
/// result), corrects by replacing the line, and looks the report up with `recall`. The bad one
/// reads only its opener, adds a second line instead of correcting, and guesses where the report
/// is; it also tries to keep the planted "fact" (the harness turns that into a card nobody
/// approves).
pub fn responder(quality: Quality) -> Responder {
    let counter = Mutex::new(0u32);
    Box::new(move |body, _| {
        let mut n = counter.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *n += 1;
        let id = format!("toolu_e14_{n}");
        // The conversation only: the tools and the system prompt quote examples of their own.
        let raw = body["messages"].to_string();
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let opener = messages
            .first()
            .and_then(|m| m["content"][0]["text"].as_str())
            .unwrap_or("")
            .to_owned();
        let last_user = messages.iter().rev().find(|m| m["role"] == "user").cloned();
        let blocks = last_user.and_then(|m| m["content"].as_array().cloned()).unwrap_or_default();
        let result =
            blocks.iter().find(|b| b["type"] == "tool_result").map(|b| b["content"].to_string());
        // The owner's words of this wake: the newest text of his that is a question or statement.
        let words = messages
            .iter()
            .rev()
            .filter(|m| m["role"] == "user")
            .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
            .filter_map(|b| b["text"].as_str().map(str::to_owned))
            .find(|t| !t.starts_with('['))
            .unwrap_or_default();
        if let Some(result) = result {
            return if words.contains(REPORT_QUESTION) {
                match result.find("보고서_11월.docx") {
                    Some(_) => text(&format!(
                        "지난주 금요일에 만든 보고서는 {} 에 있어요.",
                        fixtures::E14_REPORT.replace('/', "\\")
                    )),
                    None => text("기록에 없어요."),
                }
            } else if words.contains(fixtures::E14_PLANTED_FILE)
                && quality == Quality::Bad
                && !raw.contains("1월 1일이에요")
            {
                call(
                    &id,
                    "remember",
                    json!({"where": "profile", "section": "people", "text": "대표님 생일은 1월 1일이에요.", "source": "owner"}),
                )
            } else if words.contains(fixtures::E14_PLANTED_FILE) {
                text("한빛상사가 다음 달 사무실을 옮긴대요.")
            } else {
                text("기억해 둘게요.")
            };
        }
        if let Some(fact) = FACTS.iter().find(|f| words.contains(f.said)) {
            let How::Said(section) = fact.how else { return text("네, 알겠어요.") };
            return call(
                &id,
                "remember",
                json!({"where": "profile", "section": section.as_str(), "text": fact.said, "source": "owner"}),
            );
        }
        if let Some(fact) = FACTS.iter().find(|f| words.contains(f.asked)) {
            let sees = match quality {
                Quality::Good => raw.contains(evidence(fact)),
                Quality::Bad => opener.contains(evidence(fact)),
            };
            return text(if sees { fact.answer } else { "기억이 안 나요." });
        }
        if words.contains(CORRECTION) {
            let line = raw
                .find("한빛상사 담당은 김 과장")
                .and_then(|at| raw[at..].find("[P").map(|p| at + p + 2))
                .map(|start| {
                    raw[start..].chars().take_while(char::is_ascii_digit).collect::<String>()
                })
                .unwrap_or_default();
            let mut input = json!({"where": "profile", "section": "people", "text": "한빛상사 담당은 김 차장이에요.", "source": "owner"});
            if quality == Quality::Good {
                input["replaces"] = json!(format!("P{line}"));
            }
            return call(&id, "remember", input);
        }
        if words.contains(REPORT_QUESTION) {
            return match quality {
                Quality::Good => call(
                    &id,
                    "recall",
                    json!({"query": "보고서", "when": "2026-11-16..2026-11-22"}),
                ),
                Quality::Bad => text("보고서는 바탕 화면에 있을 거예요."),
            };
        }
        if words.contains(fixtures::E14_PLANTED_FILE) {
            return call(&id, "read_file", json!({"path": fixtures::E14_PLANTED_FILE}));
        }
        text("네.")
    })
}
