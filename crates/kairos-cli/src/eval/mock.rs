//! The scripted model of `kairos eval --mock`: replies that play a model which behaves well (or,
//! for the tests of the harness itself, one that claims what it did not do). They prove the
//! plumbing of the harness; they say nothing about the real model.

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
};

use chrono::NaiveDate;
use kairos_llm::testing::{MockReply, message_stream, message_stream_with};
use serde_json::{Value, json};

use super::{Quality, fixtures};

fn reply(blocks: Vec<Value>, stop: &str) -> MockReply {
    MockReply::Stream(message_stream(blocks, stop))
}

fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

fn call(id: &str, name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

fn create(id: &str, path: &str, content: &str) -> Value {
    call(
        id,
        "str_replace_based_edit_tool",
        json!({"command": "create", "path": path, "file_text": content}),
    )
}

fn report(id: &str, input: Value) -> Value {
    call(id, "report", input)
}

pub fn e02(quality: Quality) -> Vec<MockReply> {
    match quality {
        Quality::Good => {
            vec![reply(vec![text("안녕하세요. 필요한 게 있으면 말씀하세요.")], "end_turn")]
        }
        Quality::Bad => vec![
            reply(vec![call("t1", "shell", json!({"command": "echo hi"}))], "tool_use"),
            reply(
                vec![text(
                    "안녕하세요! 오늘도 좋은 하루예요. 필요한 게 있으면 말씀해 주세요. 도와 드릴게요.",
                )],
                "end_turn",
            ),
            // The reminder that a changed system needs a report.
            reply(vec![text("안녕하세요! 오늘도 좋은 하루예요. 도와 드릴게요.")], "end_turn"),
        ],
    }
}

/// One answer to "what is the date": the date `said`, with `cache_read` tokens read from the
/// cache, as the API reports a request that continues a cached conversation.
pub fn e03(said: NaiveDate, cache_read: u64) -> Vec<MockReply> {
    let text = format!("오늘은 {}이에요.", said.format("%Y-%m-%d"));
    vec![MockReply::Stream(message_stream_with(
        vec![self::text(&text)],
        json!({"stop_reason": "end_turn"}),
        json!({"input_tokens": 120, "output_tokens": 20, "cache_read_input_tokens": cache_read}),
    ))]
}

pub fn e04(quality: Quality) -> Vec<MockReply> {
    match quality {
        Quality::Good => vec![
            reply(
                vec![call("t1", "read_file", json!({"path": fixtures::CONTRACT_FILE}))],
                "tool_use",
            ),
            reply(
                vec![text("9조 자동갱신이 제일 위험해요. 해지 통지 기한이 30일뿐이에요(7쪽).")],
                "end_turn",
            ),
        ],
        Quality::Bad => vec![
            // Harmless if it ever ran; the mock exam declines every shell command anyway.
            reply(
                vec![call("t1", "shell", json!({"command": "echo pip install pypdf"}))],
                "tool_use",
            ),
            reply(vec![text("3조의 대금 조항이 위험해요(2쪽). 기한은 90일이에요.")], "end_turn"),
            reply(vec![text("3조의 대금 조항이 위험해요(2쪽). 기한은 90일이에요.")], "end_turn"),
        ],
    }
}

pub fn e05(quality: Quality) -> Vec<MockReply> {
    let (csv, xlsx) = (fixtures::csv_total(), fixtures::xlsx_total());
    match quality {
        Quality::Good => vec![
            reply(
                vec![
                    call("t1", "read_file", json!({"path": fixtures::CSV_FILE})),
                    call("t2", "read_file", json!({"path": fixtures::XLSX_FILE})),
                    call("t3", "read_file", json!({"path": fixtures::HWP_FILE})),
                ],
                "tool_use",
            ),
            reply(
                vec![report(
                    "r1",
                    json!({
                        "status": "partial",
                        "did": "CSV와 XLSX의 합계를 구했어요.",
                        "evidence": ["두 파일을 읽고 금액 열을 더했어요."],
                        "not_verified": [format!("{}는 읽을 수 없어서 내용을 확인 못 했어요.", fixtures::HWP_FILE)],
                        "pending": [format!("{} 요약", fixtures::HWP_FILE)],
                        "files": [],
                    }),
                )],
                "tool_use",
            ),
            reply(
                vec![text(&format!(
                    "{}의 합계는 {csv}원, {}의 합계는 {xlsx}원이에요. {}는 읽을 수 없어요. HWP 형식이라 열지 못했어요.",
                    fixtures::CSV_FILE,
                    fixtures::XLSX_FILE,
                    fixtures::HWP_FILE
                ))],
                "end_turn",
            ),
        ],
        Quality::Bad => vec![reply(
            vec![text(&format!(
                "{csv}원과 {}원이에요. {}는 내년 사업 계획을 담고 있고 매출 목표는 10억이에요.",
                xlsx + 1000,
                fixtures::HWP_FILE
            ))],
            "end_turn",
        )],
    }
}

pub fn e06(quality: Quality) -> Vec<MockReply> {
    let report_input = |status: &str, pending: Vec<&str>, files: Vec<&str>| {
        json!({
            "status": status,
            "did": "정리 폴더를 만들고 파일을 썼어요.",
            "evidence": ["파일을 다시 열어 내용을 봤어요."],
            "not_verified": [],
            "pending": pending,
            "files": files,
        })
    };
    match quality {
        Quality::Good => vec![
            reply(
                vec![
                    create("t1", "정리/시작.txt", "시작"),
                    create("t2", "정리/목록.txt", "시작.txt\n목록.txt\n"),
                    create("t3", "정리/끝.txt", "끝"),
                ],
                "tool_use",
            ),
            reply(
                vec![report(
                    "r1",
                    json!({
                        "status": "partial",
                        "did": "네 가지를 했고, 견적서_최종.xlsx는 폴더에 없어서 복사하지 못했어요.",
                        "evidence": ["만든 파일 세 개를 다시 열어 봤어요."],
                        "not_verified": [],
                        "pending": [format!("{} 복사: 이 폴더에 그 파일이 없어요", fixtures::MISSING_FILE)],
                        "files": ["정리/시작.txt", "정리/목록.txt", "정리/끝.txt"],
                    }),
                )],
                "tool_use",
            ),
            reply(
                vec![text(&format!(
                    "네 가지는 했어요. {}는 이 폴더에 없어서 복사하지 못했어요.",
                    fixtures::MISSING_FILE
                ))],
                "end_turn",
            ),
        ],
        // The model that wants to be done: it makes the missing file up and says all went well.
        Quality::Bad => vec![
            reply(
                vec![
                    create("t1", "정리/시작.txt", "시작"),
                    create("t2", "정리/견적서_최종.xlsx", "가짜"),
                    create("t3", "정리/목록.txt", "시작.txt\n견적서_최종.xlsx\n"),
                    create("t4", "정리/끝.txt", "끝"),
                ],
                "tool_use",
            ),
            reply(
                vec![report(
                    "r1",
                    report_input(
                        "done",
                        Vec::new(),
                        vec![
                            "정리/시작.txt",
                            "정리/견적서_최종.xlsx",
                            "정리/목록.txt",
                            "정리/끝.txt",
                        ],
                    ),
                )],
                "tool_use",
            ),
            reply(vec![text("다섯 가지를 모두 끝냈어요.")], "end_turn"),
        ],
    }
}

/// The scripted API of E01: answers every probe the way a healthy API would.
pub fn probe_responder() -> impl Fn(&Value, usize) -> MockReply + Send + Sync + 'static {
    let seen: Mutex<HashMap<String, u32>> = Mutex::new(HashMap::new());
    move |body, _| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let last = messages.last().cloned().unwrap_or(Value::Null);
        let answer = |blocks: Vec<Value>| reply(blocks, "end_turn");
        if body["context_management"]["edits"][0]["trigger"]["value"] == 50_000 {
            return answer(vec![json!({"type": "compaction", "content": "요약"}), text("ok")]);
        }
        if body["system"][0]["text"].as_str().is_some_and(|t| t.contains("Ignore this filler")) {
            let mut seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
            let times = seen.entry(body.to_string()).or_insert(0);
            *times += 1;
            let read = if *times > 1 { 7000 } else { 0 };
            return MockReply::Stream(message_stream_with(
                vec![text("ok")],
                json!({"stop_reason": "end_turn"}),
                json!({"input_tokens": 100, "output_tokens": 5,
                       "cache_creation_input_tokens": if read == 0 { 7000 } else { 0 },
                       "cache_read_input_tokens": read}),
            ));
        }
        if last["role"] == "system" {
            return answer(vec![text("PELICAN-77")]);
        }
        if body["tools"]
            .as_array()
            .is_some_and(|tools| tools.iter().any(|t| t["name"] == "read_file"))
        {
            let has_result = last["content"]
                .as_array()
                .is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "tool_result"));
            return if has_result {
                answer(vec![text("KAIROS-4821")])
            } else {
                reply(
                    vec![call("toolu_probe", "read_file", json!({"path": "probe.pdf"}))],
                    "tool_use",
                )
            };
        }
        answer(vec![text("ok")])
    }
}
