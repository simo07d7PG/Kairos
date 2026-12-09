//! Updates of the app itself, from the GitHub releases of Kairos (tauri-plugin-updater).
//!
//! A release carries the NSIS setup program, its minisign signature and `latest.json`
//! (`docs/RELEASING.md`). The public key that checks the signature is built in from
//! `KAIROS_UPDATER_PUBKEY`; a build without it (a local one, or one made before the owner set the
//! key up) cannot update itself and says so, and the plugin is not even registered.
//!
//! Nothing is installed without the owner's click. The setup program is downloaded and verified,
//! the app quits the way the tray's quit does (tasks stop and resume later, the server stops),
//! and only then the installer starts, in passive mode: a progress window, no questions. It
//! replaces `Kairos.exe` and the bundled `kairos-cli.exe` and starts Kairos again.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use kairos_server::{UpdateRefusal, UpdateState, UpdateStatus};
use tauri::{AppHandle, Runtime, plugin::TauriPlugin};
use tauri_plugin_updater::{Update, UpdaterExt as _};

/// Where releases announce themselves. `latest` is the newest release that is neither a draft
/// nor a pre-release; GitHub answers 404 while there is none.
pub const ENDPOINT: &str =
    "https://github.com/simo07d7PG/Kairos/releases/latest/download/latest.json";

/// The public half of the key that signs releases, set by CI when it builds the app.
const BUILD_PUBKEY: Option<&str> = option_env!("KAIROS_UPDATER_PUBKEY");

/// The first automatic check waits for the start to settle.
const FIRST_CHECK: Duration = Duration::from_secs(60);
const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// After a failed check (offline, GitHub down) the next one comes sooner.
const RETRY_AFTER: Duration = Duration::from_secs(3 * 60 * 60);
/// How often the schedule looks at the clock and the setting. Sleeping through a suspended PC is
/// fine: the next tick compares wall-clock times.
const TICK: Duration = Duration::from_secs(10 * 60);
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// The whole download; a stalled one must not stay "downloading" forever.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// Long enough for the page to show that the installer is about to start.
const QUIT_DELAY: Duration = Duration::from_millis(1500);
/// Release notes are cut to this many characters.
const NOTES_MAX: usize = 1200;
/// Written in the data folder just before the installer starts: the version it installs. The next
/// start shows the window even when started hidden (the installer passes the old arguments on),
/// and tells when the version did not change.
const MARKER_FILE: &str = "update-pending";

const CHECK_FAILED: &str = "업데이트를 확인하지 못했어요. 인터넷 연결을 확인해 주세요.";
const DOWNLOAD_FAILED: &str =
    "새 버전을 내려받지 못했어요. 인터넷 연결을 확인하고 다시 눌러 주세요.";
const SIGNATURE_FAILED: &str = "받은 파일의 서명이 맞지 않아 설치하지 않았어요.";
const NOT_FINISHED: &str = "지난번 업데이트를 마치지 못했어요. 다시 확인해 주세요.";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The key built into this app, if any.
fn pubkey() -> Option<&'static str> {
    BUILD_PUBKEY.map(str::trim).filter(|key| !key.is_empty())
}

/// The plugin's settings. Tauri reads them from the app's configuration and the plugin refuses to
/// start without them, so they are put there from code rather than committed with the key.
fn plugin_config(pubkey: &str) -> serde_json::Value {
    serde_json::json!({
        "pubkey": pubkey,
        "endpoints": [ENDPOINT],
        // The signature must name the announced version, so an older signed setup program
        // cannot be passed off as a newer one.
        "requireSignedVersion": true,
        "windows": { "installMode": "passive" },
    })
}

/// The updater plugin, when this build can update itself (on Windows, with the key built in).
/// Its settings go into `context` first.
pub fn plugin<R: Runtime>(
    context: &mut tauri::Context<R>,
) -> Option<TauriPlugin<R, tauri_plugin_updater::Config>> {
    let key = pubkey().filter(|_| cfg!(windows))?;
    context.config_mut().plugins.0.insert("updater".to_owned(), plugin_config(key));
    Some(tauri_plugin_updater::Builder::new().build())
}

/// What the previous run left before handing over to the installer.
pub struct Handover {
    /// The version the installer was to install.
    version: String,
    /// Why the installer could not start, when it could not.
    error: Option<String>,
}

/// Reads and removes the handover note; `Some` when the last run ended in an update.
pub fn take_handover(data_dir: &Path) -> Option<Handover> {
    let path = data_dir.join(MARKER_FILE);
    let text = fs::read_to_string(&path).ok()?;
    if let Err(error) = fs::remove_file(&path) {
        tracing::warn!(%error, "cannot remove the update note");
    }
    let mut lines = text.lines();
    let version = lines.next().unwrap_or_default().trim().to_owned();
    let error = lines.next().map(|line| line.trim().to_owned()).filter(|line| !line.is_empty());
    Some(Handover { version, error })
}

/// A downloaded and verified update, waiting for the app to stop.
pub struct Ready {
    update: Update,
    bytes: Vec<u8>,
    marker: Option<PathBuf>,
}

impl Ready {
    pub fn version(&self) -> &str {
        &self.update.version
    }

    /// Starts the installer and ends the process. Comes back only when the installer could not be
    /// started; the note in the data folder then says why, for the next start (logging has
    /// already stopped), and Kairos starts again rather than vanishing.
    pub fn install(self) {
        let Err(error) = self.update.install(&self.bytes) else { return };
        if let Some(marker) = &self.marker {
            let _ = fs::write(marker, format!("{}\n{error}\n", self.update.version));
        }
        if let Ok(program) = std::env::current_exe() {
            let _ = std::process::Command::new(program).spawn();
        }
    }
}

#[derive(Default)]
struct Inner {
    status: UpdateStatus,
    /// The update the last check found.
    found: Option<Update>,
    ready: Option<Ready>,
    /// When the last check ended, and whether it failed.
    last: Option<(SystemTime, bool)>,
}

/// The app's update state for the whole run.
pub struct Updater {
    app: AppHandle,
    /// The plugin is registered: this build can update itself.
    supported: bool,
    auto: AtomicBool,
    marker: Option<PathBuf>,
    inner: Mutex<Inner>,
}

impl Updater {
    pub fn new(
        app: AppHandle,
        supported: bool,
        data_dir: Option<&Path>,
        handover: Option<Handover>,
    ) -> Self {
        let mut status = UpdateStatus {
            supported,
            current: kairos_core::VERSION.to_owned(),
            ..UpdateStatus::default()
        };
        if let Some(handover) = handover {
            if handover.version == kairos_core::VERSION {
                tracing::info!(version = handover.version, "updated");
            } else {
                tracing::warn!(
                    wanted = handover.version,
                    running = kairos_core::VERSION,
                    error = handover.error.as_deref().unwrap_or("none recorded"),
                    "the last update did not finish"
                );
                status.error = Some(NOT_FINISHED.to_owned());
            }
        }
        Self {
            app,
            supported,
            auto: AtomicBool::new(true),
            marker: data_dir.map(|dir| dir.join(MARKER_FILE)),
            inner: Mutex::new(Inner { status, ..Inner::default() }),
        }
    }

    pub fn status(&self) -> UpdateStatus {
        lock(&self.inner).status.clone()
    }

    /// `app.update_check`; read at every tick of the schedule.
    pub fn set_auto(&self, on: bool) {
        self.auto.store(on, Ordering::Relaxed);
    }

    /// The automatic checks: a minute after the start, then once a day (sooner after a failure).
    pub fn start(self: &Arc<Self>) {
        if !self.supported {
            return;
        }
        let updater = self.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(FIRST_CHECK).await;
            loop {
                let due = updater.auto.load(Ordering::Relaxed)
                    && is_due(lock(&updater.inner).last, SystemTime::now());
                if due && updater.begin_check() {
                    updater.run_check().await;
                }
                tokio::time::sleep(TICK).await;
            }
        });
    }

    pub fn check(self: &Arc<Self>) -> Result<(), UpdateRefusal> {
        if !self.supported {
            return Err(UpdateRefusal::Unsupported);
        }
        if self.begin_check() {
            let updater = self.clone();
            tauri::async_runtime::spawn(async move { updater.run_check().await });
        }
        Ok(())
    }

    /// Marks a check as started; false while a check, a download or the handover is under way.
    fn begin_check(&self) -> bool {
        let mut inner = lock(&self.inner);
        if matches!(
            inner.status.state,
            UpdateState::Checking | UpdateState::Downloading | UpdateState::Installing
        ) {
            return false;
        }
        inner.status.state = UpdateState::Checking;
        true
    }

    async fn run_check(&self) {
        let result = self.find().await;
        let now = SystemTime::now();
        let mut inner = lock(&self.inner);
        inner.status.checked_at = Some(chrono::DateTime::<chrono::Utc>::from(now).to_rfc3339());
        match result {
            Ok(Some(update)) => {
                tracing::info!(version = update.version, "update available");
                inner.status.state = UpdateState::Available;
                inner.status.latest = Some(update.version.clone());
                inner.status.notes = update.body.as_deref().and_then(plain_notes);
                inner.status.error = None;
                inner.found = Some(update);
                inner.last = Some((now, false));
            }
            Ok(None) => {
                inner.status.state = UpdateState::UpToDate;
                inner.status.latest = None;
                inner.status.notes = None;
                inner.status.error = None;
                inner.found = None;
                inner.last = Some((now, false));
            }
            Err(error) => {
                tracing::warn!(%error, "update check failed");
                // An update found earlier can still be installed.
                inner.status.state =
                    if inner.found.is_some() { UpdateState::Available } else { UpdateState::Error };
                inner.status.error = Some(CHECK_FAILED.to_owned());
                inner.last = Some((now, true));
            }
        }
    }

    async fn find(&self) -> tauri_plugin_updater::Result<Option<Update>> {
        let updater = self
            .app
            .updater_builder()
            .timeout(CHECK_TIMEOUT)
            // By the time the installer starts the app has already shut down on its own path
            // (`Ready::install` runs after the event loop), so there is nothing left to clean up.
            .on_before_exit(|| {})
            .build()?;
        match updater.check().await {
            // GitHub answers 404 while there is no release: nothing newer.
            Err(tauri_plugin_updater::Error::ReleaseNotFound) => Ok(None),
            other => other,
        }
    }

    /// Starts the download of the update found; `quit` ends the app once it is verified.
    pub fn install(
        self: &Arc<Self>,
        quit: impl FnOnce() + Send + 'static,
    ) -> Result<(), UpdateRefusal> {
        if !self.supported {
            return Err(UpdateRefusal::Unsupported);
        }
        let update = {
            let mut inner = lock(&self.inner);
            match inner.status.state {
                UpdateState::Downloading | UpdateState::Installing => return Ok(()),
                // A check under way may replace what it found; install what is known now.
                _ => {}
            }
            let Some(update) = inner.found.clone() else {
                return Err(UpdateRefusal::NothingToInstall);
            };
            inner.status.state = UpdateState::Downloading;
            inner.status.progress = None;
            inner.status.error = None;
            update
        };
        let updater = self.clone();
        tauri::async_runtime::spawn(async move { updater.download(update, quit).await });
        Ok(())
    }

    async fn download(&self, mut update: Update, quit: impl FnOnce()) {
        update.timeout = Some(DOWNLOAD_TIMEOUT);
        let mut received: u64 = 0;
        let progress = |chunk: usize, total: Option<u64>| {
            received = received.saturating_add(chunk as u64);
            lock(&self.inner).status.progress = percent(received, total);
        };
        // `download` checks the signature against the built-in key before it returns the bytes.
        match update.download(progress, || {}).await {
            Ok(bytes) => {
                tracing::info!(version = update.version, "update downloaded and verified");
                if let Some(marker) = &self.marker
                    && let Err(error) = fs::write(marker, format!("{}\n", update.version))
                {
                    tracing::warn!(%error, "cannot write the update note");
                }
                {
                    let mut inner = lock(&self.inner);
                    inner.status.state = UpdateState::Installing;
                    inner.status.progress = Some(100);
                    inner.ready = Some(Ready { update, bytes, marker: self.marker.clone() });
                }
                tokio::time::sleep(QUIT_DELAY).await;
                quit();
            }
            Err(error) => {
                tracing::warn!(%error, "update download failed");
                let mut inner = lock(&self.inner);
                inner.status.state = UpdateState::Available;
                inner.status.progress = None;
                inner.status.error = Some(download_error(&error).to_owned());
            }
        }
    }

    /// The verified update, once the app has decided to install it.
    pub fn take_ready(&self) -> Option<Ready> {
        lock(&self.inner).ready.take()
    }
}

/// Whether the schedule should check now, given when the last check ended and whether it failed.
fn is_due(last: Option<(SystemTime, bool)>, now: SystemTime) -> bool {
    let Some((at, failed)) = last else { return true };
    let wait = if failed { RETRY_AFTER } else { CHECK_EVERY };
    match now.duration_since(at) {
        Ok(elapsed) => elapsed >= wait,
        // The clock was set back past the last check; checking once puts things right.
        Err(_) => true,
    }
}

fn percent(received: u64, total: Option<u64>) -> Option<u8> {
    let total = total.filter(|total| *total > 0)?;
    let share = received.min(total).saturating_mul(100) / total;
    u8::try_from(share).ok()
}

/// Release notes for the page: plain text without control characters, cut to a readable length.
fn plain_notes(text: &str) -> Option<String> {
    let clean: String = text
        .replace("\r\n", "\n")
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect();
    let clean = clean.trim();
    if clean.is_empty() {
        return None;
    }
    if clean.chars().count() <= NOTES_MAX {
        return Some(clean.to_owned());
    }
    let cut: String = clean.chars().take(NOTES_MAX).collect();
    Some(format!("{}…", cut.trim_end()))
}

fn download_error(error: &tauri_plugin_updater::Error) -> &'static str {
    use tauri_plugin_updater::Error;
    match error {
        Error::Minisign(_)
        | Error::Base64(_)
        | Error::SignatureUtf8(_)
        | Error::SignedVersionMismatch { .. }
        | Error::MissingSignedVersion => SIGNATURE_FAILED,
        _ => DOWNLOAD_FAILED,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plugin_settings_parse_and_ask_for_a_passive_install_from_github() {
        let value = plugin_config("dGVzdA==");
        let config: tauri_plugin_updater::Config =
            serde_json::from_value(value.clone()).expect("the plugin accepts its settings");
        assert_eq!(config.pubkey, "dGVzdA==");
        assert_eq!(config.endpoints.len(), 1);
        assert_eq!(config.endpoints[0].as_str(), ENDPOINT);
        assert!(config.require_signed_version);
        assert!(!config.allow_downgrades && !config.dangerous_insecure_transport_protocol);
        let windows = config.windows.expect("windows settings");
        assert_eq!(windows.install_mode.to_string(), "passive");
        // `/P` passive, and the plugin adds `/R` (start again) for every mode but basicUi.
        assert_eq!(windows.install_mode.nsis_args(), ["/P"]);
        assert_eq!(value["windows"]["installMode"], "passive");
    }

    #[test]
    fn checks_come_a_day_apart_and_sooner_after_a_failure() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        assert!(is_due(None, start), "the first check is always due");
        let hours = |h: u64| start + Duration::from_secs(h * 60 * 60);
        assert!(!is_due(Some((start, false)), hours(23)));
        assert!(is_due(Some((start, false)), hours(24)));
        assert!(!is_due(Some((start, true)), hours(2)));
        assert!(is_due(Some((start, true)), hours(3)));
        assert!(is_due(Some((hours(5), false)), start), "a clock set back does not stop checks");
    }

    #[test]
    fn progress_is_a_percent_only_when_the_size_is_known() {
        assert_eq!(percent(50, Some(200)), Some(25));
        assert_eq!(percent(200, Some(200)), Some(100));
        assert_eq!(percent(300, Some(200)), Some(100), "never past 100");
        assert_eq!(percent(50, None), None);
        assert_eq!(percent(50, Some(0)), None);
    }

    #[test]
    fn release_notes_are_plain_short_text() {
        assert_eq!(plain_notes("  \r\n "), None);
        assert_eq!(plain_notes("고친 점\r\n- 하나\u{7}"), Some("고친 점\n- 하나".to_owned()));
        let long = "가".repeat(NOTES_MAX + 10);
        let cut = plain_notes(&long).expect("notes");
        assert_eq!(cut.chars().count(), NOTES_MAX + 1);
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn the_handover_note_is_read_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        assert!(take_handover(dir.path()).is_none());
        fs::write(dir.path().join(MARKER_FILE), "0.2.0\nShellExecute failed\n").expect("write");
        let note = take_handover(dir.path()).expect("note");
        assert_eq!(note.version, "0.2.0");
        assert_eq!(note.error.as_deref(), Some("ShellExecute failed"));
        assert!(take_handover(dir.path()).is_none(), "removed after reading");
        fs::write(dir.path().join(MARKER_FILE), "0.2.0\n").expect("write");
        assert!(take_handover(dir.path()).expect("note").error.is_none());
    }

    #[test]
    fn a_failed_signature_is_told_apart_from_a_failed_download() {
        use tauri_plugin_updater::Error;
        assert_eq!(download_error(&Error::MissingSignedVersion), SIGNATURE_FAILED);
        let mismatch = Error::SignedVersionMismatch {
            signed: "0.1.0".to_owned(),
            announced: "0.2.0".to_owned(),
        };
        assert_eq!(download_error(&mismatch), SIGNATURE_FAILED);
        assert_eq!(download_error(&Error::Network("503".to_owned())), DOWNLOAD_FAILED);
    }
}
