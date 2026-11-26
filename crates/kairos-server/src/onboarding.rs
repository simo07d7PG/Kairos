//! The first run on a fresh data directory, as the design's section 8 lays it out: the API key
//! (asked in the thread; one real request confirms it), three questions one at a time while the
//! harness looks at the PC read-only, authority in plain words, one real job from that look,
//! "제가 이해한 대표님" with each line to confirm, the connections Kairos cannot see yet, and a
//! first promise so the next day starts with Kairos speaking.
//!
//! It is a conversation in the thread, not a form: the desk asks and keeps what he says with
//! `remember`. The harness only keeps the step (`onboarding.json`), tells the desk in its
//! now-block what the step is, and draws the cards that come from records (the review, the
//! connection offers). Every owner message moves the step on, so a digression never traps him.
//! The time of each step is recorded, so the ten minutes can be measured on his PC.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use axum::{
    Json,
    extract::State,
    response::{IntoResponse, Response},
};
use kairos_core::config::UserFolders;
use kairos_llm::{Message, MessageRequest, models};
use serde::{Deserialize, Serialize};

use crate::{
    AppState,
    events::{ReviewLine, TaskError, TaskEvent},
    jobs::TaskManager,
    task_error,
    thread::Speaker,
    wake::WakeKind,
};

pub const FILE: &str = "onboarding.json";
pub const QUESTIONS: [&str; 3] = [
    "뭐라고 불러 드릴까요? 저는 뭐라고 부르시겠어요?",
    "어떤 일을 하세요?",
    "제가 제일 먼저 덜어 드릴 일이 뭘까요?",
];
pub const TOMORROW: &str = "내일 아침에 뭐부터 알려 드릴까요?";
/// Files in Downloads older than this are candidates for the first job.
const OLD_DAYS: u64 = 90;
const INSTALLERS: [&str; 8] = ["exe", "msi", "zip", "dmg", "pkg", "iso", "7z", "rar"];
/// Files a folder look reads at most.
const MAX_LISTED: usize = 5000;

/// Where the first run is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// Not begun: a fresh data directory waiting for its key.
    NotStarted,
    /// Waiting for his answer to question 1, 2 or 3.
    Interview,
    /// Waiting for his answer to the first job Kairos proposed.
    FirstJob,
    /// The first job is running.
    Working,
    /// Waiting for his answer to "내일 아침에 뭐부터 알려 드릴까요?".
    Promise,
    Done,
}

/// What the look at the PC found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scan {
    pub zone: String,
    #[serde(default)]
    pub lines: Vec<String>,
    /// Installers in Downloads older than three months: how many, how big, their paths.
    #[serde(default)]
    pub old_installers: Vec<String>,
    #[serde(default)]
    pub old_bytes: u64,
    #[serde(default)]
    pub downloads: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    step: Step,
    /// Which question waits for his answer (1 to 3).
    #[serde(default)]
    question: u8,
    #[serde(default)]
    job: Option<String>,
    #[serde(default)]
    scan: Option<Scan>,
    /// When each step began (RFC 3339, the toolbox's clock).
    #[serde(default)]
    times: Vec<(String, String)>,
}

impl Default for Record {
    fn default() -> Self {
        Self { step: Step::NotStarted, question: 0, job: None, scan: None, times: Vec::new() }
    }
}

/// The first run as the screens see it.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Serialize)]
pub struct OnboardingView {
    /// `not_started`, `interview`, `first_job`, `working`, `promise` or `done`.
    pub step: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub question: u8,
    /// When each step began.
    pub times: Vec<(String, String)>,
}

impl TaskManager {
    fn onboarding_path(&self) -> PathBuf {
        self.dirs().root.join(FILE)
    }

    fn onboarding_record(&self) -> Record {
        match fs::read_to_string(self.onboarding_path()) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            // A data directory that was in use before this version has nothing to begin.
            Err(_) if !self.thread().all().is_empty() || !self.memory().profile().is_empty() => {
                Record { step: Step::Done, ..Record::default() }
            }
            Err(_) => Record::default(),
        }
    }

    fn save_onboarding(&self, record: &Record) {
        if let Err(error) = crate::store::write_atomic(&self.onboarding_path(), record) {
            tracing::warn!(%error, "cannot save the first-run step");
        }
    }

    fn move_to(&self, record: &mut Record, step: Step) {
        record.step = step;
        let name = serde_json::to_value(step)
            .ok()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default();
        record.times.push((name, self.toolbox().clock.now().to_rfc3339()));
        self.save_onboarding(record);
    }

    pub fn onboarding_view(&self) -> OnboardingView {
        let record = self.onboarding_record();
        OnboardingView {
            step: serde_json::to_value(record.step)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default(),
            question: record.question,
            times: record.times,
        }
    }

    /// His own folders, as the onboarding and his first presence of a day look at them.
    pub(crate) fn user_folders(&self) -> UserFolders {
        self.folders_override().unwrap_or_else(UserFolders::system)
    }

    /// Begins the first run: one real request confirms the key, the look at the PC runs, and
    /// the desk greets him with the first question.
    pub async fn start_onboarding(self: &Arc<Self>) -> Result<OnboardingView, TaskError> {
        let mut record = self.onboarding_record();
        if record.step != Step::NotStarted {
            return Err(TaskError::Conflict("이미 시작했어요.".to_owned()));
        }
        let client = (self.client_factory())().map_err(TaskError::Unavailable)?;
        let settings = self.settings_for(kairos_core::agent::Lane::Desk);
        let model = models::find(&settings.model);
        let mut request =
            MessageRequest::new(&settings.model, 16, vec![Message::user_text("Reply with: ok")]);
        model.shape_small(&mut request, 16);
        let response = client.stream(&request, &mut |_| {}).await.map_err(|error| {
            TaskError::BadRequest(format!(
                "키로 Claude API에 물어봤지만 답이 오지 않았어요: {error}"
            ))
        })?;
        let cost = kairos_llm::pricing::estimate_cost(&settings.model, &response.usage);
        if let Err(error) = kairos_core::usage::Ledger::new(self.dirs().usage.clone())
            .add_for(&settings.model, cost)
        {
            tracing::warn!(%error, "cannot record spending");
        }
        record.question = 1;
        self.move_to(&mut record, Step::Interview);
        let folders = self.user_folders();
        let zone = self.toolbox().clock.zone().name().to_owned();
        let now = SystemTime::now();
        let scan = tokio::task::spawn_blocking(move || scan(&folders, &zone, now))
            .await
            .unwrap_or_default();
        if self.memory_on()
            && let Err(error) = self.memory().set_pc(&scan.lines, &self.provenance("kairos"))
        {
            tracing::warn!(%error, "cannot write the PC section of the profile");
        }
        record.scan = Some(scan);
        self.save_onboarding(&record);
        self.wakes().push(WakeKind::Onboarding {
            text: format!(
                "[Kairos event] First run: the owner just connected his API key and this is your first \
                 conversation. Greet him in one short sentence as Kairos, then ask exactly: \"{}\"",
                QUESTIONS[0]
            ),
        });
        self.state_changed();
        Ok(self.onboarding_view())
    }

    /// What the desk's now-block says during the first run.
    pub(crate) fn onboarding_lines(&self) -> Vec<String> {
        let record = self.onboarding_record();
        let keep = "Keep what he says about himself with `remember` (where: profile, source: owner) \
                    in this turn.";
        match record.step {
            Step::Interview => {
                let n = usize::from(record.question.clamp(1, 3));
                let asked = QUESTIONS[n - 1];
                let next = if n < 3 {
                    format!("Then ask exactly one question: \"{}\"", QUESTIONS[n])
                } else {
                    let job = record.scan.as_ref().map(first_job_words).unwrap_or_default();
                    format!(
                        "Then say in two short sentences what you do on your own and what always \
                         waits for his yes: tidying files you do alone, and he can undo it (되돌리기); \
                         mail and messages always ask him first. Then propose one first job and ask \
                         whether to do it. {job}"
                    )
                };
                vec![format!(
                    "First run, question {n} of 3: his message answers \"{asked}\". {keep} {next}"
                )]
            }
            Step::FirstJob => {
                let job = record.scan.as_ref().map(first_job_words).unwrap_or_default();
                vec![format!(
                    "First run: his message answers the first job you proposed. {job} If he agrees, do it \
                     now: put the files aside with `file_hold` (he can restore them), on the desk if it \
                     is a few calls, else hand it to a job with `start_job`; report with 되돌리기. If he \
                     declines or asks for something else, do what he asks instead."
                )]
            }
            Step::Promise => vec![format!(
                "First run, last step: his message answers \"{TOMORROW}\". Make it a promise with \
                 `follow_up` (`every` daily at the time he names, 08:30 if he names none) and confirm it \
                 in one sentence. This ends the first run."
            )],
            _ => Vec::new(),
        }
    }

    /// A desk turn for one of his messages ended: the first run moves on. `jobs_before` is how
    /// many jobs there were before the turn.
    pub(crate) fn onboarding_turn_ended(&self, jobs_before: usize) {
        let _one = self.onboarding_lock();
        let mut record = self.onboarding_record();
        match record.step {
            Step::Interview if record.question < 3 => {
                record.question += 1;
                self.save_onboarding(&record);
            }
            Step::Interview => self.move_to(&mut record, Step::FirstJob),
            Step::FirstJob => {
                let jobs = self.list();
                if jobs.len() > jobs_before
                    && let Some(job) = jobs.first()
                {
                    record.job = Some(job.id.clone());
                    if job.status.is_active() {
                        self.move_to(&mut record, Step::Working);
                    } else {
                        // It ended before the desk's turn did.
                        self.show_review(&mut record);
                    }
                } else {
                    self.show_review(&mut record);
                }
            }
            Step::Promise => self.move_to(&mut record, Step::Done),
            _ => {}
        }
    }

    /// A job ended: the first one moves the first run to its review.
    pub(crate) fn onboarding_job_ended(&self, job: &str) {
        let _one = self.onboarding_lock();
        let mut record = self.onboarding_record();
        if record.step == Step::Working && record.job.as_deref() == Some(job) {
            self.show_review(&mut record);
        }
    }

    /// "제가 이해한 대표님": the profile with each line to confirm, what Kairos cannot see, the
    /// connections it offers; then the desk asks what to tell him tomorrow morning.
    fn show_review(&self, record: &mut Record) {
        let lines: Vec<ReviewLine> = self
            .memory()
            .profile()
            .iter()
            .filter(|line| line.section != Some(kairos_core::memory::Section::Pc))
            .map(|line| ReviewLine {
                id: line.id.clone(),
                section: line.section.map(|s| s.as_str().to_owned()).unwrap_or_default(),
                text: line.text.clone(),
                source: line.source.as_str().to_owned(),
            })
            .collect();
        let secretary = self
            .toolbox()
            .mcp
            .as_ref()
            .map(|connections| kairos_core::secretary::find(&connections.snapshot()))
            .unwrap_or_default();
        let missing = kairos_core::secretary::cannot_see(&secretary);
        // Telegram is offered only where he turned it on.
        let offer_telegram = self.telegram().enabled() && !self.telegram().is_paired();
        let mut cannot_see = Vec::new();
        if let Some(missing) = missing {
            cannot_see.push(missing.to_owned());
        }
        if offer_telegram {
            cannot_see
                .push("텔레그램은 연결 전이라, 자리를 비우시면 연락드릴 수 없어요.".to_owned());
        }
        self.thread().append(Speaker::Host, None, TaskEvent::Review { lines, cannot_see });
        if offer_telegram {
            self.thread().append(
                Speaker::Host,
                None,
                TaskEvent::Offer { kind: "telegram".to_owned() },
            );
        }
        if missing.is_some() {
            self.thread().append(Speaker::Host, None, TaskEvent::Offer { kind: "mail".to_owned() });
        }
        self.move_to(record, Step::Promise);
        self.wakes().push(WakeKind::Onboarding {
            text: format!(
                "[Kairos event] First run: the first job is behind you and \"제가 이해한 대표님\" (his \
                 profile, each line to confirm) is shown in the thread with the connections you offer. \
                 Do not repeat it. Ask him in one sentence: \"{TOMORROW}\""
            ),
        });
        self.state_changed();
    }
}

/// The first job in words, for the desk: what the look at Downloads found.
fn first_job_words(scan: &Scan) -> String {
    match (&scan.downloads, scan.old_installers.len()) {
        (Some(folder), count) if count > 0 => format!(
            "The look at the PC found {count} installer file(s) older than three months in {folder}, \
             {} in all: offer to put them aside in the held store (보관함), where he can restore them. \
             Their paths: {}",
            human_bytes(scan.old_bytes),
            scan.old_installers.iter().take(60).cloned().collect::<Vec<_>>().join("; ")
        ),
        _ => "The look at the PC found nothing old to tidy in Downloads: offer instead the first thing \
              he named."
            .to_owned(),
    }
}

/// The look at the PC: his folders (counts, a few names), the installers in Downloads older than
/// three months, the time zone, and on Windows the apps of the Start menu. Read only.
pub fn scan(folders: &UserFolders, zone: &str, now: SystemTime) -> Scan {
    let mut scan = Scan { zone: zone.to_owned(), ..Scan::default() };
    scan.lines.push(format!("시간대: {zone}"));
    let named = [
        ("바탕 화면", folders.desktop.as_deref()),
        ("문서", folders.documents.as_deref()),
        ("다운로드", folders.downloads.as_deref()),
    ];
    for (label, folder) in named {
        let Some(folder) = folder.filter(|f| f.is_dir()) else { continue };
        let entries = list(folder);
        let files: Vec<&(PathBuf, u64, SystemTime)> =
            entries.iter().filter(|(path, _, _)| path.is_file()).collect();
        let dirs = entries.len() - files.len();
        let mut line = format!("{label}: 파일 {}개, 폴더 {dirs}개", files.len());
        if label == "다운로드" {
            scan.downloads = Some(folder.display().to_string());
            let old = Duration::from_secs(OLD_DAYS * 24 * 3600);
            for (path, size, modified) in &files {
                let installer = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| INSTALLERS.contains(&e.to_ascii_lowercase().as_str()));
                let aged = now.duration_since(*modified).is_ok_and(|age| age >= old);
                if installer && aged {
                    scan.old_installers.push(path.display().to_string());
                    scan.old_bytes += size;
                }
            }
            if !scan.old_installers.is_empty() {
                line.push_str(&format!(
                    ", 석 달 넘은 설치 파일 {}개({})",
                    scan.old_installers.len(),
                    human_bytes(scan.old_bytes)
                ));
            }
        }
        scan.lines.push(line);
    }
    let apps = start_menu_apps();
    if !apps.is_empty() {
        scan.lines.push(format!("시작 메뉴의 앱: {}", apps.join(", ")));
    }
    scan
}

/// The entries right inside `folder` (not hidden), with size and change time.
fn list(folder: &Path) -> Vec<(PathBuf, u64, SystemTime)> {
    let Ok(entries) = fs::read_dir(folder) else { return Vec::new() };
    entries
        .flatten()
        .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
        .take(MAX_LISTED)
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            Some((entry.path(), meta.len(), meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
        })
        .collect()
}

/// The names of the Start menu's shortcuts (Windows), sorted, at most 20.
fn start_menu_apps() -> Vec<String> {
    if !cfg!(windows) {
        return Vec::new();
    }
    let mut roots = Vec::new();
    if let Some(data) = std::env::var_os("ProgramData") {
        roots.push(PathBuf::from(data).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    if let Some(data) = std::env::var_os("APPDATA") {
        roots.push(PathBuf::from(data).join("Microsoft\\Windows\\Start Menu\\Programs"));
    }
    let mut names = Vec::new();
    let mut pending = roots;
    while let Some(dir) = pending.pop() {
        for (path, _, _) in list(&dir) {
            if path.is_dir() {
                if pending.len() < 200 {
                    pending.push(path);
                }
            } else if path.extension().and_then(|e| e.to_str()) == Some("lnk")
                && let Some(stem) = path.file_stem().map(|s| s.to_string_lossy().into_owned())
                && !stem.to_lowercase().contains("uninstall")
                && !names.contains(&stem)
            {
                names.push(stem);
            }
        }
    }
    names.sort();
    names.truncate(20);
    names
}

fn human_bytes(bytes: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    let value = bytes as f64;
    if value >= GB {
        format!("{:.1}GB", value / GB)
    } else if value >= MB {
        format!("{:.0}MB", value / MB)
    } else {
        format!("{}KB", bytes.div_ceil(1024))
    }
}

pub async fn view(State(state): State<AppState>) -> Json<OnboardingView> {
    Json(state.tasks().onboarding_view())
}

pub async fn start(State(state): State<AppState>) -> Response {
    match state.tasks_arc().start_onboarding().await {
        Ok(view) => Json(view).into_response(),
        Err(error) => task_error(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_look_at_the_pc_finds_old_installers_and_counts_the_folders() {
        let dir = tempfile::tempdir().expect("temp dir");
        let downloads = dir.path().join("Downloads");
        fs::create_dir_all(downloads.join("사진")).expect("downloads");
        let old = SystemTime::now() - Duration::from_secs(120 * 24 * 3600);
        for name in ["카카오톡_설치.exe", "한글2024.msi", "보고서.pdf"] {
            let path = downloads.join(name);
            fs::write(&path, vec![0u8; 2048]).expect("file");
            let file = fs::File::options().write(true).open(&path).expect("open");
            file.set_modified(old).expect("mtime");
        }
        fs::write(downloads.join("새_설치.exe"), b"new").expect("new installer");
        let folders = UserFolders { downloads: Some(downloads.clone()), ..UserFolders::default() };
        let scan = scan(&folders, "Asia/Seoul", SystemTime::now());
        assert_eq!(scan.old_installers.len(), 2, "{scan:?}");
        assert_eq!(scan.old_bytes, 4096);
        assert_eq!(scan.lines[0], "시간대: Asia/Seoul");
        assert_eq!(scan.lines[1], "다운로드: 파일 4개, 폴더 1개, 석 달 넘은 설치 파일 2개(4KB)");
        assert!(first_job_words(&scan).contains("2 installer file(s)"));
        assert_eq!(human_bytes(6_657_000_000), "6.2GB");
    }
}
