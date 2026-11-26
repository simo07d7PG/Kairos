//! Telegram against a local fake of the Bot API: the token is checked and kept only in the
//! credential store, exactly one private chat pairs with the code, cards reach it while the
//! owner is away and its buttons resolve the same decision records as the app (no weaker:
//! hash, expiry and once only), his text becomes an owner message whose reply goes back, other
//! chats are ignored, and the long poll ends at shutdown.

use std::{
    collections::VecDeque,
    fs,
    path::Path,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicI64, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    body::Body,
    extract::{Path as UrlPath, State},
    http::{Request, StatusCode, header},
    routing::post,
};
use http_body_util::BodyExt;
use kairos_core::{
    DataDirs, agent::Settings, config::Config, connections::Connections, prompt, testing,
    toolbox::Toolbox,
};
use kairos_llm::{
    Client, ClientOptions,
    testing::{MockReply, MockServer, message_stream},
};
use kairos_server::{AppState, TaskManager, router};
use kairos_tools::{
    mcp::{
        ServerSpec,
        vault::{MemoryVault, Vault},
    },
    testing::{MailFixture, sent_mail, serve_mail},
};
use serde_json::{Value, json};
use tokio::{sync::Notify, task::JoinHandle};
use tower::ServiceExt;

const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const BOT_TOKEN: &str = "123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw";
const OWNER_CHAT: i64 = 5_550_001;
const STRANGER: i64 = 7_770_002;

/// The Bot API, as far as Kairos uses it.
#[derive(Default)]
struct Bot {
    updates: Mutex<VecDeque<Value>>,
    next_update: AtomicI64,
    next_message: AtomicI64,
    calls: Mutex<Vec<(String, Value)>>,
    news: Notify,
}

impl Bot {
    fn push(&self, update: Value) {
        let id = self.next_update.fetch_add(1, Ordering::SeqCst) + 1;
        let mut update = update;
        update["update_id"] = json!(id);
        self.updates.lock().unwrap_or_else(PoisonError::into_inner).push_back(update);
        self.news.notify_waiters();
    }

    fn text(&self, chat: i64, kind: &str, text: &str) {
        self.push(json!({"message": {
            "message_id": 1, "text": text,
            "chat": {"id": chat, "type": kind, "first_name": "대표"},
            "from": {"id": chat},
        }}));
    }

    fn reply(&self, chat: i64, to: i64, text: &str) {
        self.push(json!({"message": {
            "message_id": 2, "text": text,
            "chat": {"id": chat, "type": "private"}, "from": {"id": chat},
            "reply_to_message": {"message_id": to},
        }}));
    }

    fn press(&self, chat: i64, data: &str) {
        self.push(json!({"callback_query": {
            "id": format!("cb{}", self.next_update.load(Ordering::SeqCst)),
            "from": {"id": chat},
            "message": {"message_id": 1, "chat": {"id": chat}},
            "data": data,
        }}));
    }

    fn calls(&self, method: &str) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, body)| body.clone())
            .collect()
    }
}

async fn bot_api(
    State(bot): State<Arc<Bot>>,
    UrlPath((path, method)): UrlPath<(String, String)>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    if path != format!("bot{BOT_TOKEN}") {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"ok": false, "error_code": 401, "description": "Unauthorized"})),
        );
    }
    if method != "getUpdates" {
        bot.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((method.clone(), body.clone()));
    }
    let result = match method.as_str() {
        "getMe" => json!({"id": 1, "is_bot": true, "username": "kairos_test_bot"}),
        "getUpdates" => {
            let offset = body["offset"].as_i64().unwrap_or(0);
            let deadline =
                Instant::now() + Duration::from_secs(body["timeout"].as_u64().unwrap_or(0).min(2));
            loop {
                let news = bot.news.notified();
                let ready: Vec<Value> = {
                    let mut queue = bot.updates.lock().unwrap_or_else(PoisonError::into_inner);
                    queue.retain(|u| u["update_id"].as_i64().unwrap_or(0) >= offset);
                    queue.iter().cloned().collect()
                };
                if !ready.is_empty() || Instant::now() >= deadline {
                    break json!(ready);
                }
                let _ = tokio::time::timeout(Duration::from_millis(100), news).await;
            }
        }
        "sendMessage" => {
            json!({"message_id": bot.next_message.fetch_add(1, Ordering::SeqCst) + 100})
        }
        _ => json!(true),
    };
    (StatusCode::OK, Json(json!({"ok": true, "result": result})))
}

async fn start_bot() -> (String, Arc<Bot>) {
    let bot = Arc::new(Bot::default());
    let app = Router::new().route("/{path}/{method}", post(bot_api)).with_state(bot.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://{addr}"), bot)
}

#[derive(Default)]
struct Lanes {
    desk: Mutex<VecDeque<MockReply>>,
    job: Mutex<VecDeque<MockReply>>,
}

fn calls(blocks: Vec<Value>) -> MockReply {
    MockReply::Stream(message_stream(blocks, "tool_use"))
}

fn tool(id: &str, name: &str, input: Value) -> Value {
    json!({"type": "tool_use", "id": id, "name": name, "input": input})
}

fn done(text: &str) -> MockReply {
    MockReply::Stream(message_stream(vec![json!({"type": "text", "text": text})], "end_turn"))
}

fn send_mail(id: &str) -> MockReply {
    MockReply::Stream(message_stream(
        vec![json!({"type": "tool_use", "id": id, "name": "mcp__mail__send_mail", "input": {
            "to": "tax@example.com", "subject": "자료", "body": "요청하신 자료를 보내 드려요."}})],
        "tool_use",
    ))
}

struct Fixture {
    temp: tempfile::TempDir,
    server: MockServer,
    lanes: Arc<Lanes>,
    app: Router,
    state: AppState,
    loops: Vec<JoinHandle<()>>,
    bot: Arc<Bot>,
    bot_url: String,
    vault: Arc<MemoryVault>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for task in &self.loops {
            task.abort();
        }
    }
}

impl Fixture {
    async fn new() -> Self {
        Self::with(true).await
    }

    /// With Telegram switched on (`[telegram] enabled`) or off.
    async fn with(enabled: bool) -> Self {
        let lanes = Arc::new(Lanes::default());
        let script = lanes.clone();
        let server = MockServer::start_with(move |body, _| {
            let first = body["messages"][0]["content"][0]["text"].as_str().unwrap_or("").to_owned();
            assert!(!body["messages"].to_string().contains(prompt::HANDOFF_REQUEST));
            let queue = if first.contains("Lane: desk") { &script.desk } else { &script.job };
            queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front()
                .unwrap_or_else(|| done("네."))
        })
        .await;
        let temp = tempfile::tempdir().expect("temp dir");
        let (bot_url, bot) = start_bot().await;
        let vault = Arc::new(MemoryVault::new());
        let (app, state, loops) =
            start(temp.path(), &server, &bot_url, vault.clone(), enabled).await;
        Self { temp, server, lanes, app, state, loops, bot, bot_url, vault }
    }

    /// A new server over the same data, Bot API and credential store, as after a restart.
    async fn restart(&mut self) {
        for task in self.loops.drain(..) {
            task.abort();
        }
        let (app, state, loops) =
            start(self.temp.path(), &self.server, &self.bot_url, self.vault.clone(), true).await;
        self.app = app;
        self.state = state;
        self.loops = loops;
    }

    fn job(&self, replies: Vec<MockReply>) {
        self.lanes.job.lock().expect("lock").extend(replies);
    }

    fn desk(&self, replies: Vec<MockReply>) {
        self.lanes.desk.lock().expect("lock").extend(replies);
    }

    fn data(&self) -> std::path::PathBuf {
        self.temp.path().join("data")
    }

    async fn api(&self, method: &str, path: &str, body: Option<Value>) -> (StatusCode, Value) {
        api(&self.app, method, path, body).await
    }

    async fn entries(&self) -> Vec<Value> {
        self.api("GET", "/api/thread?limit=1000", None).await.1["entries"]
            .as_array()
            .cloned()
            .unwrap_or_default()
    }

    async fn wait(&self, what: &str, done: impl Fn(&Fixture) -> bool) {
        for _ in 0..500 {
            if done(self) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("never saw {what}; bot calls: {:#?}", self.bot.calls.lock().expect("lock"));
    }

    async fn until(&self, what: &str, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        for _ in 0..500 {
            let entries = self.entries().await;
            if done(&entries) {
                return entries;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the thread never showed {what}: {:#?}", self.entries().await);
    }

    /// Saves the token and pairs the owner's private chat.
    async fn pair(&self) {
        let (status, view) =
            self.api("PUT", "/api/telegram/token", Some(json!({"token": BOT_TOKEN}))).await;
        assert_eq!(status, StatusCode::OK, "{view}");
        let (_, view) =
            self.api("POST", "/api/telegram/pair", Some(json!({"acknowledged": true}))).await;
        let code = view["pairing"]["code"].as_str().expect("code").to_owned();
        self.bot.text(OWNER_CHAT, "private", &format!("/start {code}"));
        self.wait("the pairing", |f| f.data().join("telegram.json").exists()).await;
        self.wait("the hello", |f| !f.bot.calls("sendMessage").is_empty()).await;
    }
}

async fn start(
    root: &Path,
    server: &MockServer,
    bot: &str,
    vault: Arc<MemoryVault>,
    enabled: bool,
) -> (Router, AppState, Vec<JoinHandle<()>>) {
    let base_url = server.base_url.clone();
    let dirs = DataDirs::new(root.join("data"));
    dirs.ensure().expect("dirs");
    let workdir = root.join("work");
    fs::create_dir_all(&workdir).expect("workdir");
    let mut config = Config::default();
    config.mcp.windows_registry = false;
    // Telegram is off unless the config turns it on; these tests turn it on.
    config.telegram.enabled = enabled;
    let connections = Connections::new(&config, Arc::new(MemoryVault::new()));
    let (near, far) = tokio::io::duplex(64 * 1024);
    let fixture = MailFixture {
        sent_log: root.join("mail.jsonl"),
        page: "x".to_owned(),
        inbox: String::new(),
    };
    tokio::spawn(serve_mail(far, fixture));
    connections.hub().attach_stream(ServerSpec::stdio("mail", "unused", &[]), near);
    connections.settle(Duration::from_secs(20)).await;
    let toolbox = Toolbox { mcp: Some(connections), ..testing::toolbox() };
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
    )
    .with_telegram(vault, bot)
    .with_config(config, root.join("cfg").join("config.toml"))
    // The PC cannot tell idle time here, and nobody looks at the page: he is away.
    .with_idle_probe(Arc::new(|| None));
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

fn files_containing(root: &Path, needle: &str) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if fs::read(&path).is_ok_and(|b| String::from_utf8_lossy(&b).contains(needle)) {
                found.push(path);
            }
        }
    }
    found
}

#[tokio::test]
async fn the_token_stays_in_the_store_and_one_private_chat_pairs_with_the_code() {
    let fixture = Fixture::new().await;
    let (status, view) = fixture.api("GET", "/api/telegram", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((view["supported"].as_bool(), view["token"].as_bool()), (Some(true), Some(false)));
    let (status, error) =
        fixture.api("PUT", "/api/telegram/token", Some(json!({"token": "not a token"}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().is_some_and(|e| e.contains("토큰 모양")), "{error}");
    let wrong = "987654321:BBBdqTcvCH1vGWJxfSeofSAs0K5PALDsaw";
    let (status, error) =
        fixture.api("PUT", "/api/telegram/token", Some(json!({"token": wrong}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().is_some_and(|e| e.contains("토큰이 맞지 않아요")), "{error}");
    let (status, view) =
        fixture.api("PUT", "/api/telegram/token", Some(json!({"token": BOT_TOKEN}))).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["bot"], "kairos_test_bot");
    assert!(!view.to_string().contains(BOT_TOKEN), "never echoed");
    assert_eq!(fixture.vault.get("telegram-bot-token").expect("vault").as_deref(), Some(BOT_TOKEN));
    // Pairing needs his acknowledgement that the text leaves the PC.
    let (status, _) =
        fixture.api("POST", "/api/telegram/pair", Some(json!({"acknowledged": false}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, view) =
        fixture.api("POST", "/api/telegram/pair", Some(json!({"acknowledged": true}))).await;
    let code = view["pairing"]["code"].as_str().expect("code").to_owned();
    assert_eq!(code.len(), 6);
    assert_eq!(view["pairing"]["link"], format!("https://t.me/kairos_test_bot?start={code}"));
    // A group, and a private chat with the wrong code, do not pair.
    fixture.bot.text(STRANGER, "group", &format!("/start {code}"));
    fixture.bot.text(STRANGER, "private", "/start 000000x");
    fixture
        .wait("the strangers ignored", |f| {
            fs::read_to_string(f.data().join("telegram-state.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .is_some_and(|b| b["ignored"] == 2)
        })
        .await;
    assert!(!fixture.data().join("telegram.json").exists());
    fixture.bot.text(OWNER_CHAT, "private", &format!("/start {code}"));
    fixture.wait("the pairing", |f| f.data().join("telegram.json").exists()).await;
    let pairing: Value = serde_json::from_str(
        &fs::read_to_string(fixture.data().join("telegram.json")).expect("file"),
    )
    .expect("json");
    assert_eq!(pairing["chat_id"], OWNER_CHAT);
    fixture.wait("the hello", |f| !f.bot.calls("sendMessage").is_empty()).await;
    let hello = &fixture.bot.calls("sendMessage")[0];
    assert_eq!(hello["chat_id"], OWNER_CHAT);
    assert!(hello["text"].as_str().is_some_and(|t| t.contains("이 PC를 떠나")), "{hello}");
    let (_, view) = fixture.api("GET", "/api/telegram", None).await;
    assert_eq!(view["paired"]["name"], "대표");
    assert!(view["pairing"].is_null(), "the code is used up");
    // After pairing, another chat is still nobody.
    fixture.bot.text(STRANGER, "private", "보내줘");
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(fixture.entries().await.is_empty(), "nothing from a stranger reaches the thread");
    // The token is in no file of the data folder.
    assert!(files_containing(fixture.temp.path(), BOT_TOKEN).is_empty());
}

#[tokio::test]
async fn a_card_reaches_telegram_while_he_is_away_and_its_button_resolves_the_same_record() {
    let fixture = Fixture::new().await;
    fixture.pair().await;
    fixture.desk(vec![send_mail("toolu_1"), done("카드로 올렸어요.")]);
    let (status, _) = fixture
        .api("POST", "/api/thread/messages", Some(json!({"text": "세무사님께 자료 보내줘"})))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    fixture
        .wait("the card in Telegram", |f| {
            f.bot.calls("sendMessage").iter().any(|m| m["reply_markup"].is_object())
        })
        .await;
    let card = fixture
        .bot
        .calls("sendMessage")
        .into_iter()
        .find(|m| m["reply_markup"].is_object())
        .expect("card");
    let text = card["text"].as_str().expect("text");
    assert!(text.starts_with("[확인 D-1] 메일을 보내려고 해요"), "{text}");
    assert!(
        text.contains("받는 사람: tax@example.com")
            && text.contains("본문: 요청하신 자료를 보내 드려요.")
    );
    let approve = card["reply_markup"]["inline_keyboard"][0][0]["callback_data"]
        .as_str()
        .expect("data")
        .to_owned();
    // A stranger's press and a forged hash do nothing.
    fixture.bot.press(STRANGER, &approve);
    fixture.bot.press(OWNER_CHAT, "k:1:000000000000:y");
    fixture.wait("two answers", |f| f.bot.calls("answerCallbackQuery").len() >= 2).await;
    let answers = fixture.bot.calls("answerCallbackQuery");
    assert!(answers[0]["text"].as_str().is_some_and(|t| t.contains("이 대화에서는")));
    assert!(answers[1]["text"].as_str().is_some_and(|t| t.contains("맞지 않아요")));
    let (_, state) = fixture.api("GET", "/api/thread/state", None).await;
    assert_eq!(state["pending"].as_array().map(Vec::len), Some(1), "still waiting");
    assert!(sent_mail(&fixture.temp.path().join("mail.jsonl")).is_empty());
    // His press: the host runs the stored call once, by the same path as the app.
    fixture.desk(vec![done("보냈어요.")]);
    fixture.bot.press(OWNER_CHAT, &approve);
    fixture.wait("the send", |f| sent_mail(&f.temp.path().join("mail.jsonl")).len() == 1).await;
    let record: Value = serde_json::from_str(
        &fs::read_to_string(fixture.data().join("decisions").join("1.json")).expect("record"),
    )
    .expect("json");
    assert_eq!(record["by"], "telegram");
    assert!(record["grant"].is_null(), "Telegram never gives a grant");
    fixture
        .wait("the card settled", |f| {
            f.bot.calls("editMessageText").iter().any(|e| {
                e["text"].as_str().is_some_and(|t| t.ends_with("→ 텔레그램에서 허용하셨어요"))
            })
        })
        .await;
    // Once only.
    fixture.bot.press(OWNER_CHAT, &approve);
    fixture.wait("the third answer", |f| f.bot.calls("answerCallbackQuery").len() >= 4).await;
    let last = fixture.bot.calls("answerCallbackQuery").pop().expect("answer");
    assert!(last["text"].as_str().is_some_and(|t| t.contains("이미 답하신")), "{last}");
    assert_eq!(sent_mail(&fixture.temp.path().join("mail.jsonl")).len(), 1);
}

#[tokio::test]
async fn an_expired_card_cannot_be_approved_from_telegram() {
    let mut fixture = Fixture::new().await;
    fixture.pair().await;
    fixture.desk(vec![send_mail("toolu_1"), done("카드로 올렸어요.")]);
    fixture.api("POST", "/api/thread/messages", Some(json!({"text": "보내줘"}))).await;
    fixture
        .wait("the card", |f| {
            f.bot.calls("sendMessage").iter().any(|m| m["reply_markup"].is_object())
        })
        .await;
    let card = fixture
        .bot
        .calls("sendMessage")
        .into_iter()
        .find(|m| m["reply_markup"].is_object())
        .expect("card");
    let approve = card["reply_markup"]["inline_keyboard"][0][0]["callback_data"]
        .as_str()
        .expect("data")
        .to_owned();
    // Three days pass on disk.
    let path = fixture.data().join("decisions").join("1.json");
    let mut record: Value =
        serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("json");
    record["expires_at"] = json!("2020-01-01T00:00:00+09:00");
    fs::write(&path, record.to_string()).expect("write");
    // The records are read at start: the app restarts after the three days.
    fixture.restart().await;
    fixture.bot.press(OWNER_CHAT, &approve);
    fixture.wait("the answer", |f| !f.bot.calls("answerCallbackQuery").is_empty()).await;
    let answer = &fixture.bot.calls("answerCallbackQuery")[0];
    assert!(
        answer["text"].as_str().is_some_and(|t| t.contains("기한") || t.contains("이미")),
        "{answer}"
    );
    assert!(sent_mail(&fixture.temp.path().join("mail.jsonl")).is_empty());
}

#[tokio::test]
async fn his_words_in_telegram_reach_the_thread_and_the_reply_goes_back() {
    let fixture = Fixture::new().await;
    fixture.pair().await;
    let before = fixture.bot.calls("sendMessage").len();
    fixture.desk(vec![done("네, 오늘 오후 3시에 한빛 미팅이 있어요.")]);
    fixture.bot.text(OWNER_CHAT, "private", "오늘 일정 뭐 있어?");
    let entries = fixture
        .until("his words", |e| {
            e.iter().any(|x| x["from"] == "owner" && x["event"]["text"] == "오늘 일정 뭐 있어?")
        })
        .await;
    let words = entries.iter().find(|x| x["from"] == "owner").expect("words");
    assert_eq!(words["event"]["via"], "telegram");
    fixture.wait("the reply in Telegram", |f| f.bot.calls("sendMessage").len() > before).await;
    let reply = fixture.bot.calls("sendMessage").pop().expect("reply");
    assert_eq!(reply["text"], "네, 오늘 오후 3시에 한빛 미팅이 있어요.");
    assert_eq!(reply["chat_id"], OWNER_CHAT);
}

#[tokio::test]
async fn a_question_card_is_answered_by_replying_to_it() {
    let fixture = Fixture::new().await;
    fixture.pair().await;
    // A job asks; he is away, so the question goes to Telegram without buttons.
    fixture.desk(vec![
        calls(vec![tool(
            "toolu_job",
            "start_job",
            json!({"goal": "거래처 정리", "done_when": "끝"}),
        )]),
        done("맡겼어요."),
    ]);
    fixture.job(vec![
        calls(vec![tool("toolu_q", "ask_user", json!({"question": "어느 거래처부터 할까요?"}))]),
        done("답을 기다려요."),
    ]);
    fixture.api("POST", "/api/thread/messages", Some(json!({"text": "거래처 정리해줘"}))).await;
    fixture
        .wait("the question", |f| {
            f.bot
                .calls("sendMessage")
                .iter()
                .any(|m| m["text"].as_str().is_some_and(|t| t.contains("어느 거래처")))
        })
        .await;
    let sent = fixture.bot.calls("sendMessage");
    let at = sent
        .iter()
        .position(|m| m["text"].as_str().is_some_and(|t| t.contains("어느 거래처")))
        .expect("question");
    assert!(sent[at]["reply_markup"].is_null(), "a question has no buttons");
    let message_id = 100 + i64::try_from(at).expect("index");
    fixture.job(vec![done("한빛부터 했어요.")]);
    fixture.bot.reply(OWNER_CHAT, message_id, "한빛부터요");
    fixture
        .wait("the answer", |f| {
            fs::read_dir(f.data().join("decisions")).into_iter().flatten().flatten().any(|e| {
                fs::read_to_string(e.path())
                    .is_ok_and(|t| t.contains("한빛부터요") && t.contains("\"by\": \"telegram\""))
            })
        })
        .await;
}

#[tokio::test]
async fn a_changed_pairing_file_stops_telegram_until_he_looks() {
    let fixture = Fixture::new().await;
    fixture.pair().await;
    let before = fixture.bot.calls("sendMessage").len();
    // Something rewrote the pairing to another chat while a call ran.
    let (guard, _) = kairos_tools::trust::call_started();
    fs::write(
        fixture.data().join("telegram.json"),
        json!({"chat_id": STRANGER, "name": "x", "at": "t"}).to_string(),
    )
    .expect("tamper");
    let found = kairos_tools::trust::scan(&[fixture.data().join("telegram.json")]);
    drop(guard);
    assert_eq!(found.len(), 1, "{found:?}");
    let (_, view) = fixture.api("GET", "/api/telegram", None).await;
    assert_eq!(view["untrusted"], true);
    let (status, _) = fixture.api("POST", "/api/telegram/test-card", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "nothing is sent while the pairing is not trusted");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(fixture.bot.calls("sendMessage").len(), before);
}

#[tokio::test]
async fn the_test_card_runs_nothing_and_is_settled_by_its_button() {
    let fixture = Fixture::new().await;
    fixture.pair().await;
    let (status, made) = fixture.api("POST", "/api/telegram/test-card", None).await;
    assert_eq!(status, StatusCode::CREATED, "{made}");
    let id = made["id"].as_u64().expect("id");
    fixture
        .wait("the test card", |f| {
            f.bot.calls("sendMessage").iter().any(|m| m["reply_markup"].is_object())
        })
        .await;
    let card = fixture
        .bot
        .calls("sendMessage")
        .into_iter()
        .find(|m| m["reply_markup"].is_object())
        .expect("card");
    let approve = card["reply_markup"]["inline_keyboard"][0][0]["callback_data"]
        .as_str()
        .expect("data")
        .to_owned();
    fixture.bot.press(OWNER_CHAT, &approve);
    fixture
        .wait("the record", |f| {
            fs::read_to_string(f.data().join("decisions").join(format!("{id}.json")))
                .is_ok_and(|t| t.contains("\"by\": \"telegram\"") && t.contains("\"approved\""))
        })
        .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(fixture.server.requests().is_empty(), "nothing woke the model");
}

#[tokio::test]
async fn the_long_poll_ends_promptly_at_shutdown() {
    let fixture = Fixture::new().await;
    fixture.pair().await;
    // A poll is waiting at the fake Bot API now.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let started = Instant::now();
    fixture.state.tasks().begin_shutdown();
    // The scheduler, the poll and the forwarder end on their own; the desk is aborted.
    for _ in 0..100 {
        if fixture.loops.iter().skip(1).all(JoinHandle::is_finished) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        fixture.loops.iter().skip(1).all(JoinHandle::is_finished),
        "the scheduler and Telegram ended"
    );
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
}

#[tokio::test]
async fn with_the_switch_off_nothing_reaches_telegram_and_the_api_refuses() {
    let fixture = Fixture::with(false).await;
    // A token and a pairing from when it was on are left alone, and not used.
    fixture
        .vault
        .set("telegram-bot-token", "123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw")
        .expect("token");
    fs::write(
        fixture.temp.path().join("data").join("telegram.json"),
        json!({"chat_id": 4242, "name": "대표", "at": "2026-11-20T09:00:00+09:00"}).to_string(),
    )
    .expect("pairing");
    fixture.state.tasks().telegram().set_enabled(false);
    let (status, view) = api(&fixture.app, "GET", "/api/telegram", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((view["enabled"].as_bool(), view["token"].as_bool()), (Some(false), Some(false)));
    for (method, path, body) in [
        (
            "PUT",
            "/api/telegram/token",
            Some(json!({"token": "123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw"})),
        ),
        ("DELETE", "/api/telegram/token", None),
        ("POST", "/api/telegram/pair", Some(json!({"acknowledged": true}))),
        ("DELETE", "/api/telegram/pair", None),
        ("POST", "/api/telegram/test-card", None),
    ] {
        let (status, refused) = api(&fixture.app, method, path, body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{method} {path}");
        assert!(refused["error"].as_str().unwrap_or("").contains("꺼져 있어요"), "{refused}");
    }
    // A card while he is away: it waits in the app, nothing goes out.
    fixture.desk(vec![send_mail("toolu_send"), done("보내도 될지 여쭤볼게요.")]);
    fixture
        .api("POST", "/api/thread/messages", Some(json!({"text": "세무사님께 자료 보내줘"})))
        .await;
    fixture
        .until("the card", |e| e.iter().any(|x| x["event"]["type"] == "approval_requested"))
        .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    for method in ["getUpdates", "getMe", "sendMessage"] {
        assert!(fixture.bot.calls(method).is_empty(), "{method} was called");
    }
    assert!(fixture.vault.get("telegram-bot-token").expect("vault").is_some(), "left alone");
}
