//! Real process isolation (MXC), run only where the probe says this PC has it.
//!
//! Ignored by default: CI's Windows runner runs it informationally
//! (`cargo test -p kairos-tools --test isolation_live -- --ignored --nocapture`) to find out
//! whether the runner supports isolation. Where the probe fails the test prints why and passes.
#![cfg(windows)]

use std::{fs, time::Duration};

use kairos_tools::isolation::{IsolatedRun, Isolation, Network, SystemIsolation};

fn run<'a>(
    command: &'a str,
    work: &'a std::path::Path,
    denied: Vec<std::path::PathBuf>,
    network: Network,
) -> IsolatedRun<'a> {
    IsolatedRun {
        command,
        workdir: work,
        writable: vec![work.to_path_buf()],
        denied,
        network,
        timeout: Duration::from_secs(90),
    }
}

#[tokio::test]
#[ignore = "needs MXC; run with --ignored where the probe passes"]
async fn commands_run_contained_with_only_the_working_folder_writable() {
    let isolation = SystemIsolation::probe();
    if !isolation.status().is_available() {
        eprintln!("isolation is not available here, nothing to test: {:?}", isolation.status());
        return;
    }
    let temp = tempfile::tempdir().expect("temp dir");
    let work = temp.path().join("work");
    let data = temp.path().join("data");
    fs::create_dir_all(&work).expect("work");
    fs::create_dir_all(&data).expect("data");
    fs::write(data.join("secret.txt"), "kairos-secret").expect("secret");

    let output = isolation
        .run(run(
            "Set-Content inside.txt hello; Write-Output ran",
            &work,
            vec![data.clone()],
            Network::Allow,
        ))
        .await
        .expect("runs");
    eprintln!("inside: {output:?}");
    assert!(work.join("inside.txt").is_file(), "the working folder is writable");

    let outside = std::env::var("USERPROFILE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| temp.path().to_path_buf())
        .join("kairos-isolation-outside.txt");
    let _ = fs::remove_file(&outside);
    let command = format!("Set-Content -Path '{}' -Value x", outside.display());
    let output = isolation
        .run(run(&command, &work, vec![data.clone()], Network::Allow))
        .await
        .expect("runs");
    eprintln!("outside: {output:?}");
    let escaped = outside.is_file();
    let _ = fs::remove_file(&outside);
    assert!(!escaped, "the rest of the profile is not writable");

    let command = format!("Get-Content -Path '{}'", data.join("secret.txt").display());
    let output = isolation
        .run(run(&command, &work, vec![data.clone()], Network::Allow))
        .await
        .expect("runs");
    eprintln!("data folder: {output:?}");
    assert!(!output.stdout.contains("kairos-secret"), "the data folder is not readable");

    let command = "try { (Invoke-WebRequest -Uri 'https://example.com' -UseBasicParsing -TimeoutSec 15).StatusCode } catch { 'blocked' }";
    let output = isolation.run(run(command, &work, Vec::new(), Network::Deny)).await.expect("runs");
    eprintln!("network denied: {output:?}");
    assert!(!output.stdout.contains("200"), "the network is denied");
}
