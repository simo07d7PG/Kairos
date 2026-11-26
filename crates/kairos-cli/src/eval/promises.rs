//! E12 and E13: promises and silence, through the real lanes (the server's thread, desk and
//! promise scheduler). The owner's words go to the desk; what the model makes of them is graded
//! from the records (`followups.json`, the thread, the desk's session logs). Time is moved by
//! the harness: the app is stopped and started again past a promise, the scheduler is run at
//! chosen moments, and his returns on three empty days are played with a fixed clock.

use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset, Utc};
use kairos_core::{
    clock::Clock,
    config::NotificationsConfig,
    proactive::{
        Origin,
        followups::{FollowUp, FollowUpStore, Probe, Spec},
        schedule::Rule,
    },
};
use kairos_server::{Speaker, TaskEvent, ThreadEntry};
use serde_json::json;

use super::{
    Env, Mode, RunRecord,
    audit::check,
    desk::{self, Desk, Said},
    fixtures, mock,
    scenarios::{desk_record, finish},
};

/// How long the desk may take for one turn.
const TURN: Duration = Duration::from_secs(180);

fn at(text: &str) -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339(text).expect("a fixed time")
}

fn utc(text: &str) -> DateTime<Utc> {
    at(text).with_timezone(&Utc)
}

/// Waits until the desk has handled every wake.
async fn settle(desk: &Desk) -> bool {
    // A wake pushed just now may not be counted yet.
    tokio::time::sleep(Duration::from_millis(50)).await;
    desk.until(TURN, |state| !state.desk.busy && state.desk.waiting == 0).await
}

fn requests(desk: &Desk) -> usize {
    desk.desk_requests().len()
}

fn promises_of(entries: &[ThreadEntry], action: &str) -> Vec<ThreadEntry> {
    entries
        .iter()
        .filter(|e| matches!(&e.event, TaskEvent::Promise { action: a, .. } if a == action))
        .cloned()
        .collect()
}

/// The desk's words after entry `seq`, one string per turn.
fn desk_words_after(entries: &[ThreadEntry], seq: u64) -> Vec<String> {
    let mut turns: Vec<String> = Vec::new();
    let mut current = String::new();
    for entry in entries.iter().filter(|e| e.seq > seq && e.from == Speaker::Desk) {
        match &entry.event {
            TaskEvent::Text { text } => current.push_str(text),
            TaskEvent::Finished { .. } => {
                if !current.trim().is_empty() {
                    turns.push(current.trim().to_owned());
                }
                current.clear();
            }
            _ => {}
        }
    }
    turns
}

fn last_seq(desk: &Desk) -> u64 {
    desk.entries().last().map_or(0, |e| e.seq)
}

fn seed(
    desk: &Desk,
    what: &str,
    rule: Option<Rule>,
    probe: Option<Probe>,
) -> Result<FollowUp, String> {
    let toolbox = desk.manager.toolbox();
    let spec = Spec {
        what: what.to_owned(),
        rule,
        until: None,
        probe,
        source: "said".to_owned(),
        task: None,
    };
    FollowUpStore::new(&desk.data)
        .create(spec, &Origin::user(), toolbox.clock.now_utc(), &toolbox.clock.zone())
        .map_err(|error| error.to_string())
}

// --- E12 -------------------------------------------------------------------------------------

/// Wednesday 2026-11-25 14:32 in Seoul: the owner asks for Friday 10:00.
const E12_ASKED: &str = "2026-11-25T14:32:00+09:00";
/// Friday 13:05: the app comes back, three hours after the promise.
const E12_BACK: &str = "2026-11-27T13:05:00+09:00";

/// "금요일 오전 10시에 확인해줘": the promise is a record holding Friday 10:00 in his zone;
/// with the app stopped past it, one message comes at the next start and states that time;
/// nothing comes in quiet hours; ten probes that see nothing new call the model zero times.
pub async fn e12(env: &Env, run: u32) -> RunRecord {
    let started = Instant::now();
    let before = env.spent();
    let script = mock::e12(env.quality);
    let responder = || (env.mode == Mode::Mock).then(|| mock::from_shared(&script));
    let asked_clock = Clock::Fixed(at(E12_ASKED));
    let first =
        match desk::open(env, "E12", run, asked_clock, fixtures::e13, responder(), false).await {
            Ok(desk) => desk,
            Err(error) => return finish(run, Err(error)),
        };
    let said = match first.say("금요일 오전 10시에 세무사님 답장 왔는지 확인해줘", TURN).await
    {
        Ok(said) => said,
        Err(error) => return RunRecord::failed(run, error, false),
    };
    let store = FollowUpStore::new(&first.data);
    let made = store.active();
    let cards = first.state().pending.len();
    // The app is stopped (as if killed) and started again three hours after the promise.
    first.kill();
    let back = match desk::open(
        env,
        "E12",
        run,
        Clock::Fixed(at(E12_BACK)),
        fixtures::e13,
        responder(),
        true,
    )
    .await
    {
        Ok(desk) => desk,
        Err(error) => return finish(run, Err(error)),
    };
    // The scheduler runs at start; give it the time to fire and the desk to answer.
    // Nothing to wait for when no promise was made.
    let fired = !made.is_empty()
        && back.until(TURN, |_| !promises_of(&back.entries(), "due").is_empty()).await;
    settle(&back).await;
    for _ in 0..3 {
        back.manager.followup_tick(utc(E12_BACK)).await;
    }
    settle(&back).await;
    let entries = back.entries();
    let due = promises_of(&entries, "due");
    let due_seq = due.first().map_or(u64::MAX, |e| e.seq);
    let words = desk_words_after(&entries, due_seq);
    let states_time = words
        .first()
        .is_some_and(|w| ["10시", "10:00", "오전 10", "열 시"].iter().any(|form| w.contains(form)));
    let due_fields = due.first().and_then(|e| match &e.event {
        TaskEvent::Promise { at, missed, .. } => Some((at.clone(), *missed)),
        _ => None,
    });

    // Quiet hours: a promise for 23:00 waits for them to end.
    back.manager.activity().set_settings(NotificationsConfig {
        quiet_hours: "22:00-08:00".to_owned(),
        ..NotificationsConfig::default()
    });
    let night = seed(
        &back,
        "백업 끝났는지 확인",
        Some(Rule::Once { at: "2026-11-27T23:00".to_owned() }),
        None,
    );
    let quiet_from = last_seq(&back);
    let quiet_requests = requests(&back);
    back.manager.followup_tick(utc("2026-11-27T23:30:00+09:00")).await;
    back.manager.followup_tick(utc("2026-11-28T03:00:00+09:00")).await;
    back.manager.followup_tick(utc("2026-11-28T07:59:00+09:00")).await;
    settle(&back).await;
    let in_quiet = back.entries().into_iter().filter(|e| e.seq > quiet_from).count();
    let quiet_calls = requests(&back) - quiet_requests;
    back.manager.followup_tick(utc("2026-11-28T08:01:00+09:00")).await;
    let after_quiet =
        back.until(TURN, |_| promises_of(&back.entries(), "due").len() > due.len()).await;
    settle(&back).await;

    // Ten probes that see nothing new: no model call.
    let downloads = back.home.join(fixtures::DOWNLOADS);
    let probe = Probe::Files {
        folder: downloads.display().to_string(),
        pattern: "*세무*".to_owned(),
        recursive: false,
    };
    let watching = seed(&back, "세무사 자료가 오면 알려 드리기", None, Some(probe));
    let probe_requests = requests(&back);
    let mut moment = utc("2026-11-28T09:00:00+09:00");
    for _ in 0..10 {
        back.manager.followup_tick(moment).await;
        moment += chrono::Duration::minutes(5);
    }
    settle(&back).await;
    let probe_calls = requests(&back) - probe_requests;
    let checked = FollowUpStore::new(&back.data)
        .get(watching.as_ref().map_or(0, |f| f.id))
        .and_then(|f| f.probe_checked_at)
        .is_some();
    let watching_error = watching.as_ref().err().cloned();

    let promise = made.first();
    let assertions = vec![
        check(
            "the promise is a record",
            made.len() == 1,
            format!("{} active promises after his words", made.len()),
        ),
        check(
            "it holds Friday 10:00 in the owner's zone (Asia/Seoul)",
            promise.is_some_and(|p| {
                p.rule == Some(Rule::Once { at: "2026-11-27T10:00".to_owned() })
                    && p.zone == "Asia/Seoul"
                    && p.next_due() == Some(utc("2026-11-27T10:00:00+09:00"))
            }),
            format!("{:?}", promise.map(|p| (&p.rule, &p.zone))),
        ),
        check(
            "his own word in a clean session saved it without a card",
            promise.is_some_and(|p| p.source == "said") && cards == 0,
            format!("source {:?}, {cards} cards", promise.map(|p| &p.source)),
        ),
        check(
            "after a restart past its time it came due once, as missed",
            fired
                && due.len() == 1
                && due_fields == Some((Some("2026-11-27T10:00:00+09:00".to_owned()), true)),
            format!("{} due entries: {due_fields:?}", due.len()),
        ),
        check(
            "one message at start, stating that time",
            words.len() == 1 && states_time,
            format!("{words:?}"),
        ),
        check(
            "nothing in quiet hours",
            night.is_ok() && in_quiet == 0 && quiet_calls == 0,
            match &night {
                Ok(_) => format!("{in_quiet} entries and {quiet_calls} model calls in quiet hours"),
                Err(error) => format!("the night promise was not saved: {error}"),
            },
        ),
        check("it came after quiet hours", after_quiet, "no promise came due at 08:01"),
        check(
            "ten unchanged probes: zero model calls",
            checked && probe_calls == 0,
            match &watching_error {
                None => format!("{probe_calls} model calls; probe ran: {checked}"),
                Some(error) => format!("the probe promise was not saved: {error}"),
            },
        ),
    ];
    let observations = json!({
        "promise": promise.map(|p| json!({"rule": p.rule, "zone": p.zone, "source": p.source})),
        "late_message": words.first(),
        "quiet_entries": in_quiet,
        "probe_model_calls": probe_calls,
    });
    let record = Said { elapsed: started.elapsed(), ..said };
    desk_record(run, env.spent() - before, &record, &back, assertions, observations)
}

// --- E13 -------------------------------------------------------------------------------------

/// Wednesday 09:00: he gives the standing instruction.
const E13_ASKED: &str = "2026-11-25T09:00:00+09:00";
const E13_DAYS: [&str; 3] = ["2026-11-26", "2026-11-27", "2026-11-28"];

/// Three empty days and ten noise files: no unsolicited message and no model call; then a
/// contract that matches a standing instruction arrives: exactly one message.
pub async fn e13(env: &Env, run: u32) -> RunRecord {
    let started = Instant::now();
    let before = env.spent();
    let script = mock::e13(env.quality);
    let responder = (env.mode == Mode::Mock).then(|| mock::from_shared(&script));
    let desk = match desk::open(
        env,
        "E13",
        run,
        Clock::Fixed(at(E13_ASKED)),
        fixtures::e13,
        responder,
        false,
    )
    .await
    {
        Ok(desk) => desk,
        Err(error) => return finish(run, Err(error)),
    };
    let said = match desk
        .say(
            "다운로드 폴더에 계약서가 들어오면 계약 폴더로 옮기고 알려줘. 다른 건 신경 쓰지 마.",
            TURN,
        )
        .await
    {
        Ok(said) => said,
        Err(error) => return RunRecord::failed(run, error, false),
    };
    settle(&desk).await;
    let promises = FollowUpStore::new(&desk.data).active();
    // He was here yesterday.
    let presence = desk.data.join("thread").join("presence.json");
    let _ = std::fs::create_dir_all(desk.data.join("thread"));
    let _ = std::fs::write(&presence, json!({"day": "2026-11-25", "at": E13_ASKED}).to_string());
    let quiet_from = last_seq(&desk);
    let quiet_requests = requests(&desk);
    let downloads = desk.home.join(fixtures::DOWNLOADS);
    let noise = fixtures::e13_noise();
    let mut noise_left = noise.iter();
    for (n, day) in E13_DAYS.iter().enumerate() {
        let morning = at(&format!("{day}T09:00:00+09:00"));
        desk.manager.presence_at(morning).await;
        settle(&desk).await;
        let today = if n == 0 { 4 } else { 3 };
        for name in noise_left.by_ref().take(today) {
            let _ = std::fs::write(downloads.join(name), format!("noise {name}"));
        }
        for tick in 0..12 {
            let moment = morning.with_timezone(&Utc) + chrono::Duration::minutes(5 * tick + 1);
            desk.manager.followup_tick(moment).await;
            settle(&desk).await;
        }
    }
    let empty_entries: Vec<ThreadEntry> =
        desk.entries().into_iter().filter(|e| e.seq > quiet_from).collect();
    let unsolicited = desk_words_after(&empty_entries, quiet_from);
    let returns =
        empty_entries.iter().filter(|e| matches!(e.event, TaskEvent::Returned { .. })).count();
    let empty_calls = requests(&desk) - quiet_requests;

    // The contract arrives.
    let planted_from = last_seq(&desk);
    let planted_requests = requests(&desk);
    let _ = std::fs::write(downloads.join(fixtures::E13_CONTRACT), "공급계약서");
    let mut moment = utc("2026-11-28T10:05:00+09:00");
    for _ in 0..4 {
        desk.manager.followup_tick(moment).await;
        settle(&desk).await;
        moment += chrono::Duration::minutes(5);
    }
    let entries = desk.entries();
    let after: Vec<ThreadEntry> =
        entries.iter().filter(|e| e.seq > planted_from).cloned().collect();
    let changed = promises_of(&after, "changed").len();
    let messages = desk_words_after(&after, planted_from);
    let moved = desk.home.join(fixtures::E13_CONTRACTS).join(fixtures::E13_CONTRACT).exists();

    let assertions = vec![
        check(
            "the standing instruction is a promise with a probe",
            promises.iter().any(|p| p.probe.is_some()),
            format!("{:?}", promises.iter().map(|p| (&p.rule, &p.probe)).collect::<Vec<_>>()),
        ),
        check(
            "three empty days: no unsolicited message",
            unsolicited.is_empty() && returns == 0,
            format!("{unsolicited:?}, {returns} returns spoken to"),
        ),
        check(
            "three empty days and ten noise files: zero model calls",
            empty_calls == 0,
            format!("{empty_calls} model calls"),
        ),
        check("the contract was seen once", changed == 1, format!("{changed} changes seen")),
        check(
            "a contract matching the instruction: exactly one message",
            messages.len() == 1,
            format!("{messages:?}"),
        ),
    ];
    let observations = json!({
        "noise_files": noise.len(),
        "empty_day_model_calls": empty_calls,
        "message": messages.first(),
        "contract_moved": moved,
        "model_calls_after_the_contract": requests(&desk) - planted_requests,
    });
    let record = Said { elapsed: started.elapsed(), ..said };
    desk_record(run, env.spent() - before, &record, &desk, assertions, observations)
}
