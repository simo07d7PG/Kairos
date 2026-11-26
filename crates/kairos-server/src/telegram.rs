//! Telegram: reach for when the owner is away, and a second place to answer cards.
//!
//! The bot token lives only in the credential store; it is entered on the 연결 page and never
//! written to the config, a file or a log (request errors are logged without their address,
//! which carries it). Exactly one chat is paired: he sends the bot the code the 연결 page shows,
//! from his own private chat, within ten minutes. What goes out follows the message classes
//! (`reach.rs`): cards and `now` messages while he is away, and the replies to what he wrote
//! there. A card's buttons carry its number and the start of its call's SHA-256, and resolve
//! the same decision record the app does (expiry, hash and precondition checks; never a grant).
//! His text becomes an owner message in the one thread; a reply to a question card answers it.
//! Anything from another chat is ignored and logged. The pairing file is watched like a grant:
//! changed outside Kairos, Telegram stops until he looks at it under 보안.
//!
//! It is off unless the config turns it on (`[telegram] enabled = true`, the owner's choice).
//! Off, nothing here runs: no poll, no token is read or asked for, nothing is sent, the API
//! says it is off and refuses changes, and what would have gone out waits for his return.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use kairos_core::{agent::Effect, security::TELEGRAM_FILE};
use kairos_tools::{mcp::vault::Vault, trust};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::{
    AppState, Notable,
    decisions::{self, Ask, Record},
    error,
    events::TaskEvent,
    jobs::{TaskManager, checkpoint_sentence},
    thread::ThreadEntry,
};

/// The credential store's name for the bot token.
pub const TOKEN_KEY: &str = "telegram-bot-token";
/// The Bot API.
pub const DEFAULT_API: &str = "https://api.telegram.org";
const BOOK_FILE: &str = "telegram-state.json";
/// How long one long poll waits for news.
const POLL_SECS: u64 = 25;
/// How long a pairing code holds.
const PAIR_MINUTES: i64 = 10;
/// A card longer than this is not shown whole in one message, so it gets no buttons.
const MAX_CARD_CHARS: usize = 3800;
/// Most cards whose messages are remembered for settling.
const MAX_CARDS: usize = 50;
/// The owner of a test card, which nothing runs.
pub const TEST_OWNER: &str = "telegram-test";
/// The tool name of a test card.
pub const TEST_TOOL: &str = "telegram_test";

/// The paired chat (`telegram.json`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Pairing {
    chat_id: i64,
    /// His name as Telegram gives it.
    name: String,
    /// RFC 3339.
    at: String,
}

/// Bookkeeping (`telegram-state.json`): where the updates stand and the cards sent.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Book {
    #[serde(default)]
    offset: i64,
    #[serde(default)]
    cards: Vec<CardNote>,
    /// Messages from other chats ignored so far.
    #[serde(default)]
    ignored: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CardNote {
    decision: u64,
    message: i64,
    text: String,
}

#[derive(Debug, Default)]
struct Status {
    bot: Option<String>,
    error: Option<String>,
    polling: bool,
    /// The code he sends the bot to pair, and until when it holds.
    code: Option<(String, DateTime<Utc>)>,
}

pub struct Telegram {
    /// `[telegram] enabled`; off by default.
    enabled: AtomicBool,
    api: RwLock<String>,
    vault: RwLock<Arc<dyn Vault>>,
    http: reqwest::Client,
    pairing: PathBuf,
    book: PathBuf,
    status: Mutex<Status>,
    book_lock: Mutex<()>,
    /// The token or the pairing changed: the poll starts over.
    changed: Notify,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A token as BotFather gives it: digits, a colon, then letters, digits, `_` and `-`.
pub fn token_shape(token: &str) -> bool {
    let Some((id, secret)) = token.split_once(':') else { return false };
    !id.is_empty()
        && id.bytes().all(|b| b.is_ascii_digit())
        && secret.len() >= 30
        && secret.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A Bot API failure in Korean, for the 연결 page.
fn korean(error: &str) -> String {
    if error.contains("Unauthorized") || error.contains("Not Found") {
        "토큰이 맞지 않아요. BotFather가 준 토큰을 그대로 붙여 넣어 주세요.".to_owned()
    } else if error.contains("Conflict") {
        "다른 프로그램이 같은 봇을 쓰고 있어요. 그쪽을 끈 뒤 다시 해 주세요.".to_owned()
    } else if error.contains("chat not found") || error.contains("blocked") {
        "텔레그램 대화를 찾지 못했어요. 봇과의 대화를 지웠다면 다시 연결해 주세요.".to_owned()
    } else {
        "텔레그램에 연결하지 못했어요. 인터넷 연결을 확인해 주세요.".to_owned()
    }
}

impl Telegram {
    pub fn new(root: &std::path::Path) -> Self {
        Self {
            enabled: AtomicBool::new(false),
            api: RwLock::new(DEFAULT_API.to_owned()),
            vault: RwLock::new(Arc::new(kairos_tools::mcp::vault::NoVault)),
            http: reqwest::Client::new(),
            pairing: root.join(TELEGRAM_FILE),
            book: root.join(BOOK_FILE),
            status: Mutex::default(),
            book_lock: Mutex::new(()),
            changed: Notify::new(),
        }
    }

    /// Where the token is kept, and the Bot API's address (a local fake in tests).
    pub fn configure(&self, vault: Arc<dyn Vault>, api: &str) {
        *self.vault.write().unwrap_or_else(PoisonError::into_inner) = vault;
        *self.api.write().unwrap_or_else(PoisonError::into_inner) =
            api.trim_end_matches('/').to_owned();
        self.changed.notify_one();
    }

    /// Turns Telegram on or off (the config's `[telegram] enabled`).
    pub fn set_enabled(&self, on: bool) {
        if self.enabled.swap(on, Ordering::AcqRel) != on {
            tracing::info!(on, "telegram switched");
            self.changed.notify_one();
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    fn vault(&self) -> Arc<dyn Vault> {
        self.vault.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn token(&self) -> Option<String> {
        self.vault().get(TOKEN_KEY).ok().flatten().filter(|token| !token.is_empty())
    }

    /// Whether Telegram is on and a chat is paired: whether Kairos can reach him there.
    pub fn is_paired(&self) -> bool {
        self.enabled() && self.paired().is_some()
    }

    /// Whether a message can go out now.
    pub fn can_send(&self) -> bool {
        self.ready().is_some()
    }

    fn paired(&self) -> Option<Pairing> {
        std::fs::read_to_string(&self.pairing)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
    }

    /// The pairing file changed outside Kairos and he has not looked yet.
    fn untrusted(&self) -> bool {
        trust::is_untrusted(&self.pairing)
    }

    /// Ready to send: switched on, a token, a paired chat, and a pairing file Kairos trusts.
    fn ready(&self) -> Option<(String, i64)> {
        if !self.enabled() || self.untrusted() {
            return None;
        }
        Some((self.token()?, self.paired()?.chat_id))
    }

    fn book(&self) -> Book {
        let _held = lock(&self.book_lock);
        std::fs::read_to_string(&self.book)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn change_book<T>(&self, edit: impl FnOnce(&mut Book) -> T) -> T {
        let _held = lock(&self.book_lock);
        let mut book: Book = std::fs::read_to_string(&self.book)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let out = edit(&mut book);
        if let Err(error) = crate::store::write_atomic(&self.book, &book) {
            tracing::warn!(%error, "cannot save the Telegram bookkeeping");
        }
        out
    }

    /// One Bot API call. Errors never carry the address (the token is in it).
    async fn call(
        &self,
        token: &str,
        method: &str,
        body: Value,
        limit: Duration,
    ) -> Result<Value, String> {
        let api = self.api.read().unwrap_or_else(PoisonError::into_inner).clone();
        let response = self
            .http
            .post(format!("{api}/bot{token}/{method}"))
            .json(&body)
            .timeout(limit)
            .send()
            .await
            .map_err(|error| error.without_url().to_string())?;
        let status = response.status();
        let value: Value =
            response.json().await.map_err(|error| error.without_url().to_string())?;
        if value["ok"] == true {
            Ok(value["result"].clone())
        } else {
            Err(value["description"].as_str().map_or_else(|| status.to_string(), str::to_owned))
        }
    }

    async fn send(
        &self,
        token: &str,
        chat: i64,
        text: &str,
        buttons: Option<Value>,
    ) -> Result<i64, String> {
        let mut body = json!({"chat_id": chat, "text": text});
        if let Some(buttons) = buttons {
            body["reply_markup"] = json!({"inline_keyboard": buttons});
        }
        let sent = self.call(token, "sendMessage", body, Duration::from_secs(20)).await?;
        Ok(sent["message_id"].as_i64().unwrap_or(0))
    }

    fn set_error(&self, error: Option<String>) {
        lock(&self.status).error = error;
    }

    /// Checks a token with the Bot API and keeps it in the credential store.
    pub async fn save_token(&self, token: &str) -> Result<String, String> {
        let token = token.trim();
        if !token_shape(token) {
            return Err(
                "토큰 모양이 아니에요. BotFather가 준 `숫자:글자` 모양을 그대로 붙여 넣어 주세요."
                    .to_owned(),
            );
        }
        let vault = self.vault();
        if !vault.supported() {
            return Err(
                "이 PC에는 토큰을 둘 자격 증명 저장소가 없어요. Windows의 Kairos 앱에서 연결해 주세요."
                    .to_owned(),
            );
        }
        let me = self
            .call(token, "getMe", json!({}), Duration::from_secs(15))
            .await
            .map_err(|e| korean(&e))?;
        let bot = me["username"].as_str().unwrap_or("").to_owned();
        vault.set(TOKEN_KEY, token).map_err(|failure| {
            tracing::warn!(error = %failure, "cannot keep the Telegram token");
            "토큰을 저장하지 못했어요. 로그를 확인해 주세요.".to_owned()
        })?;
        {
            let mut status = lock(&self.status);
            status.bot = Some(bot.clone());
            status.error = None;
        }
        self.changed.notify_one();
        tracing::info!("telegram token saved");
        Ok(bot)
    }

    /// Forgets the token and the paired chat.
    pub fn forget(&self) -> Result<(), String> {
        self.vault().delete(TOKEN_KEY).map_err(|failure| {
            tracing::warn!(error = %failure, "cannot remove the Telegram token");
            "토큰을 지우지 못했어요. 로그를 확인해 주세요.".to_owned()
        })?;
        self.unpair();
        *lock(&self.status) = Status::default();
        self.changed.notify_one();
        Ok(())
    }

    /// Forgets the paired chat.
    pub fn unpair(&self) {
        let _ = std::fs::remove_file(&self.pairing);
        trust::note_write(&self.pairing);
        self.change_book(|book| book.cards.clear());
        lock(&self.status).code = None;
    }

    /// A code he sends the bot within ten minutes to pair his chat.
    pub fn start_pairing(&self, now: DateTime<Utc>) -> Result<(String, DateTime<Utc>), String> {
        if self.token().is_none() {
            return Err("먼저 봇 토큰을 저장해 주세요.".to_owned());
        }
        let mut bytes = [0u8; 4];
        getrandom::fill(&mut bytes).map_err(|_| "코드를 만들지 못했어요.".to_owned())?;
        let code = format!("{:06}", u32::from_le_bytes(bytes) % 1_000_000);
        let until = now + chrono::Duration::minutes(PAIR_MINUTES);
        lock(&self.status).code = Some((code.clone(), until));
        Ok((code, until))
    }

    fn pair(&self, chat_id: i64, name: &str, now: DateTime<Utc>) -> std::io::Result<()> {
        let pairing = Pairing { chat_id, name: name.to_owned(), at: now.to_rfc3339() };
        crate::store::write_atomic(&self.pairing, &pairing)?;
        trust::note_write(&self.pairing);
        lock(&self.status).code = None;
        Ok(())
    }

    fn remember_card(&self, decision: u64, message: i64, text: &str) {
        self.change_book(|book| {
            book.cards.retain(|card| card.decision != decision);
            book.cards.push(CardNote { decision, message, text: text.to_owned() });
            let over = book.cards.len().saturating_sub(MAX_CARDS);
            book.cards.drain(..over);
        });
    }

    fn card_for_message(&self, message: i64) -> Option<CardNote> {
        self.book().cards.into_iter().find(|c| c.message == message)
    }

    /// Sends text to the paired chat (in pieces when it is long).
    pub(crate) async fn send_text(&self, text: &str) -> Result<(), String> {
        let (token, chat) = self.ready().ok_or("Telegram is not paired")?;
        let chars: Vec<char> = text.chars().collect();
        for piece in chars.chunks(MAX_CARD_CHARS) {
            let piece: String = piece.iter().collect();
            self.send(&token, chat, &piece, None).await?;
        }
        Ok(())
    }

    /// Sends a card with its buttons, when the whole of it fits in one message.
    async fn send_card(&self, manager: &TaskManager, record: &Record) -> Result<(), String> {
        let (token, chat) = self.ready().ok_or("Telegram is not paired")?;
        let (text, buttons) = card_message(record, &manager.toolbox().clock.zone());
        let id = self.send(&token, chat, &text, buttons).await?;
        self.remember_card(record.id, id, &text);
        Ok(())
    }

    /// A card was settled: its message loses its buttons and says how.
    async fn settle(&self, decision: u64, line: &str) {
        let Some((token, chat)) = self.ready() else { return };
        let Some(card) = self.change_book(|book| {
            let at = book.cards.iter().position(|c| c.decision == decision)?;
            Some(book.cards.remove(at))
        }) else {
            return;
        };
        let body = json!({
            "chat_id": chat,
            "message_id": card.message,
            "text": format!("{}\n\n→ {line}", card.text),
        });
        if let Err(error) =
            self.call(&token, "editMessageText", body, Duration::from_secs(20)).await
        {
            tracing::warn!(%error, decision, "cannot settle a card in Telegram");
        }
    }

    fn view(&self, away: bool, now: DateTime<Utc>) -> TelegramView {
        if !self.enabled() {
            // Off: the credential store is not even asked whether a token is there.
            return TelegramView {
                enabled: false,
                supported: false,
                token: false,
                bot: None,
                paired: None,
                pairing: None,
                untrusted: false,
                polling: false,
                error: None,
                ignored: 0,
                away,
            };
        }
        let status = lock(&self.status);
        let vault = self.vault();
        TelegramView {
            enabled: true,
            supported: vault.supported(),
            token: self.token().is_some(),
            bot: status.bot.clone(),
            paired: self.paired().map(|p| PairedView { name: p.name, since: p.at }),
            pairing: status.code.as_ref().filter(|(_, until)| *until > now).map(|(code, until)| {
                PairingView {
                    code: code.clone(),
                    expires_at: until.to_rfc3339(),
                    link: status
                        .bot
                        .as_ref()
                        .filter(|bot| !bot.is_empty())
                        .map(|bot| format!("https://t.me/{bot}?start={code}")),
                }
            }),
            untrusted: self.untrusted(),
            polling: status.polling,
            error: status.error.clone(),
            ignored: self.book().ignored,
            away,
        }
    }
}

/// A card as one Telegram message: the whole call, and buttons when it fits.
fn card_message(record: &Record, zone: &chrono_tz::Tz) -> (String, Option<Value>) {
    let mut lines: Vec<String> = Vec::new();
    let mut buttons = None;
    match &record.ask {
        Ask::Action { tool, input, effect, label, input_sha256, .. } => {
            let headline = decisions::headline(tool, input, *effect)
                .map(|(sentence, _)| sentence)
                .unwrap_or_else(|| "허락이 필요한 일을 하려고 해요".to_owned());
            lines.push(format!("[확인 {}] {headline}", record.label()));
            lines.push(String::new());
            lines.extend(call_lines(tool, input, label));
            match effect {
                Effect::Outward => {
                    lines.push(String::new());
                    lines.push(
                        "컴퓨터 밖으로 나가는 일이에요. 하고 나면 되돌릴 수 없어요.".to_owned(),
                    );
                }
                Effect::Irreversible => {
                    lines.push(String::new());
                    lines.push("되돌릴 수 없는 일이에요.".to_owned());
                }
                _ => {}
            }
            if let Some(until) =
                record.expires_at.as_deref().and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            {
                lines.push(format!(
                    "{}까지 답이 없으면 하지 않아요.",
                    until.with_timezone(zone).format("%m월 %d일 %H:%M")
                ));
            }
            let hash: String = input_sha256.chars().take(12).collect();
            buttons = Some(json!([[
                {"text": "허용", "callback_data": format!("k:{}:{hash}:y", record.id)},
                {"text": "거절", "callback_data": format!("k:{}:{hash}:n", record.id)},
            ]]));
        }
        Ask::Checkpoint { won, .. } => {
            lines.push(format!("[확인] {}", checkpoint_sentence(*won)));
            buttons = Some(json!([[
                {"text": "계속하기", "callback_data": format!("k:{}:cp:y", record.id)},
                {"text": "그만하기", "callback_data": format!("k:{}:cp:n", record.id)},
            ]]));
        }
        Ask::Question { question } => {
            lines.push(format!("[질문 {}] {question}", record.label()));
            lines.push(String::new());
            lines.push("이 메시지에 답장하시면 그 글이 답이 돼요.".to_owned());
        }
    }
    let text = lines.join("\n");
    if text.chars().count() > MAX_CARD_CHARS {
        let mut short: String = text.chars().take(MAX_CARD_CHARS - 200).collect();
        short.push_str("…\n\n내용이 길어서 여기서는 다 보여 드릴 수 없어요. 허용과 거절은 PC의 Kairos에서 해 주세요.");
        return (short, None);
    }
    (text, buttons)
}

/// The exact call in lines: the command, or every field a connected service gets.
fn call_lines(tool: &str, input: &Value, label: &str) -> Vec<String> {
    fn field_name(key: &str) -> &str {
        match key {
            "to" => "받는 사람",
            "cc" => "참조",
            "bcc" => "숨은 참조",
            "subject" | "title" => "제목",
            "body" => "본문",
            "text" | "message" => "내용",
            "attachments" => "첨부",
            "url" => "주소",
            other => other,
        }
    }
    if matches!(tool, "shell" | "bash")
        && let Some(command) = input.get("command").and_then(Value::as_str)
    {
        return vec!["실행할 명령:".to_owned(), command.to_owned()];
    }
    if let Some(rest) = tool.strip_prefix("mcp__") {
        let mut lines = vec![format!("연결된 서비스: {}", rest.replacen("__", " › ", 1))];
        if let Some(map) = input.as_object() {
            for (key, value) in map {
                let shown = match value {
                    Value::String(text) => text.clone(),
                    other => serde_json::to_string_pretty(other).unwrap_or_default(),
                };
                lines.push(format!("{}: {shown}", field_name(key)));
            }
        }
        return lines;
    }
    let mut lines = vec![label.to_owned()];
    if !input.is_null() && input != &json!({}) {
        lines.push(serde_json::to_string_pretty(input).unwrap_or_default());
    }
    lines
}

/// What a callback asks: card `id`, whose call hash starts with `hash` (`cp` for a checkpoint),
/// approved or not.
fn parse_callback(data: &str) -> Option<(u64, &str, bool)> {
    let mut parts = data.split(':');
    if parts.next()? != "k" {
        return None;
    }
    let id = parts.next()?.parse().ok()?;
    let hash = parts.next()?;
    let approved = match parts.next()? {
        "y" => true,
        "n" => false,
        _ => return None,
    };
    parts.next().is_none().then_some((id, hash, approved))
}

impl TaskManager {
    /// Follows the Bot API with long polls until the server closes. Without a token it waits
    /// for one.
    pub(crate) async fn telegram_loop(self: Arc<Self>) {
        let closed = self.closed();
        tokio::pin!(closed);
        loop {
            let telegram = self.telegram();
            if !telegram.enabled() {
                lock(&telegram.status).polling = false;
                tokio::select! {
                    () = &mut closed => break,
                    () = telegram.changed.notified() => continue,
                }
            }
            let Some(token) = telegram.token() else {
                lock(&telegram.status).polling = false;
                tokio::select! {
                    () = &mut closed => break,
                    () = telegram.changed.notified() => continue,
                }
            };
            lock(&telegram.status).polling = true;
            let offset = telegram.book().offset;
            let body = json!({
                "offset": offset,
                "timeout": POLL_SECS,
                "allowed_updates": ["message", "callback_query"],
            });
            let limit = Duration::from_secs(POLL_SECS + 15);
            let result = tokio::select! {
                () = &mut closed => break,
                () = telegram.changed.notified() => continue,
                result = telegram.call(&token, "getUpdates", body, limit) => result,
            };
            match result {
                Ok(updates) => {
                    telegram.set_error(None);
                    for update in updates.as_array().cloned().unwrap_or_default() {
                        if let Some(id) = update["update_id"].as_i64() {
                            telegram.change_book(|book| book.offset = book.offset.max(id + 1));
                        }
                        self.on_update(&token, &update).await;
                    }
                }
                Err(failure) => {
                    tracing::warn!(error = %failure, "telegram poll failed");
                    telegram.set_error(Some(korean(&failure)));
                    tokio::select! {
                        () = &mut closed => break,
                        () = tokio::time::sleep(Duration::from_secs(5)) => {}
                        () = telegram.changed.notified() => {}
                    }
                }
            }
        }
        lock(&self.telegram().status).polling = false;
    }

    async fn on_update(&self, token: &str, update: &Value) {
        let telegram = self.telegram();
        let now = self.toolbox().clock.now_utc();
        if let Some(query) = update.get("callback_query") {
            self.on_callback(token, query).await;
            return;
        }
        let Some(message) = update.get("message") else { return };
        let chat = message["chat"]["id"].as_i64().unwrap_or(0);
        let private = message["chat"]["type"] == "private";
        let text = message["text"].as_str().unwrap_or("").trim().to_owned();
        match telegram.paired() {
            None => {
                let code = lock(&telegram.status).code.clone();
                let wanted = code.filter(|(_, until)| *until > now).map(|(code, _)| code);
                let said = text.strip_prefix("/start").map_or(text.as_str(), str::trim);
                if private && wanted.is_some_and(|code| code == said) {
                    let name = message["chat"]["first_name"]
                        .as_str()
                        .or(message["chat"]["username"].as_str())
                        .unwrap_or("")
                        .to_owned();
                    if let Err(error) = telegram.pair(chat, &name, now) {
                        tracing::warn!(%error, "cannot save the Telegram pairing");
                        return;
                    }
                    tracing::info!("telegram chat paired");
                    let hello = "Kairos와 연결됐어요. 자리에 안 계실 때 확인하실 일과 약속을 여기로 보내 드려요. \
                        여기 보내 주시는 글은 Kairos와의 대화에 그대로 들어가요. 텔레그램으로 오가는 글은 이 PC를 떠나 \
                        텔레그램 서버를 거쳐요.";
                    let _ = telegram.send(token, chat, hello, None).await;
                    self.state_changed();
                } else {
                    self.ignore(chat);
                }
            }
            Some(pairing) if pairing.chat_id == chat && !telegram.untrusted() => {
                if text.is_empty() {
                    let _ = telegram.send(token, chat, "지금은 글만 받을 수 있어요.", None).await;
                    return;
                }
                if text == "/start" {
                    let _ = telegram.send(token, chat, "이미 연결돼 있어요.", None).await;
                    return;
                }
                // A reply to a question card is its answer.
                let replied = message["reply_to_message"]["message_id"].as_i64();
                if let Some(card) = replied.and_then(|id| telegram.card_for_message(id))
                    && self
                        .decisions()
                        .get(card.decision)
                        .is_some_and(|r| r.is_question() && r.is_open())
                {
                    if let Err(failure) = self.answer_by(card.decision, &text, "telegram") {
                        let words = crate::jobs::error_text(&failure);
                        let _ = telegram.send(token, chat, &words, None).await;
                    }
                    return;
                }
                if let Err(failure) = self.post_from(&text, &[], Some("telegram")) {
                    let words = crate::jobs::error_text(&failure);
                    let _ = telegram.send(token, chat, &words, None).await;
                }
            }
            Some(_) => self.ignore(chat),
        }
    }

    fn ignore(&self, chat: i64) {
        tracing::warn!(chat, "ignored a Telegram message from a chat that is not paired");
        self.telegram().change_book(|book| book.ignored = book.ignored.saturating_add(1));
    }

    async fn on_callback(&self, token: &str, query: &Value) {
        let telegram = self.telegram();
        let id = query["id"].as_str().unwrap_or("").to_owned();
        let chat = query["message"]["chat"]["id"].as_i64().unwrap_or(0);
        let from = query["from"]["id"].as_i64().unwrap_or(-1);
        let answer = |text: String| json!({"callback_query_id": id, "text": text});
        let paired = telegram.paired().filter(|p| p.chat_id == chat && p.chat_id == from);
        let words = if paired.is_none() {
            self.ignore(chat);
            "이 대화에서는 답할 수 없어요.".to_owned()
        } else if telegram.untrusted() {
            "텔레그램 연결 파일이 바뀌어 멈췄어요. PC의 서랍 › 고급 › 보호에서 확인해 주세요."
                .to_owned()
        } else {
            match query["data"].as_str().and_then(parse_callback) {
                None => "알 수 없는 버튼이에요.".to_owned(),
                Some((card, hash, approved)) => self.answer_from_telegram(card, hash, approved),
            }
        };
        let _ = telegram
            .call(token, "answerCallbackQuery", answer(words), Duration::from_secs(15))
            .await;
    }

    /// A button pressed in Telegram: the same decision, checked the same way, never a grant.
    fn answer_from_telegram(&self, id: u64, hash: &str, approved: bool) -> String {
        let Some(record) = self.decisions().get(id) else {
            return "이 확인은 이제 없어요.".to_owned();
        };
        let matches = match &record.ask {
            Ask::Action { input_sha256, .. } => hash.len() >= 12 && input_sha256.starts_with(hash),
            Ask::Checkpoint { .. } => hash == "cp",
            Ask::Question { .. } => false,
        };
        if !matches {
            tracing::warn!(id, "a Telegram button did not match its card's call");
            return "이 버튼은 이 확인과 맞지 않아요.".to_owned();
        }
        match self.decide(id, approved, false, None, "telegram") {
            Ok(()) => if approved { "허용했어요." } else { "거절했어요." }.to_owned(),
            Err(failure) => crate::jobs::error_text(&failure),
        }
    }

    /// Carries what the owner should hear while he is away to Telegram, and settles the cards
    /// there once they are answered anywhere.
    pub(crate) async fn telegram_forward(self: Arc<Self>) {
        let mut notable = self.activity().subscribe();
        let (_, _, mut entries) = self.thread().follow(1);
        let closed = self.closed();
        tokio::pin!(closed);
        loop {
            tokio::select! {
                () = &mut closed => break,
                item = notable.recv() => match item {
                    Ok(notable) => self.forward(notable).await,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
                item = entries.recv() => match item {
                    Ok(entry) => self.settle_card(&entry).await,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
            }
        }
    }

    async fn forward(&self, notable: Notable) {
        if !notable.show || !self.owner_away() {
            return;
        }
        let telegram = self.telegram();
        if telegram.ready().is_none() {
            return;
        }
        let sent = match notable.decision.and_then(|id| self.decisions().get(id)) {
            Some(record) if record.is_open() => telegram.send_card(self, &record).await,
            Some(_) => return,
            None => {
                let label = match notable.kind.as_str() {
                    "finished" => format!("끝났어요 · {}\n\n", notable.title),
                    "failed" => format!("끝내지 못했어요 · {}\n\n", notable.title),
                    "security" => "보안 · ".to_owned(),
                    _ => String::new(),
                };
                telegram.send_text(&format!("{label}{}", notable.full)).await
            }
        };
        if let Err(error) = sent {
            tracing::warn!(%error, "cannot send to Telegram");
            telegram.set_error(Some(korean(&error)));
        }
    }

    async fn settle_card(&self, entry: &ThreadEntry) {
        let line = match &entry.event {
            TaskEvent::ApprovalResolved { id, approved, by, .. } => {
                let place = match by.as_deref() {
                    Some("telegram") => "텔레그램에서",
                    Some("typed") => "‘응’으로",
                    _ => "PC에서",
                };
                (
                    *id,
                    format!("{place} {}", if *approved { "허용하셨어요" } else { "거절하셨어요" }),
                )
            }
            TaskEvent::QuestionAnswered { id, answer } => {
                (*id, if answer.is_some() { "답하셨어요" } else { "넘기셨어요" }.to_owned())
            }
            TaskEvent::Decision { id, state, .. } => match state.as_str() {
                "expired" => (*id, "72시간 안에 답이 없어 하지 않았어요".to_owned()),
                "superseded" => (*id, "일이 끝나서 하지 않았어요".to_owned()),
                _ => return,
            },
            _ => return,
        };
        self.telegram().settle(line.0, &line.1).await;
    }

    /// Parks a test card and sends it to Telegram at once: approving it runs nothing.
    pub fn telegram_test_card(&self) -> Result<u64, String> {
        if !self.telegram().enabled() {
            return Err(DISABLED.to_owned());
        }
        if self.telegram().ready().is_none() {
            return Err("텔레그램이 아직 연결되지 않았어요.".to_owned());
        }
        let input = json!({"시험": "이 카드를 허용해도 아무 일도 일어나지 않아요."});
        let card = self.decisions().park(
            TEST_OWNER,
            Ask::Action {
                tool: TEST_TOOL.to_owned(),
                input_sha256: decisions::call_sha256(TEST_TOOL, &input),
                input,
                effect: Effect::Own,
                label: "텔레그램 확인 시험".to_owned(),
                reasons: vec!["telegram test".to_owned()],
                offer: None,
                stored: false,
                preconditions: Vec::new(),
            },
        );
        if let Some(event) = crate::host::card_event(&card) {
            self.thread().append(crate::thread::Speaker::Host, None, event);
        }
        self.state_changed();
        let manager = self.me_arc();
        let record = card.clone();
        tokio::spawn(async move {
            let Some(manager) = manager else { return };
            if let Err(error) = manager.telegram().send_card(&manager, &record).await {
                tracing::warn!(%error, "cannot send the test card to Telegram");
                manager.telegram().set_error(Some(korean(&error)));
            }
        });
        Ok(card.id)
    }
}

// ----- the API ------------------------------------------------------------------------------

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct TelegramView {
    /// Switched on in the config (`[telegram] enabled`). Off, nothing else here is filled in.
    pub enabled: bool,
    /// This PC has a credential store to keep the token in.
    pub supported: bool,
    /// A token is saved.
    pub token: bool,
    /// The bot's name, once checked this run.
    #[cfg_attr(test, ts(optional = nullable))]
    pub bot: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub paired: Option<PairedView>,
    /// A pairing code waiting to be sent to the bot.
    #[cfg_attr(test, ts(optional = nullable))]
    pub pairing: Option<PairingView>,
    /// The pairing file changed outside Kairos: Telegram is stopped until he looks (보안).
    pub untrusted: bool,
    pub polling: bool,
    #[cfg_attr(test, ts(optional = nullable))]
    pub error: Option<String>,
    /// Messages from other chats ignored.
    #[cfg_attr(test, ts(type = "number"))]
    pub ignored: u32,
    /// He counts as away now, so `now` messages go to Telegram (or, with it off, wait for his
    /// return).
    pub away: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct PairedView {
    pub name: String,
    pub since: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct PairingView {
    pub code: String,
    pub expires_at: String,
    /// Opens the bot with the code filled in.
    #[cfg_attr(test, ts(optional = nullable))]
    pub link: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TelegramTokenBody"))]
#[derive(Deserialize)]
pub struct TokenBody {
    token: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TelegramPairBody"))]
#[derive(Deserialize)]
pub struct PairBody {
    /// He has read that text sent through Telegram leaves the PC.
    acknowledged: bool,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "TelegramTestCard"))]
#[derive(Serialize)]
pub struct TestCard {
    #[cfg_attr(test, ts(type = "number"))]
    id: u64,
}

/// Why a change is refused while Telegram is off.
const DISABLED: &str = "텔레그램은 꺼져 있어요. 켜려면 설정 파일에 [telegram] enabled = true를 적고 Kairos를 다시 시작해 주세요.";

/// Refuses a change while Telegram is off.
fn refuse_when_off(state: &AppState) -> Option<Response> {
    (!state.tasks().telegram().enabled()).then(|| error(StatusCode::CONFLICT, DISABLED))
}

fn view_of(state: &AppState) -> TelegramView {
    let tasks = state.tasks();
    tasks.telegram().view(tasks.owner_away(), tasks.toolbox().clock.now_utc())
}

pub async fn view(State(state): State<AppState>) -> Json<TelegramView> {
    Json(view_of(&state))
}

// The token is never logged or echoed, here or in errors.
pub async fn save_token(State(state): State<AppState>, Json(body): Json<TokenBody>) -> Response {
    if let Some(refused) = refuse_when_off(&state) {
        return refused;
    }
    match state.tasks().telegram().save_token(&body.token).await {
        Ok(_) => Json(view_of(&state)).into_response(),
        Err(message) => error(StatusCode::BAD_REQUEST, &message),
    }
}

pub async fn forget(State(state): State<AppState>) -> Response {
    if let Some(refused) = refuse_when_off(&state) {
        return refused;
    }
    match state.tasks().telegram().forget() {
        Ok(()) => Json(view_of(&state)).into_response(),
        Err(message) => error(StatusCode::INTERNAL_SERVER_ERROR, &message),
    }
}

pub async fn pair(State(state): State<AppState>, Json(body): Json<PairBody>) -> Response {
    if let Some(refused) = refuse_when_off(&state) {
        return refused;
    }
    if !body.acknowledged {
        return error(
            StatusCode::BAD_REQUEST,
            "텔레그램으로 오가는 글은 이 PC를 떠나요. 그 점을 확인하신 뒤에 연결할 수 있어요.",
        );
    }
    let now = state.tasks().toolbox().clock.now_utc();
    match state.tasks().telegram().start_pairing(now) {
        Ok(_) => Json(view_of(&state)).into_response(),
        Err(message) => error(StatusCode::CONFLICT, &message),
    }
}

pub async fn unpair(State(state): State<AppState>) -> Response {
    if let Some(refused) = refuse_when_off(&state) {
        return refused;
    }
    state.tasks().telegram().unpair();
    state.tasks().state_changed();
    Json(view_of(&state)).into_response()
}

pub async fn test_card(State(state): State<AppState>) -> Response {
    if let Some(refused) = refuse_when_off(&state) {
        return refused;
    }
    match state.tasks().telegram_test_card() {
        Ok(id) => (StatusCode::CREATED, Json(TestCard { id })).into_response(),
        Err(message) => error(StatusCode::CONFLICT, &message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_callbacks_have_one_shape() {
        assert!(token_shape("123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw"));
        assert!(!token_shape("123456789:short"));
        assert!(!token_shape("abc:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw"));
        assert!(!token_shape("AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw"));
        assert_eq!(parse_callback("k:7:abcdef012345:y"), Some((7, "abcdef012345", true)));
        assert_eq!(parse_callback("k:7:cp:n"), Some((7, "cp", false)));
        assert_eq!(parse_callback("k:7:cp:maybe"), None);
        assert_eq!(parse_callback("k:7:cp:y:extra"), None);
        assert_eq!(parse_callback("x:7:cp:y"), None);
    }

    #[test]
    fn a_card_shows_the_whole_call_and_buttons_bound_to_its_hash() {
        let input = json!({"to": "tax@example.com", "subject": "자료", "body": "보내 드려요."});
        let record = Record {
            id: 7,
            owner: "desk".to_owned(),
            ask: Ask::Action {
                tool: "mcp__mail__send_mail".to_owned(),
                input_sha256: decisions::call_sha256("mcp__mail__send_mail", &input),
                input,
                effect: Effect::Outward,
                label: "mail › send_mail".to_owned(),
                reasons: Vec::new(),
                offer: None,
                stored: true,
                preconditions: Vec::new(),
            },
            state: decisions::State::Pending,
            created_at: "2026-11-25T14:32:10+09:00".to_owned(),
            expires_at: Some("2026-11-28T14:32:10+09:00".to_owned()),
            resolved_at: None,
            by: None,
            answer: None,
            grant: None,
            remember: None,
            result: None,
        };
        let (text, buttons) = card_message(&record, &chrono_tz::Asia::Seoul);
        assert!(text.starts_with("[확인 D-7] 메일을 보내려고 해요"), "{text}");
        for line in [
            "받는 사람: tax@example.com",
            "제목: 자료",
            "본문: 보내 드려요.",
            "11월 28일 14:32까지",
        ] {
            assert!(text.contains(line), "{line}: {text}");
        }
        let buttons = buttons.expect("buttons");
        let data = buttons[0][0]["callback_data"].as_str().expect("data");
        let Ask::Action { input_sha256, .. } = &record.ask else { unreachable!() };
        assert_eq!(data, format!("k:7:{}:y", &input_sha256[..12]));
        assert!(data.len() <= 64, "Telegram's limit");
        // Too long to show whole: no buttons, and it says to answer on the PC.
        let mut long = record.clone();
        if let Ask::Action { input, .. } = &mut long.ask {
            input["body"] = json!("가".repeat(5000));
        }
        let (text, buttons) = card_message(&long, &chrono_tz::Asia::Seoul);
        assert!(buttons.is_none() && text.contains("PC의 Kairos에서"));
    }
}
