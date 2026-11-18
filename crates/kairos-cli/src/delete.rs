//! `kairos delete`: removes task directories, by ID or by age.

use std::{
    fs,
    path::{Path, PathBuf},
    process::ExitCode,
};

use anyhow::bail;
use chrono::{DateTime, Duration, FixedOffset, Local};
use kairos_core::{agent::Transcript, task_lock::TaskLock};

#[derive(Debug, clap::Args)]
pub struct DeleteArgs {
    /// Task IDs, as shown by `kairos tasks`.
    #[arg(value_name = "ID", required_unless_present = "older_than")]
    pub ids: Vec<String>,

    /// Delete every task that started more than this many days ago.
    #[arg(long, value_name = "DAYS", conflicts_with = "ids")]
    pub older_than: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selector {
    Ids(Vec<String>),
    OlderThan(u32),
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Task ID and directory.
    pub remove: Vec<(String, PathBuf)>,
    /// Task ID and why it is kept.
    pub skipped: Vec<(String, String)>,
}

pub fn run(args: DeleteArgs, workspaces: &Path) -> anyhow::Result<ExitCode> {
    let selector = match args.older_than {
        Some(days) => Selector::OlderThan(days),
        None => Selector::Ids(args.ids),
    };
    let plan = plan(workspaces, &selector, Local::now().fixed_offset())?;
    let mut failed = false;
    for (id, dir) in &plan.remove {
        match fs::remove_dir_all(dir) {
            Ok(()) => println!("Removed {id}"),
            Err(error) => {
                eprintln!("Could not remove {id}: {error}");
                failed = true;
            }
        }
    }
    for (id, reason) in &plan.skipped {
        println!("Skipped {id}: {reason}");
    }
    if plan.remove.is_empty() && plan.skipped.is_empty() {
        println!("No matching tasks.");
    }
    // An explicitly named task that was refused counts as a failure.
    let refused = matches!(selector, Selector::Ids(_)) && !plan.skipped.is_empty();
    Ok(if failed || refused { ExitCode::FAILURE } else { ExitCode::SUCCESS })
}

/// Decides what to remove without touching anything. Bad IDs fail the whole
/// request before any directory is removed.
pub fn plan(
    workspaces: &Path,
    selector: &Selector,
    now: DateTime<FixedOffset>,
) -> anyhow::Result<Plan> {
    let mut plan = Plan::default();
    match selector {
        Selector::Ids(ids) => {
            let mut seen = Vec::new();
            for id in ids {
                if id.is_empty() || id.contains(['/', '\\']) || id.starts_with('.') {
                    bail!("invalid task ID {id:?} (see `kairos tasks`)");
                }
                if seen.contains(id) {
                    continue;
                }
                seen.push(id.clone());
                let dir = workspaces.join(id);
                if !is_real_dir(&dir) {
                    bail!("no task {id} (see `kairos tasks`)");
                }
                classify(&mut plan, id.clone(), dir);
            }
        }
        Selector::OlderThan(days) => {
            let cutoff = now - Duration::days(i64::from(*days));
            let Ok(entries) = fs::read_dir(workspaces) else {
                return Ok(plan);
            };
            let mut found: Vec<(String, PathBuf)> = entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .filter_map(|entry| Some((entry.file_name().to_str()?.to_owned(), entry.path())))
                .filter(|(id, _)| !id.starts_with('.'))
                .collect();
            found.sort();
            for (id, dir) in found {
                if started_at(&dir).is_some_and(|started| started < cutoff) {
                    classify(&mut plan, id, dir);
                }
            }
        }
    }
    Ok(plan)
}

fn classify(plan: &mut Plan, id: String, dir: PathBuf) {
    if TaskLock::is_held(&dir) {
        plan.skipped.push((id, "it is running right now".to_owned()));
    } else {
        plan.remove.push((id, dir));
    }
}

/// A symlink is never followed, so only a real child directory is removed.
fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// When the task started: from its transcript, else from the server's record.
fn started_at(dir: &Path) -> Option<DateTime<FixedOffset>> {
    let from_transcript = Transcript::load(dir).ok().map(|transcript| transcript.started_at);
    let text = from_transcript.or_else(|| {
        let text = fs::read_to_string(dir.join("task.json")).ok()?;
        let value: serde_json::Value = serde_json::from_str(&text).ok()?;
        value["task"]["created_at"].as_str().map(str::to_owned)
    })?;
    DateTime::parse_from_rfc3339(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339("2026-11-18T12:00:00+09:00").expect("time")
    }

    fn transcript(root: &Path, id: &str, started: &str) {
        let dir = root.join(id);
        fs::create_dir_all(&dir).expect("task dir");
        fs::write(
            dir.join(Transcript::FILE),
            format!(
                r#"{{"task":"t","model":"m","workdir":"/w","started_at":"{started}","turns":1,"cost_usd":0.1,"outcome":null,"messages":[]}}"#
            ),
        )
        .expect("write");
    }

    fn ids(items: &[(String, PathBuf)]) -> Vec<&str> {
        items.iter().map(|(id, _)| id.as_str()).collect()
    }

    #[test]
    fn selects_by_id_and_rejects_bad_ids() {
        let root = tempfile::tempdir().expect("temp dir");
        transcript(root.path(), "a", "2026-11-18T09:00:00+09:00");
        transcript(root.path(), "b", "2026-11-18T09:00:00+09:00");
        let plan =
            plan(root.path(), &Selector::Ids(vec!["a".into(), "a".into()]), now()).expect("plan");
        assert_eq!(ids(&plan.remove), ["a"]);

        for bad in ["../a", "a/b", r"a\b", ".hidden", ""] {
            assert!(plan_ids(root.path(), bad).is_err(), "{bad:?}");
        }
        assert!(plan_ids(root.path(), "missing").is_err());
        assert!(root.path().join("b").exists());
    }

    fn plan_ids(root: &Path, id: &str) -> anyhow::Result<Plan> {
        plan(root, &Selector::Ids(vec![id.to_owned()]), now())
    }

    #[test]
    fn selects_by_age_with_task_json_fallback() {
        let root = tempfile::tempdir().expect("temp dir");
        transcript(root.path(), "old", "2026-10-01T09:00:00+09:00");
        transcript(root.path(), "recent", "2026-11-17T09:00:00+09:00");
        let server_only = root.path().join("server-only");
        fs::create_dir_all(&server_only).expect("dir");
        fs::write(
            server_only.join("task.json"),
            r#"{"task":{"created_at":"2026-09-01T09:00:00+09:00"},"events":[]}"#,
        )
        .expect("write");
        fs::create_dir_all(root.path().join("empty")).expect("dir");

        let plan = plan(root.path(), &Selector::OlderThan(30), now()).expect("plan");
        assert_eq!(ids(&plan.remove), ["old", "server-only"]);
        assert!(plan.skipped.is_empty());
    }

    #[test]
    fn running_tasks_are_refused() {
        let root = tempfile::tempdir().expect("temp dir");
        transcript(root.path(), "busy", "2026-10-01T09:00:00+09:00");
        transcript(root.path(), "idle", "2026-10-01T09:00:00+09:00");
        let _lock = TaskLock::try_acquire(&root.path().join("busy")).expect("io").expect("free");

        let by_age = plan(root.path(), &Selector::OlderThan(1), now()).expect("plan");
        assert_eq!(ids(&by_age.remove), ["idle"]);
        assert_eq!(by_age.skipped.len(), 1);
        let by_id = plan_ids(root.path(), "busy").expect("plan");
        assert!(by_id.remove.is_empty());
        assert_eq!(by_id.skipped[0].0, "busy");
    }

    #[test]
    fn run_removes_the_selected_directories() {
        let root = tempfile::tempdir().expect("temp dir");
        transcript(root.path(), "gone", "2026-10-01T09:00:00+09:00");
        transcript(root.path(), "kept", "2026-10-01T09:00:00+09:00");
        let args = DeleteArgs { ids: vec!["gone".to_owned()], older_than: None };
        let code = run(args, root.path()).expect("run");
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(!root.path().join("gone").exists());
        assert!(root.path().join("kept").exists());
    }
}
