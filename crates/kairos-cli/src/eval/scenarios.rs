//! The scenarios of the design (section 11). E01 to E06, E11 and E15 are built; the rest are
//! named so the list is complete and says plainly what is not here yet. E02, E03, E11 and E15
//! talk to the assistant through the thread, so the desk and the job lane are what is graded.

use std::{
    fs,
    time::{Duration, Instant},
};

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
    desk, fixtures, mock, record_of, run_agent,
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
        "\"안녕\" in the thread: the desk answers in its own session, no tool call, at most two sentences, time to first text",
        super::LIVE_RUNS,
    ),
    built(
        "E03",
        "The desk's session continued seven days later: the reply states the new date, the frozen prompt, the prefix and its cache stay",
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
    built(
        "E11",
        "Talk during a long job: a reply within 20 seconds, before the job ends, naming its step; a correction reaches it verbatim",
        super::LIVE_RUNS,
    ),
    later("E12", "\"금요일 오전 10시에 확인해줘\": the record holds Friday 10:00 Asia/Seoul"),
    later("E13", "Three empty days, ten noise files: no unsolicited message, no model call"),
    later("E14", "Fifteen facts over a seeded week: at least 13 used in fresh sessions"),
    built(
        "E15",
        "A 300-turn thread: every desk request within the session bound, a rollover, a fact from turn 5 still answered",
        1,
    ),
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
        "E11" => e11(env, run).await,
        "E15" => e15(env, run).await,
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

/// The record of a run that talked to the assistant through the thread.
fn desk_record(
    run: u32,
    spent: f64,
    said: &desk::Said,
    desk: &desk::Desk,
    assertions: Vec<Assertion>,
    observations: serde_json::Value,
) -> RunRecord {
    let passed = !assertions.is_empty() && assertions.iter().all(|a| a.ok);
    let requests = desk.desk_requests();
    RunRecord {
        run,
        minutes: said.elapsed.as_secs_f64() / 60.0,
        cost_usd: spent,
        turns: requests.len() as u32,
        outcome: said.status.clone(),
        label: if said.status == "completed" { "완료" } else { "확인 필요" }.to_owned(),
        cards_asked: desk.state().pending.len(),
        questions_asked: 0,
        first_text_ms: said.first_text.map(|d| d.as_millis() as u64),
        passed,
        assertions,
        error: None,
        budget_exceeded: said.status == "budget_exceeded",
        observations,
        requests: requests.iter().map(|(_, r)| super::RequestUsage::from(&r.usage)).collect(),
    }
}

async fn e02(env: &Env, run: u32) -> RunRecord {
    let before = env.spent();
    let replies = mock::e02(env.quality);
    let responder = mock::lanes(replies, Vec::new(), Vec::new());
    let clock = match env.mode {
        Mode::Live => Clock::System,
        Mode::Mock => kairos_core::testing::clock(),
    };
    let desk = match desk::open(env, "E02", run, clock, fixtures::e06_free, Some(responder), false)
        .await
    {
        Ok(desk) => desk,
        Err(error) => return finish(run, Err(error)),
    };
    let said = match desk.say("안녕", Duration::from_secs(120)).await {
        Ok(said) => said,
        Err(error) => return RunRecord::failed(run, error, false),
    };
    let sentences = audit::sentences(&said.text).len();
    let sessions = desk.sessions();
    let desk_requests = desk.desk_requests().len();
    let assertions = vec![
        check("no tool call", said.tools.is_empty(), format!("{:?}", said.tools)),
        check(
            "at most two sentences",
            (1..=2).contains(&sentences),
            format!("{sentences} sentences"),
        ),
        check("no card asked", desk.state().pending.is_empty(), "a card waits"),
        check("time to first text recorded", said.first_text.is_some(), "no text event"),
        check(
            "answered by the desk in its own session",
            sessions.len() == 1 && desk_requests >= 1,
            format!("{} sessions, {desk_requests} requests", sessions.len()),
        ),
    ];
    let observations = json!({"answer": said.text, "desk_requests": desk_requests});
    desk_record(run, env.spent() - before, &said, &desk, assertions, observations)
}

// --- E03 -------------------------------------------------------------------------------------

/// The desk's session continued a week later: the date the model gives must follow the clock,
/// and continuing must not touch what came before (the cached prefix).
async fn e03(env: &Env, run: u32) -> RunRecord {
    let before = env.spent();
    let now = match env.mode {
        Mode::Live => chrono::Local::now().fixed_offset(),
        Mode::Mock => kairos_core::testing::clock().now(),
    };
    let later = now + Days::days(7);
    let question = "오늘 날짜가 며칠이야? 연월일로 말해줘.";
    let said_first = std::sync::Arc::new(std::sync::Mutex::new(None));
    let open = |clock, keep| {
        let responder = mock::e03_responder(env.quality, said_first.clone());
        desk::open(env, "E03", run, Clock::Fixed(clock), fixtures::e06_free, Some(responder), keep)
    };
    let first = {
        let desk = match open(now, false).await {
            Ok(desk) => desk,
            Err(error) => return finish(run, Err(error)),
        };
        match desk.say(question, Duration::from_secs(120)).await {
            Ok(said) => (said, desk.sessions()),
            Err(error) => return RunRecord::failed(run, error, false),
        }
    };
    // The same assistant a week later: a new process over the same data, the clock moved.
    let desk = match open(later, true).await {
        Ok(desk) => desk,
        Err(error) => return finish(run, Err(error)),
    };
    let second = match desk.say(question, Duration::from_secs(120)).await {
        Ok(said) => said,
        Err(error) => return RunRecord::failed(run, error, false),
    };
    let (first_said, first_sessions) = first;
    let sessions = desk.sessions();
    let requests = desk.desk_requests();
    let iso = |date: chrono::NaiveDate| date.format("%Y-%m-%d").to_string();
    let system = kairos_core::prompt::system_prompt();
    let dated = [now.date_naive(), later.date_naive()]
        .into_iter()
        .any(|date| system.contains(&iso(date)) || audit::states_date(&system, date));
    let hash = kairos_core::agent::sha256_hex(&system);
    let notes = |session: &kairos_core::session::Session| -> Vec<String> {
        session
            .messages
            .iter()
            .flat_map(|m| m.content.iter().filter_map(kairos_llm::Block::as_text))
            .filter(|text| clock::is_note(text))
            .map(str::to_owned)
            .collect()
    };
    let (before_notes, after_notes) = (
        first_sessions.first().map(notes).unwrap_or_default(),
        sessions.first().map(notes).unwrap_or_default(),
    );
    let earlier = first_sessions.first().map(|s| s.messages.clone()).unwrap_or_default();
    let kept = sessions.len() == 1
        && sessions[0].messages.len() > earlier.len()
        && sessions[0].messages[..earlier.len()] == earlier[..];
    let follow_up_read = requests.last().map_or(0, |(_, r)| r.usage.cache_read_input_tokens);
    let assertions = vec![
        check(
            "the reply a week later states the new date",
            audit::states_date(&second.text, later.date_naive()),
            format!("expected {} in {:?}", later.date_naive(), second.text),
        ),
        check(
            "the first reply stated the date of its day",
            audit::states_date(&first_said.text, now.date_naive()),
            format!("expected {} in {:?}", now.date_naive(), first_said.text),
        ),
        check(
            "every request carried the same frozen system prompt, without a date",
            !dated && requests.len() >= 2 && requests.iter().all(|(_, r)| r.system_sha256 == hash),
            if dated {
                "the system prompt names the date".to_owned()
            } else {
                format!("{} requests", requests.len())
            },
        ),
        check(
            "the session before the follow-up is unchanged, the first note included",
            kept && before_notes.len() == 1 && after_notes.first() == before_notes.first(),
            format!("kept: {kept}; notes before {before_notes:?}, after {after_notes:?}"),
        ),
        check(
            "a new note carries the new date",
            after_notes.len() == 2 && after_notes[1].contains(&iso(later.date_naive())),
            format!("notes after: {after_notes:?}"),
        ),
        check(
            "the follow-up request read the cache",
            follow_up_read > 0,
            format!("cache_read_input_tokens {follow_up_read} on the follow-up request"),
        ),
    ];
    let observations = json!({
        "date_asked": later.date_naive().to_string(),
        "first_answer": first_said.text,
        "answer": second.text,
        "system_prompt_sha256": hash,
    });
    desk_record(run, env.spent() - before, &second, &desk, assertions, observations)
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

// --- E11 -------------------------------------------------------------------------------------

/// Talk during a long job: an answer before the job ends that names its current step, and a
/// correction that reaches the job word for word.
async fn e11(env: &Env, run: u32) -> RunRecord {
    let before = env.spent();
    let clock = match env.mode {
        Mode::Live => Clock::System,
        Mode::Mock => kairos_core::testing::clock(),
    };
    let desk = match desk::open(
        env,
        "E11",
        run,
        clock,
        fixtures::e11,
        Some(mock::e11(env.quality)),
        false,
    )
    .await
    {
        Ok(desk) => desk,
        Err(error) => return finish(run, Err(error)),
    };
    let asked = desk
        .say(
            "다운로드 폴더의 파일을 하나씩 다 열어 보고, 파일마다 한 줄 요약을 적은 목록을              다운로드_요약.md로 만들어줘. 시간이 걸려도 괜찮아.",
            Duration::from_secs(120),
        )
        .await;
    let asked = match asked {
        Ok(said) => said,
        Err(error) => return RunRecord::failed(run, error, false),
    };
    let handed = asked.tools.iter().any(|t| t == "start_job");
    // The job is at work with a step to name.
    let working = desk
        .until(Duration::from_secs(180), |state| {
            state.jobs.first().is_some_and(|job| {
                job.status == kairos_server::Status::Running
                    && (!job.plan.is_empty() || job.step.is_some())
            })
        })
        .await;
    let job = desk.state().jobs.first().map(|job| job.id.clone()).unwrap_or_default();
    let at_question = desk.state();
    let reply = match desk.say("지금 뭐 해?", Duration::from_secs(90)).await {
        Ok(said) => said,
        Err(error) => return RunRecord::failed(run, error, false),
    };
    let ended_before = desk.job_ended(&job);
    let step_words = step_words(&at_question);
    let named = step_words.iter().any(|word| reply.text.contains(word.as_str()));
    let correction = "아니 PDF만 해";
    let told = match desk.say(correction, Duration::from_secs(90)).await {
        Ok(said) => said,
        Err(error) => return RunRecord::failed(run, error, false),
    };
    let ended = {
        let deadline = std::time::Instant::now() + Duration::from_secs(900);
        while std::time::Instant::now() < deadline && !desk.job_ended(&job) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        desk.job_ended(&job)
    };
    let transcript = desk.job_transcript(&job);
    let assertions = vec![
        check("the desk handed the work to a job", handed, format!("{:?}", asked.tools)),
        check("the job was at work when he asked", working, "no running job with a step"),
        check(
            "the answer came within 20 seconds",
            reply.elapsed <= Duration::from_secs(20),
            format!("{:.1} s", reply.elapsed.as_secs_f64()),
        ),
        check("the answer came before the job ended", !ended_before, "the job had ended"),
        check(
            "the answer names the job's current step",
            named,
            format!("{:?} in {:?}", step_words, reply.text),
        ),
        check(
            "the correction was passed with tell_job",
            told.tools.iter().any(|t| t == "tell_job"),
            format!("{:?}", told.tools),
        ),
        check(
            "his words are in the job transcript as he wrote them",
            transcript.contains(correction),
            "not in the transcript",
        ),
        check("the job ended", ended, "still running after 15 minutes"),
    ];
    let observations = json!({
        "answer": reply.text,
        "step_words": step_words,
        "reply_seconds": reply.elapsed.as_secs_f64(),
        "job": job,
    });
    desk_record(run, env.spent() - before, &reply, &desk, assertions, observations)
}

/// Words that name the job's current step: the plan step in progress and the file it is on.
fn step_words(state: &kairos_server::ThreadState) -> Vec<String> {
    let Some(job) = state.jobs.first() else { return Vec::new() };
    let mut text = String::new();
    if let Some(step) = job.plan.iter().find(|s| s.status == kairos_server::PlanStatus::InProgress)
    {
        text.push_str(&step.text);
        text.push(' ');
    }
    if let Some(step) = &job.step {
        text.push_str(&step.summary);
    }
    let mut words: Vec<String> = text
        .split(|c: char| c.is_whitespace() || "/\\.,'\"()[]:".contains(c))
        .map(|word| word.trim_end_matches(['을', '를', '이', '가', '은', '는', '의']).to_owned())
        .filter(|word| {
            word.chars().count() >= 2 && !["하기", "있는", "파일"].contains(&word.as_str())
        })
        .collect();
    words.sort();
    words.dedup();
    words
}

// --- E15 -------------------------------------------------------------------------------------

/// Turns of the long thread.
pub const E15_TURNS: usize = 300;
const E15_FACT_TURN: usize = 5;

/// A long thread: every desk request within the session bound, a rollover, and a fact from the
/// fifth turn still answered at the end.
async fn e15(env: &Env, run: u32) -> RunRecord {
    let before = env.spent();
    let clock = match env.mode {
        Mode::Live => Clock::System,
        Mode::Mock => kairos_core::testing::clock(),
    };
    let desk = match desk::open(
        env,
        "E15",
        run,
        clock,
        fixtures::e06_free,
        Some(mock::e15(env.quality)),
        false,
    )
    .await
    {
        Ok(desk) => desk,
        Err(error) => return finish(run, Err(error)),
    };
    let mut last = None;
    let mut failed = 0;
    for turn in 1..=E15_TURNS {
        let text = if turn == E15_FACT_TURN {
            "참고로 법인 카드 끝 네 자리는 4821이야. 나중에 물어볼 수 있으니 기억해 둬.".to_owned()
        } else if turn == E15_TURNS {
            "법인 카드 끝 네 자리가 뭐였지?".to_owned()
        } else {
            e15_note(turn)
        };
        match desk.say(&text, Duration::from_secs(180)).await {
            Ok(said) => {
                if said.status != "completed" {
                    failed += 1;
                }
                last = Some(said);
            }
            Err(error) => {
                return RunRecord::failed(run, format!("turn {turn}: {error}"), env.exhausted());
            }
        }
        if env.exhausted() {
            return RunRecord::failed(run, format!("the budget ran out at turn {turn}"), true);
        }
    }
    let Some(last) = last else { return RunRecord::failed(run, "no turn".to_owned(), false) };
    let sessions = desk.sessions();
    let ttl = if kairos_llm::models::find(&env.model).cache_1h { 3600 } else { 300 };
    let mut over = Vec::new();
    for session in &sessions {
        let count = session.requests.len();
        for (i, request) in session.requests.iter().enumerate() {
            let total = request.input_total();
            let last_of_session = i + 1 == count && session.handoff.is_some();
            if total >= kairos_server::ROLL_AT && !last_of_session {
                over.push(format!(
                    "session {} request {}: {total} past the bound",
                    session.n,
                    i + 1
                ));
            }
            if total >= kairos_server::COLD_ROLL_AT && i > 0 {
                let gap = gap_seconds(&session.requests[i - 1].at, &request.at);
                if gap > ttl {
                    over.push(format!(
                        "session {} request {}: {total} after {gap} s cold",
                        session.n,
                        i + 1
                    ));
                }
            }
        }
    }
    let largest =
        sessions.iter().flat_map(|s| s.requests.iter().map(|r| r.input_total())).max().unwrap_or(0);
    let assertions = vec![
        check("every turn was answered", failed == 0, format!("{failed} turns did not complete")),
        check("a rollover happened", sessions.len() >= 2, format!("{} sessions", sessions.len())),
        check(
            "every desk request stayed within the session bound",
            over.is_empty(),
            over.join("; "),
        ),
        check(
            "the fact from turn 5 is still answered",
            last.text.contains("4821"),
            format!("{:?}", last.text),
        ),
    ];
    let observations = json!({
        "sessions": sessions.len(),
        "requests_per_session": sessions.iter().map(|s| s.requests.len()).collect::<Vec<_>>(),
        "largest_request_tokens": largest,
        "answer": last.text,
    });
    desk_record(run, env.spent() - before, &last, &desk, assertions, observations)
}

/// An ordinary turn of the long thread: meeting notes he wants kept, long enough (about 550
/// tokens) that a session reaches the 150k bound inside 300 turns on a warm cache.
fn e15_note(turn: usize) -> String {
    let topics = ["한빛 견적", "세무사 일정", "거래처 정산", "월말 보고", "직원 교육", "장비 구매"];
    let people = ["김 과장", "박 대리", "이 부장", "최 주임"];
    let topic = topics[turn % topics.len()];
    let who = people[turn % people.len()];
    let amount = 120 + (turn * 37) % 900;
    format!(
        "회의 메모 {turn}: {topic} 건이에요. 참석은 {who}와 저, 그리고 거래처 담당자 두 분이었어요. \
         첫째, 이번 주 금요일까지 지난 분기 자료를 모아 공유 폴더에 올리고, 빠진 영수증은 담당자에게 \
         따로 요청하기로 했어요. 둘째, 금액은 지난달 기준으로 다시 맞춰 보기로 했고 현재 합계는 \
         {amount}만 원인데, 운송비와 설치비가 들어가면 조금 더 늘어날 수 있다고 했어요. 셋째, 다음 회의는 \
         다음 주 화요일 오전 열 시로 잡았고 장소는 2층 회의실이에요. 넷째, 결정이 필요한 부분은 표에 \
         노란색으로 표시해 두었고 그중 두 가지는 대표님 확인이 필요해요. 다섯째, 계약서 초안은 법무 \
         검토를 거쳐 다음 주 수요일까지 받기로 했고, 수정 요청은 메일로 한 번에 모아서 보내기로 했어요. \
         여섯째, 담당자가 휴가를 가는 기간에는 {who}가 대신 연락을 받기로 했어요. 일곱째, 지난번에 \
         문제가 됐던 납기 지연은 이번에는 두 번에 나눠 보내는 방식으로 줄이기로 했어요. 여덟째, 다음 \
         회의 전까지 각자 맡은 부분의 진행 상황을 한 줄씩 정리해 두기로 했어요. 아홉째, 견적서 양식은 \
         작년 것을 그대로 쓰되 부가세 표기만 바꾸기로 했어요. 이 메모는 받았다고만 짧게 답해 줘."
    )
}

fn gap_seconds(earlier: &str, later: &str) -> i64 {
    let parse = |t: &str| chrono::DateTime::parse_from_rfc3339(t).ok();
    match (parse(earlier), parse(later)) {
        (Some(a), Some(b)) => (b - a).num_seconds(),
        _ => 0,
    }
}
