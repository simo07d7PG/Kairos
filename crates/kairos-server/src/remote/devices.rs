//! Paired devices, the one-time pairing code, and the audit log of what devices did.
//!
//! A device token is `<id>.<secret>`: the secret is random, shown to the phone once (it
//! lives in an HttpOnly cookie) and kept on the PC only as a SHA-256 hash.

use std::{
    collections::HashMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use chrono::SecondsFormat;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::{constant_time_eq, start::random_hex};

const DEVICES_FILE: &str = "devices.json";
const AUDIT_FILE: &str = "audit.jsonl";
const AUDIT_MAX_BYTES: u64 = 256 * 1024;
/// Paired devices at most; a pairing code beyond that is refused.
pub(crate) const MAX_DEVICES: usize = 20;
/// How long a pairing code works.
pub(crate) const PAIRING_TTL: Duration = Duration::from_secs(5 * 60);
/// Wrong codes after which the code is thrown away, whoever typed them.
const PAIRING_MAX_FAILURES: u32 = 10;
/// `last_seen` reaches the disk at most this often.
const SEEN_WRITE_EVERY: Duration = Duration::from_secs(300);

fn now_text() -> String {
    chrono::Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn hash_secret(secret: &str) -> String {
    Sha256::digest(secret.as_bytes()).iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The CSRF value for a device: derived from its secret, so the server stores nothing more.
/// The page learns it from `GET /api/session` and sends it back in `X-Kairos-CSRF`.
pub(crate) fn csrf_for(secret: &str) -> String {
    let digest = Sha256::digest(format!("kairos-csrf:{secret}").as_bytes());
    digest.iter().take(16).map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Stored {
    id: String,
    name: String,
    /// SHA-256 of the secret, hex.
    token_hash: String,
    created: String,
    #[serde(default)]
    last_seen: Option<String>,
    #[serde(default)]
    last_addr: Option<String>,
}

/// What the PC screen shows about a device.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DeviceView {
    pub id: String,
    pub name: String,
    /// RFC 3339.
    pub created: String,
    /// RFC 3339.
    #[cfg_attr(test, ts(optional = nullable))]
    pub last_seen: Option<String>,
    #[cfg_attr(test, ts(optional = nullable))]
    pub last_addr: Option<String>,
}

impl From<&Stored> for DeviceView {
    fn from(device: &Stored) -> Self {
        Self {
            id: device.id.clone(),
            name: device.name.clone(),
            created: device.created.clone(),
            last_seen: device.last_seen.clone(),
            last_addr: device.last_addr.clone(),
        }
    }
}

/// A device that authenticated.
#[derive(Debug, Clone)]
pub(crate) struct Authenticated {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) csrf: String,
}

#[derive(Default)]
struct Inner {
    devices: Vec<Stored>,
    /// When `last_seen` was last written to the file, per device.
    written: HashMap<String, Instant>,
    /// One signal per device; sending `true` closes its open streams.
    signals: HashMap<String, watch::Sender<bool>>,
}

/// The paired devices, kept in a file in the remote folder.
pub(crate) struct Devices {
    path: PathBuf,
    inner: Mutex<Inner>,
}

/// A fresh device token: what goes into the cookie.
#[derive(Debug)]
pub(crate) struct NewDevice {
    pub(crate) view: DeviceView,
    /// `<id>.<secret>`
    pub(crate) token: String,
    pub(crate) csrf: String,
}

/// A name with control characters removed and at most 40 characters; empty if nothing is left.
pub(crate) fn clean_name(text: &str) -> String {
    let kept: String = text.chars().filter(|c| !c.is_control()).collect();
    kept.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(40).collect()
}

/// A guess at what the device is, from its browser's user agent, for the default name.
pub(crate) fn default_name(user_agent: &str) -> &'static str {
    let ua = user_agent;
    if ua.contains("iPhone") {
        "iPhone"
    } else if ua.contains("iPad") {
        "iPad"
    } else if ua.contains("Android") {
        "Android 기기"
    } else if ua.contains("Windows") {
        "Windows PC"
    } else if ua.contains("Macintosh") {
        "Mac"
    } else {
        "새 기기"
    }
}

impl Devices {
    pub(crate) fn open(dir: &Path) -> Self {
        let path = dir.join(DEVICES_FILE);
        let devices = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Vec<Stored>>(&text).ok())
            .unwrap_or_default();
        Self { path, inner: Mutex::new(Inner { devices, ..Inner::default() }) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self, inner: &Inner) {
        let write = || -> std::io::Result<()> {
            if let Some(parent) = self.path.parent() {
                fs::create_dir_all(parent)?;
            }
            let text =
                serde_json::to_string_pretty(&inner.devices).map_err(std::io::Error::other)?;
            let mut temporary = self.path.as_os_str().to_owned();
            temporary.push(".tmp");
            let temporary = PathBuf::from(temporary);
            fs::write(&temporary, text)?;
            fs::rename(&temporary, &self.path)
        };
        if let Err(error) = write() {
            tracing::warn!(%error, "cannot save the paired devices");
        }
    }

    pub(crate) fn list(&self) -> Vec<DeviceView> {
        self.lock().devices.iter().map(DeviceView::from).collect()
    }

    pub(crate) fn count(&self) -> usize {
        self.lock().devices.len()
    }

    /// Adds a device. `name` is made unique among the paired devices.
    pub(crate) fn add(&self, name: &str, address: &str) -> std::io::Result<NewDevice> {
        let secret = random_hex()?;
        let id = random_hex()?[..16].to_owned();
        let mut inner = self.lock();
        let base = match clean_name(name).as_str() {
            "" => "새 기기".to_owned(),
            cleaned => cleaned.to_owned(),
        };
        let name = unique_name(&inner.devices, &base, None);
        let stored = Stored {
            id: id.clone(),
            name,
            token_hash: hash_secret(&secret),
            created: now_text(),
            last_seen: Some(now_text()),
            last_addr: Some(address.to_owned()),
        };
        let view = DeviceView::from(&stored);
        inner.devices.push(stored);
        inner.written.insert(id.clone(), Instant::now());
        self.save(&inner);
        Ok(NewDevice { view, token: format!("{id}.{secret}"), csrf: csrf_for(&secret) })
    }

    /// The device a token belongs to. Compares hashes in constant time.
    pub(crate) fn authenticate(&self, token: &str) -> Option<Authenticated> {
        let (id, secret) = token.split_once('.')?;
        let hash = hash_secret(secret);
        let inner = self.lock();
        let device = inner.devices.iter().find(|device| device.id == id);
        // Compare against something even when the id is unknown, so timing says little.
        let expected = device.map_or("0".repeat(64), |device| device.token_hash.clone());
        let matches = constant_time_eq(hash.as_bytes(), expected.as_bytes());
        let device = device.filter(|_| matches)?;
        Some(Authenticated {
            id: device.id.clone(),
            name: device.name.clone(),
            csrf: csrf_for(secret),
        })
    }

    /// Notes that a device was seen, writing the file only now and then.
    pub(crate) fn touch(&self, id: &str, address: &str) {
        let mut inner = self.lock();
        let Some(device) = inner.devices.iter_mut().find(|device| device.id == id) else {
            return;
        };
        device.last_seen = Some(now_text());
        device.last_addr = Some(address.to_owned());
        let now = Instant::now();
        let due =
            inner.written.get(id).is_none_or(|at| now.duration_since(*at) >= SEEN_WRITE_EVERY);
        if due {
            inner.written.insert(id.to_owned(), now);
            self.save(&inner);
        }
    }

    /// Renames a device; false when it is not paired (any more).
    pub(crate) fn rename(&self, id: &str, name: &str) -> Option<DeviceView> {
        let cleaned = clean_name(name);
        if cleaned.is_empty() {
            return None;
        }
        let mut inner = self.lock();
        let name = unique_name(&inner.devices, &cleaned, Some(id));
        let device = inner.devices.iter_mut().find(|device| device.id == id)?;
        device.name = name;
        let view = DeviceView::from(&*device);
        self.save(&inner);
        Some(view)
    }

    /// Removes a device and closes its open streams. Returns its name.
    pub(crate) fn revoke(&self, id: &str) -> Option<String> {
        let mut inner = self.lock();
        let at = inner.devices.iter().position(|device| device.id == id)?;
        let removed = inner.devices.remove(at);
        inner.written.remove(id);
        if let Some(signal) = inner.signals.remove(id) {
            let _ = signal.send(true);
        }
        self.save(&inner);
        Some(removed.name)
    }

    /// Removes every device; returns how many were paired.
    pub(crate) fn revoke_all(&self) -> usize {
        let mut inner = self.lock();
        let count = inner.devices.len();
        inner.devices.clear();
        inner.written.clear();
        for (_, signal) in inner.signals.drain() {
            let _ = signal.send(true);
        }
        self.save(&inner);
        count
    }

    /// A receiver that turns `true` when the device is revoked.
    pub(crate) fn revoked(&self, id: &str) -> watch::Receiver<bool> {
        let mut inner = self.lock();
        // A device that is already gone: the stream must end at once.
        if !inner.devices.iter().any(|device| device.id == id) {
            return watch::channel(true).1;
        }
        inner.signals.entry(id.to_owned()).or_insert_with(|| watch::channel(false).0).subscribe()
    }
}

fn unique_name(devices: &[Stored], base: &str, except: Option<&str>) -> String {
    let taken = |name: &str| {
        devices.iter().any(|device| Some(device.id.as_str()) != except && device.name == name)
    };
    if !taken(base) {
        return base.to_owned();
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|name| !taken(name))
        .unwrap_or_else(|| base.to_owned())
}

/// Why a pairing code was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PairError {
    /// No code was shown on the PC, or it was used.
    NoCode,
    Expired,
    Wrong,
}

struct Code {
    digits: String,
    expires: Instant,
    url: String,
    qr_svg: String,
    failures: u32,
}

/// What the PC shows while a code is active.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Serialize)]
pub struct PairingView {
    /// Eight digits.
    pub code: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub expires_in_secs: u64,
    /// The address the QR code points at.
    pub url: String,
    /// The QR code, as an SVG document.
    pub qr_svg: String,
}

/// The single active pairing code.
#[derive(Default)]
pub(crate) struct Pairings {
    current: Mutex<Option<Code>>,
}

impl Pairings {
    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Code>> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes a new code; an earlier one stops working.
    pub(crate) fn start(
        &self,
        url_for: impl FnOnce(&str) -> (String, String),
    ) -> std::io::Result<()> {
        let mut bytes = [0u8; 8];
        getrandom::fill(&mut bytes).map_err(|error| std::io::Error::other(error.to_string()))?;
        let digits = format!("{:08}", u64::from_le_bytes(bytes) % 100_000_000);
        let (url, qr_svg) = url_for(&digits);
        *self.lock() =
            Some(Code { digits, expires: Instant::now() + PAIRING_TTL, url, qr_svg, failures: 0 });
        Ok(())
    }

    pub(crate) fn cancel(&self) {
        *self.lock() = None;
    }

    pub(crate) fn view(&self, now: Instant) -> Option<PairingView> {
        let mut current = self.lock();
        let code = current.as_ref()?;
        if code.expires <= now {
            *current = None;
            return None;
        }
        Some(PairingView {
            code: code.digits.clone(),
            expires_in_secs: (code.expires - now).as_secs(),
            url: code.url.clone(),
            qr_svg: code.qr_svg.clone(),
        })
    }

    /// Takes the code if `entered` is right. A code works once.
    pub(crate) fn redeem(&self, entered: &str, now: Instant) -> Result<(), PairError> {
        let mut current = self.lock();
        let Some(code) = current.as_mut() else { return Err(PairError::NoCode) };
        if code.expires <= now {
            *current = None;
            return Err(PairError::Expired);
        }
        let digits: String = entered.chars().filter(char::is_ascii_digit).collect();
        if constant_time_eq(digits.as_bytes(), code.digits.as_bytes()) {
            *current = None;
            return Ok(());
        }
        code.failures += 1;
        if code.failures >= PAIRING_MAX_FAILURES {
            *current = None;
        }
        Err(PairError::Wrong)
    }

    #[cfg(test)]
    pub(crate) fn peek_code(&self) -> Option<String> {
        self.lock().as_ref().map(|code| code.digits.clone())
    }

    #[cfg(test)]
    pub(crate) fn expire_now(&self) {
        if let Some(code) = self.lock().as_mut() {
            code.expires = Instant::now();
        }
    }
}

/// One thing a remote device did.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditEntry {
    /// RFC 3339.
    pub time: String,
    pub device_id: String,
    pub device: String,
    /// What it did, as a short code such as `approve`, `deny` or `task_start`.
    pub action: String,
    /// Which conversation or item, when there is one.
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub addr: String,
}

/// The audit log, a file of one JSON object per line.
pub(crate) struct Audit {
    path: PathBuf,
}

impl Audit {
    pub(crate) fn open(dir: &Path) -> Self {
        Self { path: dir.join(AUDIT_FILE) }
    }

    pub(crate) fn record(
        &self,
        device_id: &str,
        device: &str,
        action: &str,
        detail: &str,
        addr: &str,
    ) {
        let entry = AuditEntry {
            time: now_text(),
            device_id: device_id.to_owned(),
            device: device.to_owned(),
            action: action.to_owned(),
            detail: detail.chars().take(160).collect(),
            addr: addr.to_owned(),
        };
        let write = || -> std::io::Result<()> {
            if let Some(parent) = self.path.parent() {
                fs::create_dir_all(parent)?;
            }
            if fs::metadata(&self.path).is_ok_and(|meta| meta.len() > AUDIT_MAX_BYTES) {
                fs::rename(&self.path, self.path.with_extension("old.jsonl"))?;
            }
            let line = serde_json::to_string(&entry).map_err(std::io::Error::other)?;
            let mut file = fs::OpenOptions::new().create(true).append(true).open(&self.path)?;
            writeln!(file, "{line}")
        };
        if let Err(error) = write() {
            tracing::warn!(%error, "cannot write the remote audit log");
        }
    }

    /// The newest `limit` entries, newest first.
    pub(crate) fn recent(&self, limit: usize) -> Vec<AuditEntry> {
        let text = fs::read_to_string(&self.path).unwrap_or_default();
        let mut entries: Vec<AuditEntry> =
            text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        entries.reverse();
        entries.truncate(limit);
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn devices() -> (tempfile::TempDir, Devices) {
        let dir = tempfile::tempdir().expect("temp dir");
        let devices = Devices::open(dir.path());
        (dir, devices)
    }

    #[test]
    fn a_token_authenticates_its_device_and_only_that_one() {
        let (_dir, devices) = devices();
        let phone = devices.add("내 폰", "10.0.0.2").expect("add");
        let tablet = devices.add("태블릿", "10.0.0.3").expect("add");
        let found = devices.authenticate(&phone.token).expect("phone");
        assert_eq!(found.id, phone.view.id);
        assert_eq!(found.csrf, phone.csrf);
        assert_ne!(phone.csrf, tablet.csrf);
        // Right id, wrong secret; unknown id; malformed.
        let (id, _) = phone.token.split_once('.').expect("token shape");
        assert!(devices.authenticate(&format!("{id}.{}", "0".repeat(48))).is_none());
        assert!(devices.authenticate(&format!("{}.x", "f".repeat(16))).is_none());
        assert!(devices.authenticate("nodot").is_none());
        assert!(devices.authenticate("").is_none());
        // The phone's secret does not open the tablet.
        let (_, secret) = phone.token.split_once('.').expect("token shape");
        assert!(devices.authenticate(&format!("{}.{secret}", tablet.view.id)).is_none());
    }

    #[test]
    fn the_secret_is_stored_only_as_a_hash() {
        let (dir, devices) = devices();
        let phone = devices.add("폰", "10.0.0.2").expect("add");
        let (_, secret) = phone.token.split_once('.').expect("token shape");
        let text = fs::read_to_string(dir.path().join(DEVICES_FILE)).expect("file");
        assert!(!text.contains(secret), "the secret is not in the file");
        assert!(!text.contains(&phone.csrf));
        assert!(text.contains(&hash_secret(secret)));
        // A new process finds the device again from the file.
        let reopened = Devices::open(dir.path());
        assert!(reopened.authenticate(&phone.token).is_some());
        assert_eq!(reopened.list().len(), 1);
    }

    #[test]
    fn names_are_cleaned_made_unique_and_can_be_changed() {
        let (_dir, devices) = devices();
        let first = devices.add("  내\u{0}   폰 ", "a").expect("add");
        assert_eq!(first.view.name, "내 폰");
        let second = devices.add("내 폰", "a").expect("add");
        assert_eq!(second.view.name, "내 폰 2");
        assert_eq!(devices.add("", "a").expect("add").view.name, "새 기기");
        assert_eq!(clean_name(&"가".repeat(80)).chars().count(), 40);
        let renamed = devices.rename(&second.view.id, "거실 태블릿").expect("renamed");
        assert_eq!(renamed.name, "거실 태블릿");
        assert_eq!(devices.authenticate(&second.token).expect("auth").name, "거실 태블릿");
        assert!(devices.rename(&second.view.id, "   ").is_none());
        assert!(devices.rename("nope", "x").is_none());
        // Renaming to its own name keeps it.
        assert_eq!(
            devices.rename(&second.view.id, "거실 태블릿").expect("same").name,
            "거실 태블릿"
        );
        assert_eq!(default_name("Mozilla/5.0 (iPhone; CPU iPhone OS 17_0)"), "iPhone");
        assert_eq!(default_name("Mozilla/5.0 (Linux; Android 14)"), "Android 기기");
    }

    #[test]
    fn revoking_removes_the_device_at_once_and_signals_its_streams() {
        let (_dir, devices) = devices();
        let phone = devices.add("폰", "a").expect("add");
        let tablet = devices.add("태블릿", "a").expect("add");
        let phone_signal = devices.revoked(&phone.view.id);
        let tablet_signal = devices.revoked(&tablet.view.id);
        assert!(!*phone_signal.borrow());
        assert_eq!(devices.revoke(&phone.view.id).as_deref(), Some("폰"));
        assert!(devices.authenticate(&phone.token).is_none());
        assert!(*phone_signal.borrow());
        assert!(!*tablet_signal.borrow());
        assert!(devices.revoke(&phone.view.id).is_none());
        assert_eq!(devices.revoke_all(), 1);
        assert!(devices.authenticate(&tablet.token).is_none());
        assert!(*tablet_signal.borrow());
        assert!(devices.list().is_empty());
    }

    #[test]
    fn last_seen_is_updated() {
        let (_dir, devices) = devices();
        let phone = devices.add("폰", "a").expect("add");
        devices.touch(&phone.view.id, "192.168.0.9");
        let view = devices.list().remove(0);
        assert_eq!(view.last_addr.as_deref(), Some("192.168.0.9"));
        assert!(view.last_seen.is_some());
    }

    #[test]
    fn a_pairing_code_works_once_and_expires() {
        let pairings = Pairings::default();
        let now = Instant::now();
        assert_eq!(pairings.redeem("12345678", now), Err(PairError::NoCode));
        pairings
            .start(|code| (format!("https://x/#pair={code}"), "<svg/>".to_owned()))
            .expect("start");
        let code = pairings.peek_code().expect("code");
        assert_eq!(code.len(), 8);
        assert!(code.bytes().all(|b| b.is_ascii_digit()));
        let view = pairings.view(now).expect("view");
        assert!(view.url.ends_with(&code));
        assert!(view.expires_in_secs <= 300 && view.expires_in_secs > 290);
        // Typing it with spaces or dashes is fine.
        let spaced = format!("{} {}", &code[..4], &code[4..]);
        assert_eq!(pairings.redeem(&spaced, now), Ok(()));
        // Single use.
        assert_eq!(pairings.redeem(&code, now), Err(PairError::NoCode));
    }

    #[test]
    fn an_expired_code_is_refused_and_a_new_code_replaces_the_old() {
        let pairings = Pairings::default();
        pairings.start(|_| (String::new(), String::new())).expect("start");
        let old = pairings.peek_code().expect("code");
        let later = Instant::now() + PAIRING_TTL + Duration::from_secs(1);
        assert!(pairings.view(later).is_none());
        assert_eq!(pairings.redeem(&old, later), Err(PairError::NoCode));
        pairings.start(|_| (String::new(), String::new())).expect("start");
        pairings.expire_now();
        let code = pairings.peek_code().expect("code");
        assert_eq!(pairings.redeem(&code, Instant::now()), Err(PairError::Expired));
        pairings.start(|_| (String::new(), String::new())).expect("start");
        let first = pairings.peek_code().expect("code");
        pairings.start(|_| (String::new(), String::new())).expect("start");
        let second = pairings.peek_code().expect("code");
        if first != second {
            assert_eq!(pairings.redeem(&first, Instant::now()), Err(PairError::Wrong));
        }
    }

    #[test]
    fn too_many_wrong_codes_throw_the_code_away() {
        let pairings = Pairings::default();
        pairings.start(|_| (String::new(), String::new())).expect("start");
        let code = pairings.peek_code().expect("code");
        let wrong = if code == "00000000" { "11111111" } else { "00000000" };
        let now = Instant::now();
        for _ in 0..PAIRING_MAX_FAILURES {
            assert_eq!(pairings.redeem(wrong, now), Err(PairError::Wrong));
        }
        // Even the right code no longer works.
        assert_eq!(pairings.redeem(&code, now), Err(PairError::NoCode));
    }

    #[test]
    fn the_audit_log_keeps_the_newest_first() {
        let dir = tempfile::tempdir().expect("temp dir");
        let audit = Audit::open(dir.path());
        for n in 0..5 {
            audit.record("id", "폰", "approve", &format!("task-{n}"), "10.0.0.2");
        }
        fs::OpenOptions::new()
            .append(true)
            .open(dir.path().join(AUDIT_FILE))
            .and_then(|mut file| writeln!(file, "not json"))
            .expect("damage");
        let entries = audit.recent(3);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].detail, "task-4");
        assert_eq!(entries[0].device, "폰");
        assert!(!entries[0].time.is_empty());
    }
}
