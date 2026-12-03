//! Daily spending ledger, one small JSON file per local day.
//!
//! Every amount is an estimate from token usage and the price list (`kairos_llm::pricing`),
//! not a billing record.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use kairos_llm::pricing::CostParts;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct DayRecord {
    cost_usd: f64,
    /// Spend per model. Files from before this field existed have none, and
    /// their total can exceed the sum of what is listed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    models: BTreeMap<String, f64>,
    /// Part of `cost_usd` that the heartbeat spent.
    #[serde(default, skip_serializing_if = "is_zero")]
    heartbeat_usd: f64,
    /// Spend by what it paid for (input, output, cache, search). Files from before this field
    /// existed have none, and spend added without a split is not in it either: `cost_usd` can
    /// exceed its total.
    #[serde(default, skip_serializing_if = "CostParts::is_zero")]
    parts: CostParts,
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

/// One day of the ledger.
#[derive(Debug, Clone, PartialEq)]
pub struct Day {
    /// Local date, `YYYY-MM-DD`.
    pub date: String,
    pub cost_usd: f64,
    pub models: BTreeMap<String, f64>,
    /// What the heartbeat spent (included in `cost_usd`).
    pub heartbeat_usd: f64,
    /// The part of `cost_usd` recorded with a split by kind.
    pub parts: CostParts,
}

impl Day {
    /// The part of the day's spend recorded without a split (older files, plain [`Ledger::add`]).
    pub fn unsplit(&self) -> f64 {
        let rest = self.cost_usd - self.parts.total();
        // Rounding in the sums must not show up as a sliver of unsplit spend.
        if rest > 1e-9 { rest } else { 0.0 }
    }
}

#[derive(Debug, Clone)]
pub struct Ledger {
    dir: PathBuf,
}

impl Ledger {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn file(&self) -> PathBuf {
        self.dir.join(format!("{}.json", chrono::Local::now().format("%Y-%m-%d")))
    }

    /// Estimated spend so far today. A missing or unreadable file counts as zero.
    pub fn today(&self) -> f64 {
        read(&self.file()).cost_usd
    }

    /// Everything this ledger holds, every day added up. An exam keeps a ledger of its own, so
    /// its cap does not depend on when the local day changes.
    pub fn total(&self) -> f64 {
        let Ok(entries) = fs::read_dir(&self.dir) else { return 0.0 };
        entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension().is_some_and(|e| e == "json")
                    && path.file_stem().is_some_and(|s| s.to_string_lossy().len() == 10)
            })
            .map(|path| read(&path).cost_usd)
            .sum()
    }

    /// The last `days` days, oldest first, ending today. Days without a file
    /// have no spend.
    pub fn days(&self, days: usize) -> Vec<Day> {
        let today = chrono::Local::now().date_naive();
        (0..days)
            .rev()
            .filter_map(|back| today.checked_sub_days(chrono::Days::new(back as u64)))
            .map(|date| {
                let date = date.format("%Y-%m-%d").to_string();
                let record = read(&self.dir.join(format!("{date}.json")));
                Day {
                    date,
                    cost_usd: record.cost_usd,
                    models: record.models,
                    heartbeat_usd: record.heartbeat_usd,
                    parts: record.parts,
                }
            })
            .collect()
    }

    /// Adds `cost_usd` to today's total. Safe across threads and processes.
    pub fn add(&self, cost_usd: f64) -> io::Result<()> {
        self.add_for("", cost_usd)
    }

    /// Like [`Ledger::add`], also recording which model the spend was for.
    pub fn add_for(&self, model: &str, cost_usd: f64) -> io::Result<()> {
        self.add_inner(model, cost_usd, None, false)
    }

    /// Adds one response's estimate, split by kind, for `model`.
    pub fn add_parts(&self, model: &str, parts: &CostParts) -> io::Result<()> {
        self.add_inner(model, parts.total(), Some(parts), false)
    }

    /// Like [`Ledger::add_for`] for the heartbeat's own requests, which also
    /// count toward the heartbeat's separate daily cap.
    pub fn add_heartbeat(&self, model: &str, cost_usd: f64) -> io::Result<()> {
        self.add_inner(model, cost_usd, None, true)
    }

    /// What the heartbeat spent today.
    pub fn heartbeat_today(&self) -> f64 {
        read(&self.file()).heartbeat_usd
    }

    fn add_inner(
        &self,
        model: &str,
        cost_usd: f64,
        parts: Option<&CostParts>,
        heartbeat: bool,
    ) -> io::Result<()> {
        if cost_usd <= 0.0 {
            return Ok(());
        }
        fs::create_dir_all(&self.dir)?;
        // The lock file is separate from the data file, which is replaced by rename.
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("ledger.lock"))?;
        lock.lock()?;
        let path = self.file();
        let mut record = read(&path);
        record.cost_usd += cost_usd;
        if heartbeat {
            record.heartbeat_usd += cost_usd;
        }
        if !model.is_empty() {
            *record.models.entry(model.to_owned()).or_insert(0.0) += cost_usd;
        }
        if let Some(parts) = parts {
            record.parts.add(parts);
        }
        let text = serde_json::to_string(&record).map_err(io::Error::other)?;
        let temporary = path.with_extension("json.tmp");
        fs::write(&temporary, text)?;
        fs::rename(&temporary, &path)
        // The lock is released when `lock` is dropped.
    }
}

fn read(path: &Path) -> DayRecord {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accumulates_spend_for_today() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ledger = Ledger::new(dir.path().join("usage"));
        assert_eq!(ledger.today(), 0.0);
        ledger.add(0.25).expect("add");
        ledger.add(0.5).expect("add");
        ledger.add(0.0).expect("no-op");
        assert!((ledger.today() - 0.75).abs() < 1e-9);
        // An earlier day counts in the total, not in today's.
        fs::write(dir.path().join("usage").join("2000-01-02.json"), "{\"cost_usd\":2.0}")
            .expect("old day");
        assert!((ledger.total() - 2.75).abs() < 1e-9);
        assert!((ledger.today() - 0.75).abs() < 1e-9);
    }

    #[test]
    fn per_model_spend_and_old_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ledger = Ledger::new(dir.path().to_path_buf());
        // A file written before models were recorded still loads.
        fs::write(ledger.file(), "{\"cost_usd\":1.5}").expect("write");
        assert_eq!(ledger.today(), 1.5);
        ledger.add_for("claude-opus-5-5", 0.5).expect("add");
        ledger.add_for("claude-haiku-5-5", 0.25).expect("add");
        ledger.add_for("claude-opus-5-5", 0.25).expect("add");
        let days = ledger.days(3);
        assert_eq!(days.len(), 3);
        assert_eq!(days[0].cost_usd, 0.0);
        let today = days.last().expect("today");
        assert!((today.cost_usd - 2.5).abs() < 1e-9);
        assert!((today.models["claude-opus-5-5"] - 0.75).abs() < 1e-9);
        assert!(today.models.contains_key("claude-haiku-5-5"));
        assert!(dir.path().join("nothing").read_dir().is_err());
        assert!(Ledger::new(dir.path().join("nothing")).days(2).iter().all(|d| d.cost_usd == 0.0));
    }

    #[test]
    fn spend_split_by_kind_and_old_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ledger = Ledger::new(dir.path().to_path_buf());
        // A file from before the split: all of it stays unsplit.
        fs::write(ledger.file(), "{\"cost_usd\":1.0,\"models\":{\"claude-opus-5-5\":1.0}}")
            .expect("write");
        let today = ledger.days(1).pop().expect("today");
        assert!(today.parts.is_zero());
        assert_eq!(today.unsplit(), 1.0);

        let parts = CostParts {
            input: 0.5,
            output: 0.25,
            cache_write: 0.125,
            cache_read: 0.0625,
            search: 0.0,
        };
        ledger.add_parts("claude-opus-5-5", &parts).expect("add");
        ledger.add_parts("claude-opus-5-5", &parts).expect("add");
        // Spend added without a split stays unsplit.
        ledger.add(0.5).expect("add");
        let today = ledger.days(1).pop().expect("today");
        assert!((today.cost_usd - 3.375).abs() < 1e-9);
        assert!((today.parts.input - 1.0).abs() < 1e-9);
        assert!((today.parts.cache_read - 0.125).abs() < 1e-9);
        assert!((today.unsplit() - 1.5).abs() < 1e-9);
        assert!((today.models["claude-opus-5-5"] - 2.875).abs() < 1e-9);
        // Parts at zero are not written.
        let written = fs::read_to_string(ledger.file()).expect("read");
        assert!(written.contains("\"cache_write\":0.25"), "{written}");
        assert!(!written.contains("search"), "{written}");
    }

    #[test]
    fn corrupt_file_counts_as_zero() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ledger = Ledger::new(dir.path().to_path_buf());
        fs::write(ledger.file(), "not json").expect("write");
        assert_eq!(ledger.today(), 0.0);
        ledger.add(1.0).expect("add");
        assert_eq!(ledger.today(), 1.0);
    }

    #[test]
    fn concurrent_adds_are_not_lost() {
        let dir = tempfile::tempdir().expect("temp dir");
        let ledger = Ledger::new(dir.path().join("usage"));
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| {
                    for _ in 0..25 {
                        ledger.add(0.25).expect("add");
                    }
                });
            }
        });
        assert_eq!(ledger.today(), 100.0);
    }
}
