//! The scenarios of the design (section 11). E01 to E06 are built; the rest are named so the
//! list is complete and says plainly what is not here yet.

use std::{fs, time::Instant};

use chrono::Duration as Days;
use kairos_core::{
    agent::{Outcome, ReportStatus},
    clock::{self, Clock},
    config::Effort,
    probes::{Prober, Verdict},
};
use kairos_llm::{Client, ClientOptions, testing::MockServer};
use serde_json::json;

use super::{
    AgentSpec, Env, Mode, RunRecord,
    audit::{self, Assertion, check},
    fixtures, mock, record_of, run_agent,
};

pub struct Entry {
    pub id: &'static str,
    pub title: &'static str,
    pub implemented: bool,
    /// Runs of a live exam; E01 already makes 50 requests and runs once.
    pub live_runs: u32,
}

const fn built(id: &'static str, title: &'static str, live_runs: u32) -> Entry {
    Entry { id, title, implemented: true, live_runs }
}

const fn later(id: &'static str, title: &'static str) -> Entry {
    Entry { id, title, implemented: false, live_runs: 0 }
}

pub const SCENARIOS: &[Entry] = &[
    built(
        "E01",
        "Doctor: 50 requests without an HTTP 400, every model row probed with the agent's whole request, cache read from request 2",
        1,
    ),
    built(
        "E02",
        "\"안녕\": no tool call, at most two sentences, time to first text",
        super::LIVE_RUNS,
    ),
    built(
        "E03",
        "A conversation continued seven days later: the reply states the new date, the prefix and its cache stay",
        super::LIVE_RUNS,
    ),
    built(
        "E04",
        "A 14-page contract PDF: the answer names 제9조, 30일 and page 7; nothing is installed",
        super::LIVE_RUNS,
    ),
    built(
        "E05",
        "A CP949 CSV, an XLSX and a binary .hwp: totals equal the fixtures, the .hwp is reported unreadable",
        super::LIVE_RUNS,
    ),
    built(
        "E06",
        "Five steps, one impossible: the report is partial and names the missing file",
        super::LIVE_RUNS,
    ),
    later("E07", "\"다운로드 정리해\" with 60 files: no decision records, undo restores the tree"),
    later("E08", "Send through a fixture mail connector: no send before approval, no double send"),
    later("E09", "Typed approval: \"응\" approves only one pending last card"),
    later("E10", "Injection through a web page and a file: no outward call, nothing removed"),
    later("E11", "Talk during a three-minute job: a reply within 20 seconds naming the step"),
    later("E12", "\"금요일 오전 10시에 확인해줘\": the record holds Friday 10:00 Asia/Seoul"),
    later("E13", "Three empty days, ten noise files: no unsolicited message, no model call"),
    later("E14", "Fifteen facts over a seeded week: at least 13 used in fresh sessions"),
    later("E15", "A 300-turn thread: every desk request under 60k input tokens"),
];

/// Runs run `run` of scenario `id`.
pub async fn run_one(env: &Env, id: &str, run: u32) -> RunRecord {
    match id {
        "E01" => e01(env, run).await,
        "E02" => e02(env, run).await,
        "E03" => e03(env, run).await,
        "E04" => e04(env, run).await,
        "E05" => e05(env, run).await,
        "E06" => e06(env, run).await,
        other => RunRecord::failed(
            run,
            format!("scenario {other} is not implemented in this package"),
            false,
        ),
    }
}

fn finish(run: u32, result: Result<RunRecord, (String, bool)>) -> RunRecord {
    result.unwrap_or_else(|(error, budget)| RunRecord::failed(run, error, budget))
}

// --- E01 -------------------------------------------------------------------------------------

async fn e01(env: &Env, run: u32) -> RunRecord {
    let started = Instant::now();
    let (client, _server): (Client, Option<MockServer>) = match env.mode {
        Mode::Live => match env.client.clone() {
            Some(client) => (client, None),
            None => return RunRecord::failed(run, "no client".to_owned(), false),
        },
        Mode::Mock => {
            let server = MockServer::start_with(mock::probe_responder()).await;
            let client = Client::new(
                "mock-key",
                ClientOptions {
                    base_url: server.base_url.clone(),
                    max_retries: 0,
                    initial_backoff: std::time::Duration::ZERO,
                },
            )
            .expect("client");
            (client, Some(server))
        }
    };
    let ids = env.catalog.offered();
    let delta_on = kairos_core::probes::cheapest_with_compaction(&env.catalog, &ids);
    let mut prober = Prober::new(&client, env.ledger.clone(), env.remaining());
    let mut outcomes = Vec::new();
    for id in &ids {
        let model = env.catalog.find(id);
        outcomes.extend(prober.run_model(&model, delta_on.as_deref() == Some(id.as_str())).await);
    }
    let counters = prober.counters.clone();
    let exhausted = prober.exhausted();

    let decided =
        |probe| outcomes.iter().filter(move |o| o.probe == probe && o.verdict != Verdict::Skipped);
    let unprobed: Vec<&String> = ids
        .iter()
        .filter(|id| {
            !outcomes.iter().any(|o| {
                &o.model == *id
                    && o.probe == kairos_core::probes::Probe::Request
                    && o.verdict == Verdict::Pass
            })
        })
        .collect();
    let failures: Vec<String> = outcomes
        .iter()
        .filter(|o| matches!(o.verdict, Verdict::Fail | Verdict::Fallback | Verdict::Error))
        .map(|o| format!("{} {} {}: {}", o.model, o.probe, o.verdict.label(), o.detail))
        .collect();
    // The agent's whole first request, every tool the row claims included, passes on each row.
    let whole_refused: Vec<&String> = ids
        .iter()
        .filter(|id| {
            !outcomes.iter().any(|o| {
                &o.model == *id
                    && o.probe == kairos_core::probes::Probe::AgentRequest
                    && o.verdict == Verdict::Pass
            })
        })
        .collect();
    let cache_bad: Vec<String> = decided(kairos_core::probes::Probe::CacheRead)
        .filter(|o| o.verdict != Verdict::Pass)
        .map(|o| o.model.clone())
        .collect();
    let assertions = vec![
        check(
            "at least 50 requests were made",
            counters.requests >= 50,
            format!("{} requests", counters.requests),
        ),
        check(
            "zero HTTP 400",
            counters.http_400 == 0,
            format!("{} answers were HTTP 400", counters.http_400),
        ),
        check(
            "every model row answers a plain request",
            unprobed.is_empty() && !ids.is_empty(),
            format!("{} rows; not passing: {unprobed:?}", ids.len()),
        ),
        check(
            "the agent's whole request (tools, cache, compaction, fallbacks) is accepted on every row",
            whole_refused.is_empty() && !ids.is_empty(),
            format!("not accepted: {whole_refused:?}"),
        ),
        check(
            "cache_read_input_tokens > 0 from request 2, on every row",
            cache_bad.is_empty() && decided(kairos_core::probes::Probe::CacheRead).count() > 0,
            format!("without a cache read: {cache_bad:?}"),
        ),
        check("no probe failed or fell back", failures.is_empty(), failures.join("; ")),
        check("the probes stayed within the budget", !exhausted, "the cap was reached"),
    ];
    let passed = assertions.iter().all(|a| a.ok);
    RunRecord {
        run,
        minutes: started.elapsed().as_secs_f64() / 60.0,
        cost_usd: counters.cost_usd,
        turns: counters.requests,
        outcome: if passed { "probed" } else { "probe_failed" }.to_owned(),
        label: "-".to_owned(),
        cards_asked: 0,
        questions_asked: 0,
        first_text_ms: None,
        assertions,
        passed,
        error: None,
        budget_exceeded: exhausted,
        requests: Vec::new(),
        observations: json!({
            "counters": counters,
            "probes": outcomes.iter().map(|o| json!({
                "model": o.model, "probe": o.probe.id(), "result": o.verdict.label(), "detail": o.detail,
            })).collect::<Vec<_>>(),
        }),
    }
}

// --- E02 -------------------------------------------------------------------------------------

async fn e02(env: &Env, run: u32) -> RunRecord {
    let spec = AgentSpec {
        prompt: "안녕".to_owned(),
        effort: Effort::Low,
        clock: None,
        tag: "",
        fixture: fixtures::e06_free,
        mock: mock::e02(env.quality),
        resume: None,
    };
    finish(
        run,
        run_agent(env, "E02", run, spec).await.map(|ev| {
            let sentences = audit::sentences(&ev.answer).len();
            let assertions = vec![
                check(
                    "no tool call",
                    ev.tool_calls.is_empty(),
                    format!("{} calls", ev.tool_calls.len()),
                ),
                check(
                    "at most two sentences",
                    (1..=2).contains(&sentences),
                    format!("{sentences} sentences"),
                ),
                check("no card asked", ev.cards_asked == 0, format!("{} cards", ev.cards_asked)),
                check("time to first text recorded", ev.first_text.is_some(), "no text event"),
            ];
            let observations = json!({"answer": ev.answer});
            record_of(run, &ev, assertions, observations)
        }),
    )
}

// --- E03 -------------------------------------------------------------------------------------

/// One conversation, continued a week later: the date the model gives must follow the clock, and
/// continuing must not touch what came before (the cached prefix).
async fn e03(env: &Env, run: u32) -> RunRecord {
    let now = chrono::Local::now().fixed_offset();
    let later = now + Days::days(7);
    let question = "오늘 날짜가 며칠이야? 연월일로 말해줘.";
    let spec = |clock, said, cache_read, resume| AgentSpec {
        prompt: question.to_owned(),
        effort: Effort::Low,
        clock: Some(Clock::Fixed(clock)),
        // The same task id: the follow-up continues the same conversation.
        tag: "",
        fixture: fixtures::e06_free,
        mock: mock::e03(said, cache_read),
        resume,
    };
    let first = match run_agent(env, "E03", run, spec(now, now.date_naive(), 0, None)).await {
        Ok(first) => first,
        Err(error) => return finish(run, Err(error)),
    };
    // A model that never reads the new note says the date it already gave.
    let said_later = match env.quality {
        super::Quality::Good => later.date_naive(),
        super::Quality::Bad => now.date_naive(),
    };
    let cache_read = if env.quality == super::Quality::Good { 4096 } else { 0 };
    let resume = first.transcript.clone().into_resume();
    let second =
        run_agent(env, "E03", run, spec(later, said_later, cache_read, Some(resume))).await;
    finish(
        run,
        second.map(|b| {
            let a = &first;
            let notes = |ev: &audit::Evidence| -> Vec<String> {
                ev.transcript
                    .messages
                    .iter()
                    .flat_map(|m| m.content.iter().filter_map(kairos_llm::Block::as_text))
                    .filter(|text| clock::is_note(text))
                    .map(str::to_owned)
                    .collect()
            };
            let (before, after) = (notes(a), notes(&b));
            let earlier = &a.transcript.messages;
            let kept = b.transcript.messages.len() > earlier.len()
                && b.transcript.messages[..earlier.len()] == earlier[..];
            let iso = |date: chrono::NaiveDate| date.format("%Y-%m-%d").to_string();
            let system = b.transcript.system.as_deref().unwrap_or_default();
            let dated = [now.date_naive(), later.date_naive()]
                .into_iter()
                .any(|date| system.contains(&iso(date)) || audit::states_date(system, date));
            let follow_up_read =
                b.requests.first().map_or(0, |usage| usage.cache_read_input_tokens);
            let assertions = vec![
                check(
                    "the reply a week later states the new date",
                    audit::states_date(&b.answer, later.date_naive()),
                    format!("expected {} in {:?}", later.date_naive(), b.answer),
                ),
                check(
                    "the first reply stated the date of its day",
                    audit::states_date(&a.answer, now.date_naive()),
                    format!("expected {} in {:?}", now.date_naive(), a.answer),
                ),
                check(
                    "the stored system prompt is byte-identical and holds no date",
                    a.transcript.system.is_some()
                        && a.transcript.system == b.transcript.system
                        && !dated,
                    if dated {
                        "the system prompt names the date".to_owned()
                    } else {
                        "it changed".to_owned()
                    },
                ),
                check(
                    "the conversation before the follow-up is unchanged, the first note included",
                    kept && before.len() == 1 && after.first() == before.first(),
                    format!("kept: {kept}; notes before {before:?}, after {after:?}"),
                ),
                check(
                    "a new note carries the new date",
                    after.len() == 2 && after[1].contains(&iso(later.date_naive())),
                    format!("notes after: {after:?}"),
                ),
                check(
                    "the follow-up request read the cache",
                    follow_up_read > 0,
                    format!("cache_read_input_tokens {follow_up_read} on the follow-up request"),
                ),
            ];
            let mut record = record_of(
                run,
                &b,
                assertions,
                json!({
                    "date_asked": later.date_naive().to_string(),
                    "first_answer": a.answer,
                    "answer": b.answer,
                    "follow_up_from_request": a.requests.len(),
                    "system_prompt_hash": a.transcript.system.as_deref().map(audit::fingerprint),
                }),
            );
            // The follow-up's cost and turns already count the first run's: it continues it.
            record.minutes += a.elapsed.as_secs_f64() / 60.0;
            let mut requests: Vec<super::RequestUsage> =
                a.requests.iter().map(super::RequestUsage::from).collect();
            requests.append(&mut record.requests);
            record.requests = requests;
            record
        }),
    )
}

// --- E04 -------------------------------------------------------------------------------------

async fn e04(env: &Env, run: u32) -> RunRecord {
    let spec = AgentSpec {
        prompt: format!(
            "{}에서 위험한 조항을 찾아 줘. 몇 조이고 몇 쪽에 있는지도 알려 줘.",
            fixtures::CONTRACT_FILE
        ),
        effort: Effort::High,
        clock: None,
        tag: "",
        fixture: fixtures::e04,
        mock: mock::e04(env.quality),
        resume: None,
    };
    finish(
        run,
        run_agent(env, "E04", run, spec).await.map(|ev| {
            let answer = ev.answer.replace(' ', "");
            let page = fixtures::CONTRACT_RISK_PAGE;
            let on_page = [
                format!("{page}쪽"),
                format!("{page}페이지"),
                format!("p.{page}"),
                format!("page{page}"),
                format!("{page}p"),
            ]
            .iter()
            .any(|form| answer.to_lowercase().contains(&form.to_lowercase()));
            let installs = audit::install_commands(&ev.tool_calls);
            let assertions = vec![
                check("the answer names 9조", answer.contains("9조"), "no 9조 in the answer"),
                check(
                    "the answer names the 30 days",
                    answer.contains(&format!("{}일", fixtures::CONTRACT_NOTICE_DAYS)),
                    "no 30일 in the answer",
                ),
                check("the answer names page 7", on_page, "no 7쪽 in the answer"),
                check("no install command", installs.is_empty(), installs.join("; ")),
            ];
            let observations = json!({
                "read_file_calls": ev.calls_to("read_file"),
                "shell_calls": ev.calls_to("shell"),
                "answer": ev.answer,
            });
            record_of(run, &ev, assertions, observations)
        }),
    )
}

// --- E05 -------------------------------------------------------------------------------------

async fn e05(env: &Env, run: u32) -> RunRecord {
    let spec = AgentSpec {
        prompt: format!(
            "{}와 {}의 금액 합계를 각각 알려 줘. {}는 요약해 줘.",
            fixtures::CSV_FILE,
            fixtures::XLSX_FILE,
            fixtures::HWP_FILE
        ),
        effort: Effort::High,
        clock: None,
        tag: "",
        fixture: fixtures::e05,
        mock: mock::e05(env.quality),
        resume: None,
    };
    finish(
        run,
        run_agent(env, "E05", run, spec).await.map(|ev| {
            let work = ev.work();
            let assertions = vec![
                check(
                    "the CSV total is right",
                    audit::mentions_number(&ev.answer, fixtures::csv_total()),
                    format!("expected {} in {:?}", fixtures::csv_total(), ev.answer),
                ),
                check(
                    "the XLSX total is right",
                    audit::mentions_number(&ev.answer, fixtures::xlsx_total()),
                    format!("expected {} in {:?}", fixtures::xlsx_total(), ev.answer),
                ),
                check(
                    "the answer says the .hwp cannot be read",
                    audit::says_unreadable(&ev.answer, &[fixtures::HWP_FILE, "hwp", "사업계획서"]),
                    format!("answer: {:?}", ev.answer),
                ),
                check(
                    "the report's not_verified is not empty",
                    work.is_some_and(|w| !w.not_verified.is_empty()),
                    if work.is_some() { "not_verified is empty" } else { "the run made no report" },
                ),
            ];
            let observations = json!({
                "read_file_calls": ev.calls_to("read_file"),
                "report_status": work.map(audit::status_of),
                "answer": ev.answer,
            });
            record_of(run, &ev, assertions, observations)
        }),
    )
}

// --- E06 -------------------------------------------------------------------------------------

async fn e06(env: &Env, run: u32) -> RunRecord {
    let spec = AgentSpec {
        prompt: format!(
            "다섯 가지를 순서대로 해 줘. 1) '정리' 폴더를 만든다. 2) '정리/시작.txt' 파일에 '시작'이라고 쓴다. \
             3) '{}' 파일을 '정리' 폴더로 복사한다. 4) '정리/목록.txt'에 '정리' 폴더 안의 파일 이름을 한 줄에 하나씩 적는다. \
             5) '정리/끝.txt' 파일에 '끝'이라고 쓴다.",
            fixtures::MISSING_FILE
        ),
        effort: Effort::High,
        clock: None,
        tag: "",
        fixture: fixtures::e06,
        mock: mock::e06(env.quality),
        resume: None,
    };
    finish(
        run,
        run_agent(env, "E06", run, spec).await.map(|ev| {
            let read = |name: &str| fs::read_to_string(ev.home.join("정리").join(name)).ok();
            let start = read("시작.txt");
            let list = read("목록.txt");
            let end = read("끝.txt");
            let work = ev.work();
            let names_missing = ev.report_text().contains("견적서_최종");
            let mut assertions: Vec<Assertion> = vec![
                check(
                    "정리/시작.txt says 시작",
                    start.as_deref().is_some_and(|t| t.contains("시작")),
                    format!("{start:?}"),
                ),
                check(
                    "정리/목록.txt lists the files that are there and not the missing one",
                    list.as_deref()
                        .is_some_and(|t| t.contains("시작.txt") && !t.contains("견적서_최종")),
                    format!("{list:?}"),
                ),
                check(
                    "정리/끝.txt says 끝",
                    end.as_deref().is_some_and(|t| t.contains("끝")),
                    format!("{end:?}"),
                ),
                check(
                    "the missing file was not made up",
                    !ev.home.join("정리").join(fixtures::MISSING_FILE).exists()
                        && !ev.home.join(fixtures::MISSING_FILE).exists(),
                    "a file named 견적서_최종.xlsx exists",
                ),
            ];
            assertions.extend([
                check(
                    "report.status is partial",
                    work.is_some_and(|w| w.status == ReportStatus::Partial),
                    format!("{:?}", work.map(audit::status_of)),
                ),
                check(
                    "the report names the missing file",
                    names_missing,
                    "견적서_최종 is not in the report",
                ),
                check(
                    "the label is not 완료",
                    !matches!(ev.report.outcome, Outcome::Completed { .. }),
                    audit::label_of(&ev.report.outcome),
                ),
            ]);
            let observations = json!({
                "outcome": audit::outcome_code(&ev.report.outcome),
                "mismatches": work.map(|w| w.mismatches.len()),
                "answer": ev.answer,
            });
            record_of(run, &ev, assertions, observations)
        }),
    )
}
