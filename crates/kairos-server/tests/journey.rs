//! The owner's whole journey over the HTTP API, with Claude's side from a cassette: he writes
//! in the thread, the desk hands the work to a job, the job's mail waits on a card, he answers
//! the card, the host sends it once, the job reports and ends, and the record shows the steps,
//! the decision, the outcome and what it cost.
//!
//! `KAIROS_CASSETTE` picks where Claude's side comes from (`kairos_llm::testing::cassette`):
//! `replay` (the default) serves `tests/cassettes/<name>.json`; `live` asks the real API;
//! `record` asks it and writes a new cassette (to `KAIROS_CASSETTE_DIR` when set). Without
//! `ANTHROPIC_API_KEY`, `live` and `record` skip. Against the real API only outcomes are checked
//! (states, records, files, mail sent), never the model's words; a replay also checks that every
//! recorded exchange was used and that the ledger booked exactly the cassette's usage. A replay
//! proves the plumbing, not the model.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use kairos_core::{
    DataDirs, agent::Settings, config::Config, connections::Connections, prompt, testing,
    toolbox::Toolbox, usage::Ledger,
};
use kairos_llm::{
    Client,
    testing::cassette::{Cassette, CassetteServer, Mode},
};
use kairos_server::{AppState, TaskManager, router};
use kairos_tools::{
    mcp::{ServerSpec, vault::MemoryVault},
    testing::{MailFixture, sent_mail, serve_mail},
};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const CASSETTES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/cassettes");
const MAIL_TOOL: &str = "mcp__mail__send_mail";

/// The lane of a request: the desk, a job, or the desk's handoff note.
fn lane_of(body: &Value) -> String {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let last_user = messages.iter().rev().find(|m| m["role"] == "user");
    let handoff = last_user
        .and_then(|m| m["content"].as_array().cloned())
        .unwrap_or_default()
        .iter()
        .any(|b| b["text"] == prompt::HANDOFF_REQUEST);
    let first = messages.first().map(|m| m["content"][0]["text"].as_str().unwrap_or("").to_owned());
    if handoff {
        "handoff"
    } else if first.unwrap_or_default().contains("Lane: desk") {
        "desk"
    } else {
        "job"
    }
    .to_owned()
}

/// What the owner does with a card.
#[derive(Clone, Copy)]
enum Answer {
    Approve,
    Decline,
}

/// A card as it was when it appeared, and what was true then.
struct Seen {
    card: Value,
    mail_before: usize,
}

struct Journey {
    temp: tempfile::TempDir,
    /// Taken out by `finish`.
    cassette: Option<CassetteServer>,
    app: Router,
    _state: AppState,
    loops: Vec<JoinHandle<()>>,
    settings: Settings,
    /// Everything `/api/thread/events` sent, as (event name, data).
    stream: Arc<Mutex<Vec<(String, Value)>>>,
    follower: JoinHandle<()>,
}

impl Drop for Journey {
    fn drop(&mut self) {
        self.follower.abort();
        for task in &self.loops {
            task.abort();
        }
    }
}

impl Journey {
    /// `None` when the mode needs the real API and there is no key.
    async fn start(name: &str) -> Option<Self> {
        let cassette = CassetteServer::start(CASSETTES, name, lane_of).await?;
        let settings = Settings::from_config(&Config::default());
        let temp = tempfile::tempdir().expect("temp dir");
        let (app, state, loops) = start(temp.path(), &cassette, &settings).await;
        let stream = Arc::new(Mutex::new(Vec::new()));
        let follower = tokio::spawn(follow(app.clone(), stream.clone()));
        Some(Self {
            temp,
            cassette: Some(cassette),
            app,
            _state: state,
            loops,
            settings,
            stream,
            follower,
        })
    }

    fn cassette(&self) -> &CassetteServer {
        self.cassette.as_ref().expect("the cassette server")
    }

    fn mode(&self) -> Mode {
        self.cassette().mode()
    }

    fn data(&self) -> PathBuf {
        self.temp.path().join("data")
    }

    fn work(&self) -> PathBuf {
        self.temp.path().join("work")
    }

    fn sent(&self) -> Vec<Value> {
        sent_mail(&self.temp.path().join("mail.jsonl"))
    }

    async fn api(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        api(&self.app, method, path, body).await
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.api("GET", path, None).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        body
    }

    async fn post(&self, text: &str) {
        let (status, body) =
            self.api("POST", "/api/thread/messages", Some(json!({"text": text}))).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    }

    async fn entries(&self) -> Vec<Value> {
        self.get("/api/thread?limit=1000").await["entries"].as_array().cloned().unwrap_or_default()
    }

    /// How long a wait may take: a replay is quick, the real model is not.
    fn patience(&self) -> Duration {
        if self.mode().is_real() { Duration::from_secs(20 * 60) } else { Duration::from_secs(30) }
    }

    /// Answers every card the way `answer` says (a question gets `reply`) until a job has
    /// ended, no card waits and nothing is at work. Returns the cards as they appeared.
    async fn drive(&self, answer: impl Fn(&Value) -> Answer, reply: &str) -> Vec<Seen> {
        let deadline = tokio::time::Instant::now() + self.patience();
        let mut seen: Vec<Seen> = Vec::new();
        let mut idle_polls = 0;
        let mut prose_replies = 0;
        loop {
            self.cassette().check();
            let state = self.get("/api/thread/state").await;
            let pending = state["pending"].as_array().cloned().unwrap_or_default();
            // He answers when the work that raised the card has parked on it, as a person
            // reading the card later would; an answer during the run would race its last step.
            let parked = |card: &Value| match card["job"].as_str() {
                Some(job) => state["jobs"].as_array().into_iter().flatten().all(|j| {
                    j["id"] != job || j["status"].as_str().is_some_and(|s| s.starts_with("waiting"))
                }),
                None => state["desk"]["busy"] == false,
            };
            if let Some(card) = pending
                .iter()
                .find(|card| !seen.iter().any(|s| s.card["id"] == card["id"]) && parked(card))
            {
                let id = card["id"].as_u64().expect("card id");
                seen.push(Seen { card: card.clone(), mail_before: self.sent().len() });
                let (status, body) = if card["kind"] == "question" {
                    let path = format!("/api/decisions/{id}/answer");
                    self.api("POST", &path, Some(json!({"answer": reply}))).await
                } else {
                    let approved = matches!(answer(card), Answer::Approve);
                    let path = format!("/api/decisions/{id}/approve");
                    self.api("POST", &path, Some(json!({"approved": approved}))).await
                };
                assert_eq!(status, StatusCode::NO_CONTENT, "card {card}: {body}");
                idle_polls = 0;
                continue;
            }
            let calm = pending.is_empty()
                && state["jobs"].as_array().is_some_and(Vec::is_empty)
                && state["desk"]["busy"] == false
                && state["desk"]["waiting"] == 0;
            if calm {
                idle_polls += 1;
                // The real desk may ask in words instead of on a card: he answers in the thread.
                if idle_polls == 3 && prose_replies < 3 && self.asked_in_words().await {
                    prose_replies += 1;
                    self.post(reply).await;
                    idle_polls = 0;
                    continue;
                }
                // Settled for a while: a job ended, or nothing more will happen.
                if idle_polls >= 10 {
                    let entries = self.entries().await;
                    assert!(
                        !of(&entries, "job", "finished").is_empty(),
                        "everything went quiet but no job ended: {entries:#?}"
                    );
                    return seen;
                }
            } else {
                idle_polls = 0;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "the journey did not settle; state {state:#}\nthread {:#?}",
                self.entries().await
            );
            let pause = if self.mode().is_real() { 500 } else { 20 };
            tokio::time::sleep(Duration::from_millis(pause)).await;
        }
    }

    /// Whether the desk's last words are a question he has not answered, before any job ended.
    async fn asked_in_words(&self) -> bool {
        let entries = self.entries().await;
        if !of(&entries, "job", "finished").is_empty() {
            return false;
        }
        let asked = entries.iter().rposition(|e| {
            e["from"] == "desk"
                && e["event"]["type"] == "text"
                && e["event"]["text"].as_str().is_some_and(|t| t.trim_end().ends_with('?'))
        });
        asked.is_some_and(|at| {
            !entries[at..]
                .iter()
                .any(|e| e["from"] == "owner" && e["event"]["type"] == "user_message")
        })
    }

    /// On a replay, the record matches what the cassette's job did: the same steps, the files
    /// its editor created, as many question cards as it asked, and the status of its last
    /// report. Taken from the cassette, so a new recording replays with these checks too.
    fn replay_checks(&self, snapshot: &Value, finished: &Value, seen: &[Seen]) {
        let Some(cassette) = self.cassette().cassette() else { return };
        let calls = job_calls(cassette);
        let expected: Vec<String> = calls
            .iter()
            .map(|call| {
                let name = call["name"].as_str().unwrap_or_default();
                if name.starts_with("mcp__") { "mcp".to_owned() } else { name.to_owned() }
            })
            .collect();
        let steps: Vec<String> = events_of(snapshot, "tool_started")
            .iter()
            .filter_map(|e| e["name"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(steps, expected, "the record's steps are the cassette's tool calls");
        for call in calls.iter().filter(|c| c["input"]["command"] == "create") {
            let path = call["input"]["path"].as_str().unwrap_or_default();
            assert!(self.work().join(path).is_file(), "{path} was created");
        }
        let asked = calls.iter().filter(|c| c["name"] == "ask_user").count();
        assert_eq!(seen.iter().filter(|s| s.card["kind"] == "question").count(), asked);
        let last_report = calls.iter().rev().find(|c| c["name"] == "report");
        let status = match last_report.and_then(|c| c["input"]["status"].as_str()) {
            Some("done") => "completed",
            Some(other) => other,
            None => "completed",
        };
        assert_eq!(finished["event"]["status"], status, "{finished:#}");
    }

    /// The decision record on disk.
    fn record(&self, id: u64) -> Value {
        let path = self.data().join("decisions").join(format!("{id}.json"));
        serde_json::from_str(&fs::read_to_string(path).expect("decision record")).expect("json")
    }

    /// The stream's thread entries, in the order they came.
    fn streamed(&self) -> Vec<Value> {
        let stream = self.stream.lock().unwrap_or_else(PoisonError::into_inner);
        let mut entries: Vec<Value> = Vec::new();
        for (name, data) in stream.iter() {
            match name.as_str() {
                "snapshot" => {
                    entries.extend(data["entries"].as_array().cloned().unwrap_or_default())
                }
                "entry" => entries.push(data.clone()),
                _ => {}
            }
        }
        entries
    }

    /// The job that ended: its id, its record (`/api/tasks/{id}`, also listed in `/api/tasks`
    /// and `/api/records`) and its report in the thread.
    async fn job_record(&self) -> (String, Value, Value) {
        let entries = self.entries().await;
        let finished = of(&entries, "job", "finished");
        assert_eq!(finished.len(), 1, "one job ended: {entries:#?}");
        let finished = finished[0].clone();
        let job = finished["job"].as_str().expect("job id").to_owned();
        let snapshot = self.get(&format!("/api/tasks/{job}")).await;
        assert_eq!(snapshot["task"]["kind"], "job");
        assert_eq!(snapshot["task"]["status"], finished["event"]["status"]);
        assert!(snapshot["task"]["turns"].as_u64().is_some_and(|t| t > 0), "{snapshot:#}");
        let records = self.get("/api/records").await;
        let listed = records.as_array().into_iter().flatten().find(|r| r["id"] == job.as_str());
        assert!(listed.is_some_and(|r| r["status"] == snapshot["task"]["status"]), "{records:#}");
        let listed = self.get("/api/tasks").await;
        assert!(listed.as_array().into_iter().flatten().any(|t| t["id"] == job.as_str()));
        (job, snapshot, finished)
    }

    /// What it cost: the job's record and the ledger agree with the responses' usage. On a
    /// replay that is exactly the cassette's numbers.
    fn check_cost(&self, snapshot: &Value) {
        let job_cost = snapshot["task"]["cost_usd"].as_f64().expect("cost");
        // Each turn's line carries the job's total so far.
        let last = events_of(snapshot, "turn_finished")
            .last()
            .and_then(|e| e["cost_usd"].as_f64())
            .expect("a finished turn");
        assert!(job_cost > 0.0 && (job_cost - last).abs() < 1e-9, "{job_cost} vs {last}");
        let booked = Ledger::new(DataDirs::new(self.data()).usage).total();
        assert!(booked >= job_cost - 1e-9, "the ledger has {booked}, the job {job_cost}");
        if let Some(cassette) = self.cassette().cassette() {
            let model = &self.settings.model;
            let expected_job: f64 = cassette
                .exchanges
                .iter()
                .filter(|exchange| exchange.lane == "job")
                .map(|exchange| exchange.cost_usd(model))
                .sum();
            assert!((job_cost - expected_job).abs() < 1e-9, "{job_cost} vs {expected_job}");
            let expected = cassette.cost_usd(model);
            assert!((booked - expected).abs() < 1e-9, "ledger {booked} vs cassette {expected}");
        }
    }

    /// The day's journal (일 진행 기록): the job and the decision, with their states.
    async fn journal(&self) -> Vec<Value> {
        let day = &testing::MOMENT[..10];
        self.get(&format!("/api/journal?day={day}")).await.as_array().cloned().unwrap_or_default()
    }

    /// Stops the server's loops, then ends the cassette (see `CassetteServer::finish`).
    fn finish(mut self) {
        let cassette = self.cassette.take().expect("the cassette server");
        drop(self);
        cassette.finish();
    }
}

async fn start(
    root: &Path,
    cassette: &CassetteServer,
    settings: &Settings,
) -> (Router, AppState, Vec<JoinHandle<()>>) {
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    let workdir = root.join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let mut config = Config::default();
    config.mcp.windows_registry = false;
    let connections = Connections::new(&config, Arc::new(MemoryVault::new()));
    let (near, far) = tokio::io::duplex(64 * 1024);
    let fixture = MailFixture {
        sent_log: root.join("mail.jsonl"),
        page: String::new(),
        inbox: String::new(),
    };
    tokio::spawn(serve_mail(far, fixture));
    connections.hub().attach_stream(ServerSpec::stdio("mail", "unused", &[]), near);
    connections.settle(Duration::from_secs(20)).await;
    let toolbox = Toolbox { mcp: Some(connections), ..testing::toolbox() };
    let key = cassette.api_key();
    let options = cassette.client_options();
    let manager = TaskManager::new(
        settings.clone(),
        toolbox,
        dirs,
        workdir,
        Arc::new(move || Client::new(key, options.clone()).map_err(|e| e.to_string())),
    );
    let state = AppState::new(manager, TOKEN.to_owned());
    let loops = state.tasks_arc().spawn_loops();
    (router(state.clone()), state, loops)
}

async fn api(app: &Router, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"));
    let request = match body {
        Some(body) => request
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .expect("request");
    let response = app.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response.into_body().collect().await.expect("body").to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// Follows `/api/thread/events` as the window does and keeps every event.
async fn follow(app: Router, into: Arc<Mutex<Vec<(String, Value)>>>) {
    let request = Request::builder()
        .uri("/api/thread/events")
        .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .expect("request");
    let response = app.oneshot(request).await.expect("response");
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let mut buffer = String::new();
    while let Some(Ok(frame)) = body.frame().await {
        let Ok(data) = frame.into_data() else { continue };
        buffer.push_str(&String::from_utf8_lossy(&data));
        while let Some(end) = buffer.find("\n\n") {
            let block: String = buffer.drain(..end + 2).collect();
            let mut name = String::new();
            let mut data = String::new();
            for line in block.lines() {
                if let Some(value) = line.strip_prefix("event:") {
                    name = value.trim().to_owned();
                } else if let Some(value) = line.strip_prefix("data:") {
                    data.push_str(value.trim_start());
                }
            }
            if let Ok(value) = serde_json::from_str(&data) {
                into.lock().unwrap_or_else(PoisonError::into_inner).push((name, value));
            }
        }
    }
}

/// The tool calls of the cassette's job lane, in order.
fn job_calls(cassette: &Cassette) -> Vec<Value> {
    cassette
        .exchanges
        .iter()
        .filter(|exchange| exchange.lane == "job")
        .flat_map(|exchange| exchange.tool_uses())
        .collect()
}

fn of(entries: &[Value], from: &str, kind: &str) -> Vec<Value> {
    entries.iter().filter(|e| e["from"] == from && e["event"]["type"] == kind).cloned().collect()
}

fn events_of(snapshot: &Value, kind: &str) -> Vec<Value> {
    snapshot["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["type"] == kind)
        .cloned()
        .collect()
}

/// The place of the first entry of `kind` from `from` in `entries`.
fn place(entries: &[Value], from: &str, kind: &str) -> usize {
    entries
        .iter()
        .position(|e| e["from"] == from && e["event"]["type"] == kind)
        .unwrap_or_else(|| panic!("no {kind} entry from {from} in {entries:#?}"))
}

#[tokio::test]
async fn the_owner_asks_approves_the_mail_and_the_record_shows_the_whole_job() {
    let Some(journey) = Journey::start("journey-approve").await else { return };
    let ask = "견적서 초안을 견적서.md로 만들어서 세무사님(tax@example.com)께 메일로 보내 줘.";
    journey.post(ask).await;
    let seen = journey.drive(|_| Answer::Approve, "네, 그렇게 해 주세요.").await;

    // The mail waited on a card: nothing was sent before his yes, once after it.
    let mails: Vec<&Seen> = seen.iter().filter(|s| s.card["tool"] == MAIL_TOOL).collect();
    assert_eq!(
        mails.len(),
        1,
        "one mail card: {:?}",
        seen.iter().map(|s| &s.card).collect::<Vec<_>>()
    );
    let card = &mails[0].card;
    assert_eq!(card["kind"], "approval");
    assert_eq!(card["effect"], "outward");
    assert!(card["job"].is_string(), "the job's card: {card:#}");
    assert_eq!(mails[0].mail_before, 0, "nothing is sent before his yes");
    let sent = journey.sent();
    assert_eq!(sent.len(), 1, "sent once: {sent:?}");
    assert_eq!(sent[0]["to"], "tax@example.com");
    let id = card["id"].as_u64().expect("id");
    let stored = journey.record(id);
    assert_eq!(stored["state"], "done");
    assert_eq!(
        stored["input_sha256"],
        kairos_server::call_sha256(MAIL_TOOL, &sent[0]),
        "what was sent is what he approved"
    );
    assert!(journey.work().join("견적서.md").is_file(), "the job wrote the draft");

    // The job's record: its steps, the decision, the outcome (the window's 완료), the cost.
    let (job, snapshot, finished) = journey.job_record().await;
    assert_eq!(card["job"], job.as_str());
    assert_eq!(finished["event"]["status"], "completed", "{finished:#}");
    assert_eq!(finished["event"]["report"]["status"], "done", "{finished:#}");
    // Steps as the record lists them: (tool, summary); connected tools read `mcp`.
    let steps: Vec<(String, String)> = events_of(&snapshot, "tool_started")
        .iter()
        .map(|e| {
            let field = |key: &str| e[key].as_str().unwrap_or_default().to_owned();
            (field("name"), field("summary"))
        })
        .collect();
    let mailed =
        steps.iter().any(|(name, summary)| name == "mcp" && summary.starts_with("mail: send_mail"));
    assert!(mailed && steps.iter().any(|(name, _)| name == "report"), "{steps:?}");
    journey.replay_checks(&snapshot, &finished, &seen);
    assert!(events_of(&snapshot, "approval_requested").iter().any(|e| e["id"] == id));
    assert!(
        events_of(&snapshot, "approval_resolved")
            .iter()
            .any(|e| e["id"] == id && e["approved"] == true)
    );
    assert!(events_of(&snapshot, "decision").iter().any(|e| e["id"] == id && e["state"] == "done"));
    journey.check_cost(&snapshot);
    let journal = journey.journal().await;
    assert!(
        journal
            .iter()
            .any(|e| e["kind"] == "decision" && e["id"] == card["label"] && e["status"] == "done"),
        "{journal:#?}"
    );
    assert!(journal.iter().any(|e| e["kind"] == "job" && e["job"] == job.as_str()), "{journal:#?}");

    // The window's stream saw it in order: his words, the card, his yes, the act, the report.
    let streamed = journey.streamed();
    let order = [
        place(&streamed, "owner", "user_message"),
        place(&streamed, "job", "approval_requested"),
        place(&streamed, "owner", "approval_resolved"),
        place(&streamed, "host", "decision"),
        place(&streamed, "job", "finished"),
    ];
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?} in {streamed:#?}");
    assert_eq!(streamed[order[0]]["event"]["text"], ask);
    journey.finish();
}

#[tokio::test]
async fn the_owner_answers_a_question_and_declines_the_mail_and_nothing_is_sent() {
    let Some(journey) = Journey::start("journey-decline").await else { return };
    let ask = "회의록.md 정리해서 김 부장님께 메일로 보내 줘. 주소를 모르면 물어봐.";
    let reply = "kim@example.com 이에요.";
    journey.post(ask).await;
    let seen = journey.drive(|_| Answer::Decline, reply).await;

    let questions: Vec<&Seen> = seen.iter().filter(|s| s.card["kind"] == "question").collect();
    let mails: Vec<&Seen> = seen.iter().filter(|s| s.card["tool"] == MAIL_TOOL).collect();
    assert!(
        !mails.is_empty(),
        "a mail card: {:?}",
        seen.iter().map(|s| &s.card).collect::<Vec<_>>()
    );
    assert!(journey.sent().is_empty(), "he declined; nothing was sent");
    for mail in &mails {
        let id = mail.card["id"].as_u64().expect("id");
        assert_eq!(journey.record(id)["state"], "denied");
    }
    let entries = journey.entries().await;
    let answered = of(&entries, "owner", "question_answered");
    assert_eq!(answered.len(), questions.len(), "{entries:#?}");
    if let Some(answer) = answered.first() {
        assert_eq!(answer["event"]["answer"], reply);
    }
    let declined = of(&entries, "owner", "approval_resolved");
    assert!(declined.iter().all(|e| e["event"]["approved"] == false), "{declined:#?}");

    let (_, snapshot, finished) = journey.job_record().await;
    // It did not claim the work done: the window shows 일부 완료 or 막힘, not 완료.
    let status = finished["event"]["status"].as_str().unwrap_or_default().to_owned();
    assert!(status == "partial" || status == "blocked", "{finished:#}");
    journey.check_cost(&snapshot);
    journey.replay_checks(&snapshot, &finished, &seen);
    journey.finish();
}
