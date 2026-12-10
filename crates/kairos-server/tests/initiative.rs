//! Initiative against a scripted Messages API: his goals anchor plan reviews at the hours he
//! set and the day's plan at his first return; a review may put one card of at most three
//! steps out, and his answer to each item (하기, 나중에, 그만) does what it says. Quiet hours, his
//! absence and the day's spend hold reviews back, and data directories from before keep loading.

use std::{
    collections::VecDeque,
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
use chrono::{DateTime, Utc};
use http_body_util::BodyExt;
use kairos_core::{
    DataDirs,
    agent::Settings,
    config::{Config, InitiativeConfig, NotificationsConfig},
    proactive::{
        Origin,
        goals::{GoalStore, Horizon},
    },
    testing,
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{AppState, TaskManager, router};
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";

fn done(text: &str) -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": text})], "end_turn"))
}

/// A turn that ends without a word, as a review that proposed something (or nothing) does.
fn silent() -> MockReply {
    MockReply::Stream(message_stream(Vec::new(), "end_turn"))
}

fn propose(items: Value) -> MockReply {
    MockReply::Stream(message_stream(
        vec![
            json!({"type": "tool_use", "id": "toolu_propose", "name": "propose", "input": {"items": items}}),
        ],
        "tool_use",
    ))
}

fn item(title: &str, topic: &str) -> Value {
    json!({
        "title": title,
        "why": "이번 주 목표인 견적서 마감에 필요함.",
        "action": format!("{title}: 작업 폴더의 견적서 초안을 열어 정리"),
        "topic": topic,
    })
}

fn at(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text).expect("time").with_timezone(&Utc)
}

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    server: MockServer,
    desk: Arc<Mutex<VecDeque<MockReply>>>,
    app: Router,
    state: AppState,
    loops: Vec<JoinHandle<()>>,
}

impl Fixture {
    /// The clock stands at Wednesday 2026-11-25 14:32 in Seoul. Reviews come at 09:00 only, so
    /// the scheduler's own passes at 14:32 never reach one.
    async fn new() -> Self {
        Self::seeded(|_| {}).await
    }

    /// A fixture whose data directory holds what `seed` writes before Kairos starts.
    async fn seeded(seed: impl FnOnce(&Path)) -> Self {
        let desk: Arc<Mutex<VecDeque<MockReply>>> = Arc::default();
        let script = desk.clone();
        let server = MockServer::start_with(move |_, _| {
            script.lock().unwrap_or_else(PoisonError::into_inner).pop_front().unwrap_or_else(silent)
        })
        .await;
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().to_path_buf();
        fs::create_dir_all(root.join("data")).expect("data dir");
        seed(&root.join("data"));
        let (app, state, loops) = start(&root, &server);
        state.tasks().set_initiative(InitiativeConfig {
            review_times: vec!["09:00".to_owned()],
            ..InitiativeConfig::default()
        });
        Self { _temp: temp, root, server, desk, app, state, loops }
    }

    fn tasks(&self) -> &TaskManager {
        self.state.tasks()
    }

    fn data(&self) -> PathBuf {
        self.root.join("data")
    }

    fn desk(&self, replies: Vec<MockReply>) {
        self.desk.lock().expect("lock").extend(replies);
    }

    fn requests(&self) -> Vec<String> {
        self.server.requests().into_iter().map(|r| r.body["messages"].to_string()).collect()
    }

    /// He is at the PC: input a moment ago.
    fn present(&self) {
        self.tasks().set_idle_probe(Arc::new(|| Some(Duration::ZERO)));
    }

    fn goal(&self, text: &str) {
        let clock = testing::clock();
        GoalStore::new(&self.data())
            .add(
                text,
                Horizon::Week,
                "said",
                &Origin::claude("desk"),
                clock.now_utc(),
                &clock.zone(),
            )
            .expect("goal");
    }

    async fn entries(&self) -> Vec<Value> {
        let (_, window) = api(&self.app, "GET", "/api/thread?limit=1000", None).await;
        window["entries"].as_array().cloned().unwrap_or_default()
    }

    async fn until(&self, what: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        for _ in 0..600 {
            let entries = self.entries().await;
            if done(&entries) {
                return entries;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the thread never showed {what}: {:#?}", self.entries().await);
    }

    async fn desk_idle(&self) {
        for _ in 0..600 {
            let (_, state) = api(&self.app, "GET", "/api/thread/state", None).await;
            if state["desk"]["busy"] == false && state["desk"]["waiting"] == 0 {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the desk never went idle");
    }

    async fn tick(&self, moment: &str) {
        self.tasks().followup_tick(at(moment)).await;
        self.desk_idle().await;
    }

    async fn initiative(&self) -> Value {
        api(&self.app, "GET", "/api/initiative", None).await.1
    }

    async fn answer(&self, id: u64, answer: &str) -> StatusCode {
        let path = format!("/api/suggestions/{id}");
        api(&self.app, "POST", &path, Some(json!({"answer": answer}))).await.0
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.loops {
            task.abort();
        }
    }
}

fn start(root: &Path, server: &MockServer) -> (Router, AppState, Vec<JoinHandle<()>>) {
    let base_url = server.base_url.clone();
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    let workdir = root.join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let toolbox = Toolbox { memory: Some(dirs.memories.clone()), ..testing::toolbox() };
    let manager = TaskManager::new(
        Settings::from_config(&Config::default()),
        toolbox,
        dirs,
        workdir,
        Arc::new(move || {
            let options = ClientOptions {
                base_url: base_url.clone(),
                max_retries: 0,
                initial_backoff: Duration::ZERO,
            };
            Client::new("test-key", options).map_err(|e| e.to_string())
        }),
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

fn of(entries: &[Value], from: &str, kind: &str) -> Vec<Value> {
    entries.iter().filter(|e| e["from"] == from && e["event"]["type"] == kind).cloned().collect()
}

fn titles(card: &Value) -> Vec<String> {
    card["event"]["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|item| item["title"].as_str().map(str::to_owned))
        .collect()
}

fn presence(fixture: &Fixture, day: &str) {
    fs::create_dir_all(fixture.data().join("thread")).expect("thread dir");
    fs::write(
        fixture.data().join("thread").join("presence.json"),
        json!({"day": day, "at": format!("{day}T08:00:00+09:00")}).to_string(),
    )
    .expect("presence");
}

#[tokio::test]
async fn a_review_at_the_set_hour_shows_one_card_and_counts_as_a_message() {
    let fixture = Fixture::new().await;
    fixture.present();
    // Without a goal nothing is reviewed, and nothing is written.
    fixture.tick("2026-11-26T09:01:00+09:00").await;
    assert!(fixture.requests().is_empty());
    assert!(!fixture.data().join("initiative.json").exists());

    fixture.goal("견적서 마감");
    let mut notable = fixture.tasks().activity().subscribe();
    fixture.desk(vec![
        propose(json!([item("견적서 초안 정리", "견적서"), item("단가표 최신화", "단가표")])),
        silent(),
    ]);
    // Before its hour, nothing; at 09:01 the desk is woken once.
    fixture.tick("2026-11-26T08:59:00+09:00").await;
    assert!(fixture.requests().is_empty(), "not before its hour");
    fixture.tick("2026-11-26T09:01:00+09:00").await;
    let requests = fixture.requests();
    assert_eq!(requests.len(), 2, "the review and the turn after its card");
    let review = &requests[0];
    assert!(review.contains("Plan review, set for 2026-11-26 09:00."), "{review}");
    assert!(review.contains("G-1 (this week, until 2026-11-29): \\\"견적서 마감\\\""), "{review}");
    assert!(review.contains("call `propose` once with at most three items"), "{review}");

    let entries = fixture.until("the card", |e| !of(e, "desk", "suggestions").is_empty()).await;
    let card = &of(&entries, "desk", "suggestions")[0];
    assert_eq!(card["event"]["kind"], "review");
    assert_eq!(titles(card), ["견적서 초안 정리", "단가표 최신화"]);
    assert!(
        of(&entries, "desk", "text").iter().all(|e| e["event"]["text"].as_str() == Some("")),
        "the card speaks for itself"
    );
    // A card is an unsolicited `now` message: a toast while he is at the PC.
    let toast = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(event) = notable.recv().await
                && event.kind == "proactive"
            {
                return event;
            }
        }
    })
    .await
    .expect("announced");
    assert_eq!(toast.text, "제안 2건 · 견적서 초안 정리 외 1건");

    // The hour is decided once: a later pass the same morning does not wake the desk again.
    fixture.tick("2026-11-26T09:30:00+09:00").await;
    assert_eq!(fixture.requests().len(), 2);
    let view = fixture.initiative().await;
    assert!(view["spent_usd"].as_f64().expect("spent") > 0.0, "{view}");
    assert_eq!(view["goals"][0]["text"], "견적서 마감");
}

#[tokio::test]
async fn each_answer_on_the_card_does_what_it_says_and_the_next_review_hears_it() {
    let fixture = Fixture::new().await;
    fixture.present();
    fixture.goal("견적서 마감");
    fixture.desk(vec![
        propose(json!([
            item("견적서 초안 정리", "견적서"),
            item("단가표 최신화", "단가표"),
            item("거래처 메일함 정리", "메일 정리"),
        ])),
        silent(),
    ]);
    fixture.tick("2026-11-26T09:01:00+09:00").await;
    fixture.until("the card", |e| !of(e, "desk", "suggestions").is_empty()).await;

    // 하기: the desk does it now, on his word.
    fixture.desk(vec![done("견적서 초안을 정리할게요.")]);
    assert_eq!(fixture.answer(1, "do").await, StatusCode::NO_CONTENT);
    fixture.desk_idle().await;
    let accepted = fixture.requests().last().cloned().expect("request");
    assert!(accepted.contains("pressed 하기 on proposal S-1"), "{accepted}");
    assert!(accepted.contains("견적서 초안 정리: 작업 폴더의 견적서 초안을 열어 정리"));
    // 나중에: kept for the next review; an item is answered once.
    assert_eq!(fixture.answer(2, "later").await, StatusCode::NO_CONTENT);
    assert_eq!(fixture.answer(2, "do").await, StatusCode::CONFLICT);
    // 그만: a stop, and his word in the profile's quiet section with its history.
    assert_eq!(fixture.answer(3, "stop").await, StatusCode::NO_CONTENT);
    assert_eq!(fixture.answer(99, "stop").await, StatusCode::NOT_FOUND);
    assert_eq!(fixture.answer(3, "maybe").await, StatusCode::BAD_REQUEST);
    let entries = fixture.entries().await;
    let answers: Vec<(u64, String)> = of(&entries, "owner", "suggestion_answered")
        .iter()
        .map(|e| {
            (
                e["event"]["id"].as_u64().unwrap_or(0),
                e["event"]["answer"].as_str().unwrap_or("").to_owned(),
            )
        })
        .collect();
    assert_eq!(answers, [(1, "do".to_owned()), (2, "later".to_owned()), (3, "stop".to_owned())]);
    let kept = &of(&entries, "host", "remembered")[0];
    assert_eq!(kept["event"]["text"], "제안 그만: 거래처 메일함 정리");
    assert_eq!(kept["event"]["section"], "quiet");
    assert_eq!(kept["event"]["source"], "owner");
    let (_, history) = api(
        &fixture.app,
        "GET",
        &format!("/api/memory/lines/{}/history", kept["event"]["id"].as_str().expect("id")),
        None,
    )
    .await;
    assert!(!history.as_array().expect("history").is_empty(), "{history}");

    // The next morning's review hears what he put off and what he stopped. It offers the put-off
    // step once more; the stopped topic is dropped however it is worded.
    fixture.desk(vec![
        propose(json!([item("단가표 최신화", "단가표"), item("메일함 다시 정리", "메일 정리"),])),
        silent(),
    ]);
    let before = fixture.requests().len();
    fixture.tick("2026-11-27T09:01:00+09:00").await;
    let requests = fixture.requests();
    let review = &requests[before];
    assert!(review.contains("He said 나중에 (later) to these"), "{review}");
    assert!(review.contains("\\\"단가표 최신화\\\""), "{review}");
    assert!(review.contains("He said 그만 (stop) to these"), "{review}");
    assert!(review.contains("topic \\\"메일 정리\\\""), "{review}");
    let result = &requests[before + 1];
    assert!(result.contains("Dropped: \\\"메일함 다시 정리\\\" (he said 그만"), "{result}");
    let entries =
        fixture.until("the second card", |e| of(e, "desk", "suggestions").len() == 2).await;
    let second = &of(&entries, "desk", "suggestions")[1];
    assert_eq!(titles(second), ["단가표 최신화"]);
    assert_eq!(second["event"]["items"][0]["again"], true);

    // Put off again, it is not offered a third time.
    let again = second["event"]["items"][0]["id"].as_u64().expect("id");
    assert_eq!(fixture.answer(again, "later").await, StatusCode::NO_CONTENT);
    fixture.desk(vec![propose(json!([item("단가표 최신화", "단가표")])), silent()]);
    let before = fixture.requests().len();
    fixture.tick("2026-11-28T09:01:00+09:00").await;
    let requests = fixture.requests();
    assert!(
        requests[before + 1].contains("Nothing shown: every item was dropped"),
        "{}",
        requests[before + 1]
    );
    assert_eq!(of(&fixture.entries().await, "desk", "suggestions").len(), 2, "no third card");
}

#[tokio::test]
async fn a_review_is_skipped_in_quiet_hours_and_once_the_days_spend_reaches_the_cap() {
    let fixture = Fixture::new().await;
    fixture.present();
    fixture.goal("견적서 마감");
    fixture.tasks().activity().set_settings(NotificationsConfig {
        quiet_hours: "08:00-10:00".to_owned(),
        ..NotificationsConfig::default()
    });
    fixture.tick("2026-11-26T09:01:00+09:00").await;
    assert!(fixture.requests().is_empty(), "no model call in quiet hours");
    let view = fixture.initiative().await;
    assert_eq!(view["skipped"][0]["reason"], "quiet", "{view}");
    assert_eq!(view["skipped"][0]["slot"], "2026-11-26 09:00");

    // A cap below what one review costs: the first runs, the next hour that day is skipped.
    fixture.tasks().activity().set_settings(NotificationsConfig::default());
    fixture.tasks().set_initiative(InitiativeConfig {
        enabled: true,
        review_times: vec!["09:00".to_owned(), "14:00".to_owned()],
        daily_usd: 0.000_001,
    });
    fixture.desk(vec![propose(json!([item("견적서 초안 정리", "견적서")])), silent()]);
    fixture.tick("2026-11-27T09:01:00+09:00").await;
    assert_eq!(fixture.requests().len(), 2, "the first review runs");
    fixture.tick("2026-11-27T14:01:00+09:00").await;
    assert_eq!(fixture.requests().len(), 2, "the cap holds the second back");
    let view = fixture.initiative().await;
    assert_eq!(view["skipped"][0]["reason"], "cap", "{view}");
    assert_eq!(view["skipped"][0]["slot"], "2026-11-27 14:00");

    // Turned off, nothing runs at all.
    fixture
        .tasks()
        .set_initiative(InitiativeConfig { enabled: false, ..InitiativeConfig::default() });
    fixture.tick("2026-11-28T09:01:00+09:00").await;
    assert_eq!(fixture.requests().len(), 2);
}

#[tokio::test]
async fn away_the_review_waits_for_his_return_and_his_first_return_brings_the_days_plan() {
    let fixture = Fixture::new().await;
    fixture.goal("견적서 마감");
    // Away: no input for ten minutes and the window not focused.
    fixture.tasks().set_idle_probe(Arc::new(|| Some(Duration::from_secs(600))));
    presence(&fixture, "2026-11-26");
    fixture.tick("2026-11-26T09:01:00+09:00").await;
    assert!(fixture.requests().is_empty(), "held while he is away");
    fixture.desk(vec![propose(json!([item("견적서 초안 정리", "견적서")])), silent()]);
    // He is back.
    fixture.present();
    fixture.tasks().presence_at(at("2026-11-26T10:30:00+09:00").fixed_offset()).await;
    fixture.desk_idle().await;
    let requests = fixture.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].contains("Plan review, set for 2026-11-26 09:00."), "{}", requests[0]);

    // The next day, his first return brings the day's plan, with the same card.
    presence(&fixture, "2026-11-26");
    fixture.desk(vec![
        propose(json!([item("단가표 최신화", "단가표"), item("견적서 발송 준비", "발송")])),
        silent(),
    ]);
    fixture.tasks().presence_at(at("2026-11-27T08:40:00+09:00").fixed_offset()).await;
    fixture.desk_idle().await;
    let requests = fixture.requests();
    assert_eq!(requests.len(), 4);
    assert!(
        requests[2].contains("The day's plan: the owner is at the PC for the first time today")
    );
    let entries = fixture.until("the plan", |e| of(e, "desk", "suggestions").len() == 2).await;
    let plan = &of(&entries, "desk", "suggestions")[1];
    assert_eq!(plan["event"]["kind"], "today");
    // Within three hours of the plan, the 09:00 hour does not wake the desk again.
    fixture.tick("2026-11-27T09:01:00+09:00").await;
    assert_eq!(fixture.requests().len(), 4);
}

#[tokio::test]
async fn a_goal_the_desk_keeps_is_drawn_with_a_way_to_take_it_back() {
    let fixture = Fixture::new().await;
    fixture.desk(vec![
        MockReply::Stream(message_stream(
            vec![json!({"type": "tool_use", "id": "toolu_goal", "name": "goal",
                        "input": {"action": "add", "text": "견적서 마감", "horizon": "week"}})],
            "tool_use",
        )),
        done("이번 주 목표로 잡았어요."),
        done("네."),
    ]);
    let (status, _) = api(
        &fixture.app,
        "POST",
        "/api/thread/messages",
        Some(json!({"text": "이번 주에 견적서 끝내야 해"})),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let entries = fixture.until("the goal", |e| !of(e, "desk", "goal").is_empty()).await;
    let added = &of(&entries, "desk", "goal")[0];
    assert_eq!(added["event"]["action"], "added");
    assert_eq!(added["event"]["text"], "견적서 마감");
    assert_eq!(added["event"]["until"], "2026-11-29");
    fixture.desk_idle().await;
    // Every request after it carries the goal in the now-block.
    let requests = fixture.requests();
    assert!(requests[1].contains("Goal G-1 (this week, until 2026-11-29)"), "{}", requests[1]);

    let (status, closed) =
        api(&fixture.app, "POST", "/api/goals/1/close", Some(json!({"outcome": "cancelled"})))
            .await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    let entries = fixture.until("taken back", |e| !of(e, "owner", "goal").is_empty()).await;
    assert_eq!(of(&entries, "owner", "goal")[0]["event"]["action"], "cancelled");
    assert!(fixture.initiative().await["goals"].as_array().expect("goals").is_empty());
    let (status, _) =
        api(&fixture.app, "POST", "/api/goals/1/close", Some(json!({"outcome": "done"}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "closed once");
    let history = fs::read_to_string(fixture.data().join("proactive-history").join("goals.jsonl"))
        .expect("history");
    let actions: Vec<String> = history
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .map(|entry| {
            format!(
                "{} {}",
                entry["origin"].as_str().unwrap_or(""),
                entry["action"].as_str().unwrap_or("")
            )
        })
        .collect();
    assert_eq!(actions, ["claude add", "user cancelled"]);
}

#[tokio::test]
async fn a_data_directory_from_before_loads_without_the_new_files() {
    let fixture = Fixture::new().await;
    let view = fixture.initiative().await;
    assert_eq!(view["goals"], json!([]));
    assert_eq!(view["spent_usd"], 0.0);
    assert_eq!(fixture.answer(1, "do").await, StatusCode::NOT_FOUND);

    // Files with only the fields of their first shape still load and answer.
    let fixture = Fixture::seeded(|data| {
        fs::write(
            data.join("suggestions.json"),
            json!({"items": [{"id": 1, "batch": 1, "kind": "review", "title": "견적서 초안 정리",
                              "why": "", "action": "정리", "state": "open",
                              "at": "2026-11-25T14:00:00+09:00"}]})
            .to_string(),
        )
        .expect("old file");
        fs::write(
            data.join("goals.json"),
            json!({"items": [{"id": 1, "text": "견적서 마감", "horizon": "week", "state": "active",
                              "created_at": "2026-11-25T09:00:00+09:00",
                              "updated_at": "2026-11-25T09:00:00+09:00"}]})
            .to_string(),
        )
        .expect("old file");
        fs::write(data.join("initiative.json"), "{}").expect("old ledger");
    })
    .await;
    let view = fixture.initiative().await;
    assert_eq!(view["goals"][0]["text"], "견적서 마감", "{view}");
    assert_eq!(view["goals"][0]["until"], Value::Null);
    assert_eq!(fixture.answer(1, "later").await, StatusCode::NO_CONTENT);
}
