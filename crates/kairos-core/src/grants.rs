//! Grants: standing permission the owner gave on a card ("이런 건 앞으로 묻지 마") for one
//! narrow kind of outward act. `grants.json` in the data directory, with every change kept in
//! `grants-history.jsonl`.
//!
//! Only an outward act can be granted: one tool of one connected service that may change
//! things, or a command that sends or publishes, in the narrow pattern of `rules.rs`
//! (`git push`). Irreversible acts (payment, system settings, permanent deletion) never are.
//! Only his click creates one: on a card, or on a connected tool he picks in 권한; a typed
//! "응", a wake or the model cannot. A grant expires and counts its uses, and he sees and
//! revokes it in 권한. A run that has read outside content or documents gets no grant cover:
//! the act asks again (see `agent/tools.rs`).
//! Grants replace the "always allow" rules of earlier versions, which are migrated once.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

use serde::{Deserialize, Serialize};

use crate::{
    config::ApprovalCategory,
    rules::{self, Probe, RuleSpec},
};

pub const FILE: &str = "grants.json";
pub const HISTORY: &str = "grants-history.jsonl";
/// How long a grant given on a card lasts.
pub const DAYS: i64 = 30;

/// One standing permission.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Grant {
    /// `G-3`.
    pub id: String,
    #[serde(flatten)]
    pub spec: RuleSpec,
    /// RFC 3339.
    pub created_at: String,
    /// RFC 3339; none for a rule migrated from an earlier version, which had no expiry.
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub uses: u64,
    #[serde(default)]
    pub last_used_at: Option<String>,
    /// The decision card it was given on.
    #[serde(default)]
    pub decision: Option<u64>,
}

impl Grant {
    pub fn expired(&self, now: &chrono::DateTime<chrono::FixedOffset>) -> bool {
        self.expires_at
            .as_deref()
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .is_some_and(|at| at <= *now)
    }
}

/// One line of the history: what happened to which grant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HistoryLine {
    pub at: String,
    /// `granted`, `revoked`, `expired`, `migrated` or `dropped` (an old rule not carried over).
    pub action: String,
    #[serde(flatten)]
    pub spec: RuleSpec,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct GrantFile {
    #[serde(default)]
    grants: Vec<Grant>,
    /// The number the next grant gets.
    #[serde(default)]
    next: u64,
}

/// Whether a kind of act may be granted: outward and narrow.
pub fn grantable(spec: &RuleSpec) -> bool {
    match spec {
        RuleSpec::Mcp { .. } => true,
        RuleSpec::Shell { reason, .. } | RuleSpec::WslShell { reason, .. } => {
            matches!(reason, ApprovalCategory::Send | ApprovalCategory::Publish)
        }
        RuleSpec::Folder { .. } | RuleSpec::Screen | RuleSpec::Memory => false,
    }
}

static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// The grants file. Every call reads it, so a grant revoked in 권한 stops covering runs that
/// are already going.
#[derive(Debug, Clone)]
pub struct GrantStore {
    root: PathBuf,
}

impl GrantStore {
    /// The store of `data_dir`, with the rules of an earlier version carried over first.
    pub fn open(data_dir: &Path) -> Self {
        let store = Self { root: data_dir.to_path_buf() };
        store.migrate_rules();
        store
    }

    pub fn path(&self) -> PathBuf {
        self.root.join(FILE)
    }

    fn now() -> chrono::DateTime<chrono::FixedOffset> {
        chrono::Local::now().fixed_offset()
    }

    /// Grants in force, oldest first. Expired ones are dropped (and logged) on the way.
    pub fn list(&self) -> Vec<Grant> {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut file = self.read();
        self.drop_expired(&mut file);
        file.grants
    }

    fn drop_expired(&self, file: &mut GrantFile) {
        let now = Self::now();
        let (expired, kept): (Vec<Grant>, Vec<Grant>) =
            std::mem::take(&mut file.grants).into_iter().partition(|g| g.expired(&now));
        file.grants = kept;
        if expired.is_empty() {
            return;
        }
        if let Err(error) = self.write(file) {
            tracing::warn!(%error, "cannot drop expired grants");
        }
        for grant in expired {
            self.log("expired", &grant.spec, Some(&grant.id), None);
        }
    }

    /// Stores a grant for `spec`, lasting `days`, given on `decision`. An identical grant in
    /// force is renewed instead. Refused for what may not be granted.
    pub fn add(&self, spec: RuleSpec, decision: Option<u64>, days: i64) -> io::Result<Grant> {
        self.add_noted(spec, decision, days, None)
    }

    /// Like [`GrantStore::add`], with a note for the history (`settings`: given in 권한).
    pub fn add_noted(
        &self,
        spec: RuleSpec,
        decision: Option<u64>,
        days: i64,
        note: Option<&str>,
    ) -> io::Result<Grant> {
        if !grantable(&spec) {
            return Err(io::Error::other("this kind of act cannot be granted"));
        }
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut file = self.read();
        self.drop_expired(&mut file);
        let now = Self::now();
        let expires = Some((now + chrono::Duration::days(days)).to_rfc3339());
        if let Some(existing) = file.grants.iter_mut().find(|g| g.spec == spec) {
            existing.expires_at = expires;
            let grant = existing.clone();
            self.write(&file)?;
            self.log("granted", &grant.spec, Some(&grant.id), Some(note.unwrap_or("renewed")));
            return Ok(grant);
        }
        file.next = file.next.max(1);
        let grant = Grant {
            id: format!("G-{}", file.next),
            spec,
            created_at: now.to_rfc3339(),
            expires_at: expires,
            uses: 0,
            last_used_at: None,
            decision,
        };
        file.next += 1;
        file.grants.push(grant.clone());
        self.write(&file)?;
        self.log("granted", &grant.spec, Some(&grant.id), note);
        Ok(grant)
    }

    /// Revokes a grant; false when there was none with that id.
    pub fn revoke(&self, id: &str) -> io::Result<bool> {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut file = self.read();
        let Some(at) = file.grants.iter().position(|g| g.id == id) else { return Ok(false) };
        let grant = file.grants.remove(at);
        self.write(&file)?;
        self.log("revoked", &grant.spec, Some(&grant.id), None);
        Ok(true)
    }

    /// The grant in force that covers `probe`, with its use counted.
    pub fn find_and_use(&self, probe: &Probe<'_>) -> Option<Grant> {
        // A grants file that changed without Kairos or the owner writing it is not applied.
        if !kairos_tools::trust::guard_read(&self.path()) {
            return None;
        }
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut file = self.read();
        let now = Self::now();
        let at = file.grants.iter().position(|g| !g.expired(&now) && g.spec.matches(probe))?;
        file.grants[at].uses += 1;
        file.grants[at].last_used_at = Some(now.to_rfc3339());
        let grant = file.grants[at].clone();
        if let Err(error) = self.write(&file) {
            tracing::warn!(%error, "cannot count the use of a grant");
        }
        Some(grant)
    }

    /// Every change, oldest first.
    pub fn history(&self) -> Vec<HistoryLine> {
        fs::read_to_string(self.root.join(HISTORY))
            .map(|text| text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect())
            .unwrap_or_default()
    }

    fn read(&self) -> GrantFile {
        fs::read_to_string(self.path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn write(&self, file: &GrantFile) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let text = serde_json::to_string_pretty(file).map_err(io::Error::other)?;
        let path = self.path();
        let temporary = path.with_extension("json.tmp");
        fs::write(&temporary, text)?;
        fs::rename(&temporary, &path)?;
        kairos_tools::trust::note_write(&path);
        Ok(())
    }

    fn log(&self, action: &str, spec: &RuleSpec, id: Option<&str>, note: Option<&str>) {
        let line = HistoryLine {
            at: chrono::Local::now().to_rfc3339(),
            action: action.to_owned(),
            spec: spec.clone(),
            id: id.map(str::to_owned),
            note: note.map(str::to_owned),
        };
        let written =
            serde_json::to_string(&line).map_err(io::Error::other).and_then(|mut text| {
                text.push('\n');
                fs::create_dir_all(&self.root)?;
                let mut file = fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(self.root.join(HISTORY))?;
                file.write_all(text.as_bytes())?;
                file.sync_data()
            });
        if let Err(error) = written {
            tracing::warn!(%error, "cannot write the grant history");
        }
    }

    /// Carries the "always allow" rules of an earlier version over once: rules for sending,
    /// publishing and connected tools become grants (without an expiry: he made them for good);
    /// the rest are no longer needed (folders: file changes do not ask) or may not be granted
    /// (deletion, system settings), and are logged as dropped. The old file is renamed.
    fn migrate_rules(&self) {
        let old = self.root.join(rules::FILE);
        if !old.exists() {
            return;
        }
        let stored = rules::RuleStore::new(&self.root).list();
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut file = self.read();
        file.next = file.next.max(1);
        for rule in stored {
            if grantable(&rule.spec) && !file.grants.iter().any(|g| g.spec == rule.spec) {
                let grant = Grant {
                    id: format!("G-{}", file.next),
                    spec: rule.spec.clone(),
                    created_at: rule.created_at.clone(),
                    expires_at: None,
                    uses: rule.uses,
                    last_used_at: rule.last_used_at.clone(),
                    decision: None,
                };
                file.next += 1;
                self.log("migrated", &grant.spec, Some(&grant.id), Some(&rule.id));
                file.grants.push(grant);
            } else {
                self.log("dropped", &rule.spec, None, Some(&rule.id));
            }
        }
        if let Err(error) = self.write(&file) {
            tracing::warn!(%error, "cannot carry the old rules over");
            return;
        }
        if let Err(error) = fs::rename(&old, old.with_extension("json.migrated")) {
            tracing::warn!(%error, "cannot set the old rules file aside");
        }
    }
}

#[cfg(test)]
mod tests {
    use ApprovalCategory::*;

    use super::*;

    fn push() -> RuleSpec {
        RuleSpec::Shell { words: vec!["git".into(), "push".into()], reason: Send }
    }

    #[test]
    fn only_outward_acts_are_granted_and_a_grant_counts_its_uses_until_revoked() {
        let temp = tempfile::tempdir().expect("temp dir");
        let store = GrantStore::open(temp.path());
        assert!(
            store
                .add(RuleSpec::Shell { words: vec!["rm".into()], reason: Delete }, None, DAYS)
                .is_err()
        );
        assert!(store.add(RuleSpec::Folder { path: "/x".into() }, None, DAYS).is_err());
        assert!(
            store
                .add(
                    RuleSpec::Shell {
                        words: vec!["winget".into(), "install".into()],
                        reason: SystemSettings
                    },
                    None,
                    DAYS
                )
                .is_err()
        );
        let mail = RuleSpec::Mcp {
            server: "mail".into(),
            tool: "send_mail".into(),
            recipients: Vec::new(),
        };
        let first = store.add(mail.clone(), Some(7), DAYS).expect("grant");
        assert_eq!(first.id, "G-1");
        assert!(first.expires_at.is_some());
        let again = store.add(mail, None, DAYS).expect("renew");
        assert_eq!(again.id, "G-1", "renewed, not doubled");
        let pushed = store.add(push(), None, DAYS).expect("grant");
        assert_eq!(pushed.id, "G-2");

        let none: &[String] = &[];
        let probe = Probe::Mcp { server: "mail", tool: "send_mail", recipients: none };
        assert_eq!(store.find_and_use(&probe).map(|g| g.uses), Some(1));
        let delete = Probe::Mcp { server: "mail", tool: "delete", recipients: none };
        assert!(store.find_and_use(&delete).is_none());
        assert!(store.revoke("G-1").expect("revoke"));
        assert!(store.find_and_use(&probe).is_none());
        let actions: Vec<String> = store.history().into_iter().map(|h| h.action).collect();
        assert_eq!(actions, ["granted", "granted", "granted", "revoked"]);
    }

    #[test]
    fn an_expired_grant_covers_nothing_and_is_logged_once() {
        let temp = tempfile::tempdir().expect("temp dir");
        let store = GrantStore::open(temp.path());
        let grant = store.add(push(), None, DAYS).expect("grant");
        let mut file = store.read();
        file.grants[0].expires_at = Some("2020-01-01T00:00:00+09:00".to_owned());
        store.write(&file).expect("write");
        let probe = Probe::Shell { command: "git push origin main", categories: &[Send] };
        assert!(store.find_and_use(&probe).is_none());
        assert!(store.list().is_empty());
        assert!(store.list().is_empty());
        let history = store.history();
        assert_eq!(history.iter().filter(|h| h.action == "expired").count(), 1);
        assert_eq!(history.last().and_then(|h| h.id.clone()), Some(grant.id));
    }

    #[test]
    fn old_rules_are_carried_over_once_and_the_rest_are_logged_as_dropped() {
        let temp = tempfile::tempdir().expect("temp dir");
        let rules = rules::RuleStore::new(temp.path());
        rules.add(push()).expect("rule");
        rules.add(RuleSpec::Folder { path: "/reports".into() }).expect("rule");
        rules
            .add(RuleSpec::Mcp {
                server: "notes".into(),
                tool: "add".into(),
                recipients: Vec::new(),
            })
            .expect("rule");
        let store = GrantStore::open(temp.path());
        let grants = store.list();
        assert_eq!(grants.len(), 2);
        assert!(grants.iter().all(|g| g.expires_at.is_none()));
        assert!(!temp.path().join(rules::FILE).exists());
        assert!(temp.path().join("approval-rules.json.migrated").exists());
        let history = store.history();
        assert_eq!(history.iter().filter(|h| h.action == "migrated").count(), 2);
        assert_eq!(history.iter().filter(|h| h.action == "dropped").count(), 1);
        // Opening again changes nothing.
        assert_eq!(GrantStore::open(temp.path()).list().len(), 2);
    }
}
