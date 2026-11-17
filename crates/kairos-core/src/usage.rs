//! Daily spending ledger, one small JSON file per local day.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
struct DayRecord {
    cost_usd: f64,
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

    /// Adds `cost_usd` to today's total.
    pub fn add(&self, cost_usd: f64) -> io::Result<()> {
        if cost_usd <= 0.0 {
            return Ok(());
        }
        let path = self.file();
        let mut record = read(&path);
        record.cost_usd += cost_usd;
        fs::create_dir_all(&self.dir)?;
        let text = serde_json::to_string(&record).map_err(io::Error::other)?;
        fs::write(path, text)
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
}
