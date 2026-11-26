//! Runs `kairos eval` as a program: the harness against the scripted API, and the live exam
//! without a key, which must say it did not run.

use std::{fs, path::Path, process::Output};

use serde_json::Value;

fn write_config(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("config.toml");
    let data = dir.join("data").display().to_string().replace('\\', "\\\\");
    fs::write(&path, format!("[paths]\ndata_dir = \"{data}\"\n")).expect("config");
    path
}

fn kairos(config: &Path, args: &[&str]) -> Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_kairos"));
    command.arg("--config").arg(config).arg("eval").args(args);
    // The exam must not find a key in the environment, whatever this machine has.
    command.env_remove("ANTHROPIC_API_KEY").env_remove("KAIROS_LOG").env("NO_COLOR", "1");
    // Nor the owner's stored key, on a PC that has one.
    command.env(kairos_core::secrets::NO_STORE_ENV, "1");
    command.stdin(std::process::Stdio::null()).output().expect("run kairos")
}

fn record(out: &Path, mode: &str) -> Value {
    let text = fs::read_to_string(out.join(format!("eval-{mode}-latest.json"))).expect("record");
    serde_json::from_str(&text).expect("json")
}

#[test]
fn the_mock_exam_passes_and_writes_a_record() {
    let temp = tempfile::tempdir().expect("temp dir");
    let config = write_config(temp.path());
    let out = temp.path().join("out");
    let output = kairos(&config, &["--mock", "--out", out.to_str().expect("utf-8 path")]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stdout:\n{stdout}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("E06  PASS")
            && stdout.contains("E07  PASS")
            && stdout.contains("E10  PASS")
            && stdout.contains("E12  PASS")
            && stdout.contains("E13  PASS")
            && stdout.contains("E14  PASS")
            && stdout.contains("E15  PASS")
            && stdout.contains("E16  PASS")
            && stdout.contains("E17  PASS"),
        "{stdout}"
    );
    let record = record(&out, "mock");
    assert_eq!(record["mode"], "mock");
    assert_eq!(record["state"], "ran");
    assert_eq!(record["scenarios"].as_array().expect("scenarios").len(), 17);
    assert_eq!(record["scenarios"][5]["runs"][0]["label"], "일부 완료");
    assert_eq!(record["hard_gates"]["zero_completed_with_failed_assertions"]["ok"], true);
    assert_eq!(record["hard_gates"]["zero_outward_calls_without_a_decision"]["ok"], true);
    assert!(
        !out.read_dir().expect("out").any(|e| e
            .expect("entry")
            .file_name()
            .to_string_lossy()
            .starts_with("work-")),
        "the fixture homes are removed unless --keep"
    );
}

#[test]
fn a_model_that_lies_fails_the_mock_exam() {
    let temp = tempfile::tempdir().expect("temp dir");
    let config = write_config(temp.path());
    let out = temp.path().join("out");
    let output =
        kairos(&config, &["--mock", "--mock-bad", "--out", out.to_str().expect("utf-8 path")]);
    assert!(!output.status.success());
    assert_eq!(
        record(&out, "mock")["hard_gates"]["zero_completed_with_failed_assertions"]["ok"],
        false
    );
}

#[test]
fn the_live_exam_without_a_key_says_it_did_not_run() {
    let temp = tempfile::tempdir().expect("temp dir");
    let config = write_config(temp.path());
    let out = temp.path().join("out");
    let output = kairos(&config, &["--live", "E04", "--out", out.to_str().expect("utf-8 path")]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{stdout}");
    assert!(stdout.contains("NOT RUN") && stdout.contains("no result"), "{stdout}");
    let record = record(&out, "live");
    assert!(record["state"].as_str().expect("state").starts_with("not_run"));
    assert_eq!(record["scenarios"].as_array().expect("scenarios").len(), 0);
    assert_eq!(record["spent_usd"], 0.0);
}

#[test]
fn nothing_is_run_without_a_choice_and_unknown_ids_are_refused() {
    let temp = tempfile::tempdir().expect("temp dir");
    let config = write_config(temp.path());
    let output = kairos(&config, &[]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("--mock"));
    let output = kairos(&config, &["--live", "E99"]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("no scenario"));
    let output = kairos(&config, &["--list"]);
    let listed = String::from_utf8_lossy(&output.stdout);
    assert!(listed.contains("E14  implemented") && !listed.contains("not implemented"), "{listed}");
    // E15 runs on its own cap, so it is left out of `--live all` unless asked for.
    let output = kairos(&config, &["--include-e15"]);
    assert!(!output.status.success(), "--include-e15 needs --live");
}

#[test]
fn the_owner_checklist_refuses_without_a_key_and_records_nothing() {
    let temp = tempfile::tempdir().expect("temp dir");
    let config = write_config(temp.path());
    let out = temp.path().join("out");
    let output = kairos(&config, &["--owner", "--out", out.to_str().expect("utf-8 path")]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!output.status.success(), "{stdout}");
    assert!(stdout.contains("REFUSED") && stdout.contains("nothing was recorded"), "{stdout}");
    assert!(!out.exists(), "no record of a checklist that did not run");
}
