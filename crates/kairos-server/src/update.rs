//! The optional "a newer version exists" notice.
//!
//! Nothing here runs unless the user sets `app.update_url`. With it empty (the default) no
//! request is ever made. With it set, once a day and on demand Kairos fetches a small JSON
//! manifest over HTTPS, checks it strictly, and remembers whether a newer version is named.
//! It never downloads or starts anything: the page only offers a button that opens the download
//! address in the system browser. The manifest is untrusted data: its text is shown as plain
//! text and its address must be a plain `https://` link.
//!
//! The manifest is `{"version": "1.2.3", "notes": "what changed", "download_url": "https://..."}`;
//! `notes` is optional.

use std::{
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{Mutex, PoisonError, RwLock},
    time::Duration,
};

use chrono::{DateTime, Utc};
use kairos_core::config::check_https_url;
use serde::{Deserialize, Serialize};

/// The most bytes of manifest that are read; a larger answer is refused.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// The most characters of release notes accepted.
pub const MAX_NOTES_CHARS: usize = 4000;
/// After a check (successful or not) the next scheduled one waits this long.
pub const CHECK_EVERY: chrono::Duration = chrono::Duration::hours(24);
/// A failed check (no network, bad manifest) is tried again sooner than a day later.
pub const RETRY_AFTER_FAILURE: chrono::Duration = chrono::Duration::hours(3);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// How often the background loop looks at the clock.
const LOOP_EVERY: Duration = Duration::from_secs(10 * 60);
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(45);

/// A newer version named by the manifest.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateOffer {
    pub version: String,
    /// Plain text; never markup.
    pub notes: String,
    /// An `https://` address, opened in the system browser on request.
    pub download_url: String,
}

/// What the settings page shows.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateStatus {
    /// `app.update_url` is set.
    pub configured: bool,
    /// `off` (no address), `unchecked`, `current`, `available` or `failed`.
    #[cfg_attr(
        test,
        ts(type = "\"off\" | \"unchecked\" | \"current\" | \"available\" | \"failed\"")
    )]
    pub state: &'static str,
    /// The running version.
    pub current: String,
    /// RFC 3339, when the last check ended.
    #[cfg_attr(test, ts(optional = nullable))]
    pub checked_at: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub latest: Option<UpdateOffer>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub error: Option<String>,
}

/// The outcome of the last check, kept in the data folder so a restart does not ask again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    /// The address the answer is for; a different address makes the record void.
    url: String,
    checked_at: DateTime<Utc>,
    #[serde(default)]
    offer: Option<UpdateOffer>,
    #[serde(default)]
    error: Option<String>,
}

// ---- the manifest ----

#[derive(Deserialize)]
struct RawManifest {
    version: String,
    #[serde(default)]
    notes: Option<String>,
    download_url: String,
}

/// Checks `body` as a manifest and says whether it names a version newer than `current`.
/// Errors are Korean sentences for the page.
pub fn parse_manifest(body: &[u8], current: &str) -> Result<Option<UpdateOffer>, String> {
    if body.len() > MAX_MANIFEST_BYTES {
        return Err("업데이트 정보 파일이 너무 큽니다.".to_owned());
    }
    let raw: RawManifest = serde_json::from_slice(body)
        .map_err(|_| "업데이트 정보 파일의 형식이 올바르지 않습니다.".to_owned())?;
    let version = raw.version.trim();
    if version.len() > 64 {
        return Err("업데이트 정보의 버전이 올바르지 않습니다.".to_owned());
    }
    let latest = semver::Version::parse(version)
        .map_err(|_| "업데이트 정보의 버전이 올바르지 않습니다.".to_owned())?;
    let current = semver::Version::parse(current)
        .map_err(|_| "현재 버전을 알 수 없어 비교하지 못했습니다.".to_owned())?;
    let download_url = raw.download_url.trim();
    if check_https_url(download_url).is_err() || reqwest::Url::parse(download_url).is_err() {
        return Err(
            "업데이트 정보의 내려받기 주소가 올바르지 않습니다 (https 주소만 허용).".to_owned()
        );
    }
    let notes = raw.notes.unwrap_or_default();
    if notes.chars().count() > MAX_NOTES_CHARS {
        return Err("업데이트 정보의 설명이 너무 깁니다.".to_owned());
    }
    // Plain text only: drop control characters other than line breaks and tabs.
    let notes: String = notes
        .chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect::<String>()
        .trim()
        .to_owned();
    if latest <= current {
        return Ok(None);
    }
    Ok(Some(UpdateOffer {
        version: latest.to_string(),
        notes,
        download_url: download_url.to_owned(),
    }))
}

// ---- fetching ----

type FetchFuture<'a> = Pin<Box<dyn Future<Output = Result<Vec<u8>, String>> + Send + 'a>>;

/// Gets the manifest bytes. Replaced in tests so no test touches the network.
pub trait ManifestFetcher: Send + Sync {
    fn fetch<'a>(&'a self, url: &'a str) -> FetchFuture<'a>;
}

/// The real fetcher: HTTPS only (redirects included), a short timeout, a size cap.
pub struct HttpsFetcher {
    allow_http: bool,
}

impl HttpsFetcher {
    pub fn new() -> Self {
        Self { allow_http: false }
    }

    /// Lets tests talk to a local server; never used by the program.
    #[cfg(test)]
    fn allowing_http() -> Self {
        Self { allow_http: true }
    }

    async fn get(&self, url: &str) -> Result<Vec<u8>, String> {
        let parsed =
            reqwest::Url::parse(url).map_err(|_| "주소가 올바르지 않습니다.".to_owned())?;
        if parsed.scheme() != "https" && !self.allow_http {
            return Err("https 주소만 쓸 수 있습니다.".to_owned());
        }
        let client = reqwest::Client::builder()
            .https_only(!self.allow_http)
            .redirect(reqwest::redirect::Policy::limited(3))
            .timeout(REQUEST_TIMEOUT)
            .user_agent(concat!("kairos/", env!("CARGO_PKG_VERSION"), " update-check"))
            .build()
            .map_err(|_| "연결을 준비하지 못했습니다.".to_owned())?;
        let mut response = client
            .get(parsed)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|error| describe_request_error(&error))?;
        if !response.status().is_success() {
            return Err(format!("서버가 {} 응답을 보냈습니다.", response.status().as_u16()));
        }
        if response.content_length().is_some_and(|len| len > MAX_MANIFEST_BYTES as u64) {
            return Err("업데이트 정보 파일이 너무 큽니다.".to_owned());
        }
        let mut body = Vec::new();
        while let Some(chunk) =
            response.chunk().await.map_err(|error| describe_request_error(&error))?
        {
            if body.len() + chunk.len() > MAX_MANIFEST_BYTES {
                return Err("업데이트 정보 파일이 너무 큽니다.".to_owned());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

impl Default for HttpsFetcher {
    fn default() -> Self {
        Self::new()
    }
}

fn describe_request_error(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "서버가 제때 응답하지 않았습니다.".to_owned()
    } else if error.is_connect() {
        "서버에 연결하지 못했습니다.".to_owned()
    } else if error.is_redirect() {
        "https가 아닌 곳으로 넘어가는 주소는 쓸 수 없습니다.".to_owned()
    } else {
        "업데이트 정보를 받지 못했습니다.".to_owned()
    }
}

impl ManifestFetcher for HttpsFetcher {
    fn fetch<'a>(&'a self, url: &'a str) -> FetchFuture<'a> {
        Box::pin(self.get(url))
    }
}

// ---- the service ----

/// The address, the last answer and the rules for when to ask again.
pub struct UpdateService {
    url: RwLock<String>,
    record: Mutex<Option<Record>>,
    file: Option<PathBuf>,
    fetcher: Box<dyn ManifestFetcher>,
    current: String,
    /// One check at a time.
    running: tokio::sync::Mutex<()>,
}

impl UpdateService {
    /// `file` keeps the last answer between runs; `current` is the running version.
    pub fn new(file: Option<PathBuf>, fetcher: Box<dyn ManifestFetcher>, current: &str) -> Self {
        let record = file
            .as_ref()
            .and_then(|path| std::fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice::<Record>(&bytes).ok());
        Self {
            url: RwLock::default(),
            record: Mutex::new(record),
            file,
            fetcher,
            current: current.to_owned(),
            running: tokio::sync::Mutex::new(()),
        }
    }

    /// The service for a running server: the real fetcher, the answer kept in the data folder.
    pub fn standard(data_dir: &std::path::Path) -> Self {
        Self::new(
            Some(data_dir.join("update-check.json")),
            Box::new(HttpsFetcher::new()),
            kairos_core::VERSION,
        )
    }

    /// Sets the address to check (empty turns the check off).
    pub fn set_url(&self, url: &str) {
        *self.url.write().unwrap_or_else(PoisonError::into_inner) = url.trim().to_owned();
    }

    fn url(&self) -> String {
        self.url.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// The saved answer, when it belongs to the current address.
    fn record(&self) -> Option<Record> {
        let url = self.url();
        self.record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .filter(|record| record.url == url)
    }

    pub fn status(&self) -> UpdateStatus {
        let url = self.url();
        let current = self.current.clone();
        if url.is_empty() {
            return UpdateStatus {
                configured: false,
                state: "off",
                current,
                checked_at: None,
                latest: None,
                error: None,
            };
        }
        match self.record() {
            None => UpdateStatus {
                configured: true,
                state: "unchecked",
                current,
                checked_at: None,
                latest: None,
                error: None,
            },
            Some(record) => UpdateStatus {
                configured: true,
                state: match (&record.offer, &record.error) {
                    (_, Some(_)) => "failed",
                    (Some(_), None) => "available",
                    (None, None) => "current",
                },
                current,
                checked_at: Some(record.checked_at.to_rfc3339()),
                latest: record.offer,
                error: record.error,
            },
        }
    }

    /// The newer version found by the last check, if any.
    pub fn offer(&self) -> Option<UpdateOffer> {
        if self.url().is_empty() {
            return None;
        }
        self.record().and_then(|record| record.offer)
    }

    /// Whether a scheduled check is due: an address is set and the last one is old enough.
    pub fn due(&self, now: DateTime<Utc>) -> bool {
        if self.url().is_empty() {
            return false;
        }
        match self.record() {
            None => true,
            Some(record) => {
                let wait = if record.error.is_some() { RETRY_AFTER_FAILURE } else { CHECK_EVERY };
                now - record.checked_at >= wait
            }
        }
    }

    /// Fetches and checks the manifest now (also the "check now" button, which ignores the
    /// daily limit). With no address set nothing is requested.
    pub async fn check(&self, now: DateTime<Utc>) -> UpdateStatus {
        let url = self.url();
        if url.is_empty() {
            return self.status();
        }
        let _one_at_a_time = self.running.lock().await;
        let outcome = match check_https_url(&url) {
            Err(message) => Err(message.to_owned()),
            Ok(()) => match self.fetcher.fetch(&url).await {
                Ok(body) => parse_manifest(&body, &self.current),
                Err(message) => Err(message),
            },
        };
        if let Err(message) = &outcome {
            tracing::info!(error = %message, "update check failed");
        }
        let (offer, error) = match outcome {
            Ok(offer) => (offer, None),
            Err(message) => (None, Some(message)),
        };
        let record = Record { url: url.clone(), checked_at: now, offer, error };
        self.save(&record);
        // The address may have changed while the request ran; then the answer is for the old one.
        *self.record.lock().unwrap_or_else(PoisonError::into_inner) = Some(record);
        self.status()
    }

    fn save(&self, record: &Record) {
        let Some(path) = &self.file else { return };
        let written = serde_json::to_vec_pretty(record)
            .map_err(std::io::Error::other)
            .and_then(|bytes| std::fs::write(path, bytes));
        if let Err(error) = written {
            tracing::warn!(%error, "cannot save the update check result");
        }
    }
}

/// Looks at the clock every few minutes and checks when one is due. Does nothing while no
/// address is set.
pub fn spawn_loop(state: crate::AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_AFTER).await;
        loop {
            let service = state.update();
            let now = Utc::now();
            if service.due(now) {
                service.check(now).await;
            }
            tokio::time::sleep(LOOP_EVERY).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use axum::{Router, body::Body, routing::get};
    use chrono::TimeZone;
    use kairos_core::config::MAX_URL_LEN;

    use super::*;

    const GOOD: &str =
        r#"{"version":"1.2.0","notes":"Fixes","download_url":"https://example.com/kairos"}"#;

    fn manifest(version: &str) -> String {
        format!(r#"{{"version":"{version}","notes":"n","download_url":"https://example.com/d"}}"#)
    }

    /// Returns a fixed answer and counts its calls.
    struct Fake {
        answer: Mutex<Result<Vec<u8>, String>>,
        calls: Arc<AtomicUsize>,
    }

    impl Fake {
        fn serving(body: &str) -> (Box<dyn ManifestFetcher>, Arc<AtomicUsize>) {
            let calls = Arc::new(AtomicUsize::new(0));
            let fake =
                Self { answer: Mutex::new(Ok(body.as_bytes().to_vec())), calls: calls.clone() };
            (Box::new(fake), calls)
        }

        fn failing(message: &str) -> (Box<dyn ManifestFetcher>, Arc<AtomicUsize>) {
            let calls = Arc::new(AtomicUsize::new(0));
            let fake = Self { answer: Mutex::new(Err(message.to_owned())), calls: calls.clone() };
            (Box::new(fake), calls)
        }
    }

    impl ManifestFetcher for Fake {
        fn fetch<'a>(&'a self, _url: &'a str) -> FetchFuture<'a> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let answer = self.answer.lock().expect("lock").clone();
            Box::pin(async move { answer })
        }
    }

    fn at(hours: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).single().expect("date")
            + chrono::Duration::hours(hours)
    }

    fn service_for(body: &str) -> (UpdateService, Arc<AtomicUsize>) {
        let (fetcher, calls) = Fake::serving(body);
        let service = UpdateService::new(None, fetcher, "1.0.0");
        service.set_url("https://example.com/latest.json");
        (service, calls)
    }

    #[test]
    fn a_newer_version_is_offered_with_plain_notes() {
        let offer = parse_manifest(GOOD.as_bytes(), "1.0.0").expect("valid").expect("newer");
        assert_eq!(offer.version, "1.2.0");
        assert_eq!(offer.notes, "Fixes");
        assert_eq!(offer.download_url, "https://example.com/kairos");
        // Notes are data: markup stays as text, control characters go.
        let body = r#"{"version":"2.0.0","notes":"<b>hi</b>\u0007\nline","download_url":"https://e.com/x"}"#;
        let offer = parse_manifest(body.as_bytes(), "1.0.0").expect("valid").expect("newer");
        assert_eq!(offer.notes, "<b>hi</b>\nline");
        // Notes may be left out.
        let body = r#"{"version":"2.0.0","download_url":"https://e.com/x"}"#;
        assert_eq!(parse_manifest(body.as_bytes(), "1.0.0").expect("ok").expect("newer").notes, "");
    }

    #[test]
    fn the_same_or_an_older_version_is_not_offered() {
        for version in ["1.0.0", "0.9.9", "1.0.0-rc.1", "0.0.1"] {
            assert_eq!(
                parse_manifest(manifest(version).as_bytes(), "1.0.0"),
                Ok(None),
                "{version}"
            );
        }
        // A pre-release of the next version is newer than the release before it.
        assert!(
            parse_manifest(manifest("1.1.0-beta.1").as_bytes(), "1.0.0").expect("ok").is_some()
        );
        // And a final release is newer than its own pre-release.
        assert!(parse_manifest(manifest("1.0.0").as_bytes(), "1.0.0-rc.1").expect("ok").is_some());
    }

    #[test]
    fn malformed_manifests_are_refused() {
        let bad: &[&str] = &[
            "",
            "not json",
            "[]",
            "{}",
            r#"{"version":"1.2.0"}"#,
            r#"{"download_url":"https://example.com/x"}"#,
            r#"{"version":"latest","download_url":"https://example.com/x"}"#,
            r#"{"version":"1.2","download_url":"https://example.com/x"}"#,
            r#"{"version":120,"download_url":"https://example.com/x"}"#,
            r#"{"version":"1.2.0","notes":5,"download_url":"https://example.com/x"}"#,
            r#"{"version":"1.2.0","download_url":"http://example.com/x"}"#,
            r#"{"version":"1.2.0","download_url":"javascript:alert(1)"}"#,
            r#"{"version":"1.2.0","download_url":"file:///c:/windows/system32/calc.exe"}"#,
            r#"{"version":"1.2.0","download_url":"https://user:pw@example.com/x"}"#,
            r#"{"version":"1.2.0","download_url":"https://example.com/a b"}"#,
            r#"{"version":"1.2.0","download_url":""}"#,
        ];
        for body in bad {
            assert!(parse_manifest(body.as_bytes(), "1.0.0").is_err(), "{body}");
        }
    }

    #[test]
    fn oversized_manifests_and_notes_are_refused() {
        let big = format!(
            r#"{{"version":"2.0.0","notes":"{}","download_url":"https://e.com/x"}}"#,
            "a".repeat(MAX_MANIFEST_BYTES)
        );
        assert!(parse_manifest(big.as_bytes(), "1.0.0").is_err());
        let long_notes = format!(
            r#"{{"version":"2.0.0","notes":"{}","download_url":"https://e.com/x"}}"#,
            "a".repeat(MAX_NOTES_CHARS + 1)
        );
        assert!(parse_manifest(long_notes.as_bytes(), "1.0.0").is_err());
        let ok = format!(
            r#"{{"version":"2.0.0","notes":"{}","download_url":"https://e.com/x"}}"#,
            "a".repeat(MAX_NOTES_CHARS)
        );
        assert!(parse_manifest(ok.as_bytes(), "1.0.0").expect("fits").is_some());
        let long_url = format!(
            r#"{{"version":"2.0.0","download_url":"https://e.com/{}"}}"#,
            "a".repeat(MAX_URL_LEN)
        );
        assert!(parse_manifest(long_url.as_bytes(), "1.0.0").is_err());
    }

    #[tokio::test]
    async fn without_an_address_nothing_is_requested() {
        let (fetcher, calls) = Fake::serving(GOOD);
        let service = UpdateService::new(None, fetcher, "1.0.0");
        assert!(!service.due(at(0)));
        let status = service.check(at(0)).await;
        assert_eq!(status.state, "off");
        assert!(!status.configured);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        service.set_url("   ");
        assert!(!service.due(at(1000)));
        service.check(at(1000)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_non_https_address_is_never_requested() {
        let (fetcher, calls) = Fake::serving(GOOD);
        let service = UpdateService::new(None, fetcher, "1.0.0");
        service.set_url("http://example.com/latest.json");
        let status = service.check(at(0)).await;
        assert_eq!(status.state, "failed");
        assert!(status.error.is_some());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_check_reports_available_current_or_failed() {
        let (service, calls) = service_for(GOOD);
        assert_eq!(service.status().state, "unchecked");
        let status = service.check(at(0)).await;
        assert_eq!(status.state, "available");
        assert_eq!(status.latest.as_ref().map(|o| o.version.as_str()), Some("1.2.0"));
        assert_eq!(service.offer().map(|o| o.version), Some("1.2.0".to_owned()));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let (service_old, _) = service_for(&manifest("0.5.0"));
        let status = service_old.check(at(0)).await;
        assert_eq!(status.state, "current");
        assert!(status.latest.is_none() && status.error.is_none() && status.checked_at.is_some());
        assert!(service_old.offer().is_none());

        let (fetcher, _) = Fake::failing("서버에 연결하지 못했습니다.");
        let failing = UpdateService::new(None, fetcher, "1.0.0");
        failing.set_url("https://example.com/latest.json");
        let status = failing.check(at(0)).await;
        assert_eq!(status.state, "failed");
        assert_eq!(status.error.as_deref(), Some("서버에 연결하지 못했습니다."));
    }

    #[tokio::test]
    async fn scheduled_checks_wait_a_day_but_the_button_does_not() {
        let (service, calls) = service_for(GOOD);
        assert!(service.due(at(0)), "never checked");
        service.check(at(0)).await;
        assert!(!service.due(at(1)));
        assert!(!service.due(at(23)));
        assert!(service.due(at(24)));
        // On demand ignores the limit.
        service.check(at(2)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(!service.due(at(25)), "the on-demand check restarted the day");
        assert!(service.due(at(26)));
    }

    #[tokio::test]
    async fn a_failed_check_is_retried_sooner() {
        let (fetcher, _) = Fake::failing("x");
        let service = UpdateService::new(None, fetcher, "1.0.0");
        service.set_url("https://example.com/latest.json");
        service.check(at(0)).await;
        assert!(!service.due(at(2)));
        assert!(service.due(at(3)));
    }

    #[tokio::test]
    async fn a_new_address_voids_the_old_answer() {
        let (service, _) = service_for(GOOD);
        service.check(at(0)).await;
        assert_eq!(service.status().state, "available");
        service.set_url("https://other.example.org/latest.json");
        assert_eq!(service.status().state, "unchecked");
        assert!(service.offer().is_none());
        assert!(service.due(at(1)));
        service.set_url("");
        assert_eq!(service.status().state, "off");
        assert!(service.offer().is_none());
    }

    #[tokio::test]
    async fn the_answer_survives_a_restart() {
        let dir = tempfile::tempdir().expect("dir");
        let file = dir.path().join("update-check.json");
        let (fetcher, _) = Fake::serving(GOOD);
        let first = UpdateService::new(Some(file.clone()), fetcher, "1.0.0");
        first.set_url("https://example.com/latest.json");
        first.check(at(0)).await;

        let (fetcher, calls) = Fake::serving(GOOD);
        let second = UpdateService::new(Some(file), fetcher, "1.0.0");
        second.set_url("https://example.com/latest.json");
        assert_eq!(second.status().state, "available");
        assert!(!second.due(at(5)), "the daily limit holds across restarts");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    // ---- the real fetcher, against a local server ----

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn the_fetcher_reads_a_small_answer_and_refuses_big_or_failing_ones() {
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let router = Router::new()
            .route(
                "/ok.json",
                get(move || {
                    counted.fetch_add(1, Ordering::SeqCst);
                    async { GOOD }
                }),
            )
            .route("/big.json", get(|| async { "a".repeat(MAX_MANIFEST_BYTES + 1) }))
            .route(
                "/stream.json",
                get(|| async {
                    // No content length: the cap must hold while reading.
                    let chunks = (0..70).map(|_| Ok::<_, std::io::Error>(vec![b'a'; 1024]));
                    Body::from_stream(futures_util::stream::iter(chunks))
                }),
            )
            .route("/gone.json", get(|| async { (axum::http::StatusCode::NOT_FOUND, "no") }));
        let base = serve(router).await;
        let fetcher = HttpsFetcher::allowing_http();
        assert_eq!(
            fetcher.fetch(&format!("{base}/ok.json")).await.expect("served"),
            GOOD.as_bytes()
        );
        for path in ["big.json", "stream.json", "gone.json"] {
            assert!(fetcher.fetch(&format!("{base}/{path}")).await.is_err(), "{path}");
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn the_real_fetcher_refuses_http_without_connecting() {
        let hits = Arc::new(AtomicUsize::new(0));
        let counted = hits.clone();
        let base = serve(Router::new().route(
            "/ok.json",
            get(move || {
                counted.fetch_add(1, Ordering::SeqCst);
                async { GOOD }
            }),
        ))
        .await;
        let result = HttpsFetcher::new().fetch(&format!("{base}/ok.json")).await;
        assert!(result.is_err());
        assert_eq!(hits.load(Ordering::SeqCst), 0);
    }
}
