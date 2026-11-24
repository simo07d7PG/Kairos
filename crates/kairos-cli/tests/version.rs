//! `kairos --version` shows the version, the commit and the build date.

use std::process::Command;

#[test]
fn version_shows_commit_and_build_date() {
    let output = Command::new(env!("CARGO_BIN_EXE_kairos")).arg("--version").output().expect("run");
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).expect("utf8");
    assert_eq!(text.trim(), format!("kairos {}", kairos_core::LONG_VERSION));
    assert!(
        text.contains(kairos_core::VERSION) && text.contains(kairos_core::BUILD_DATE),
        "{text}"
    );
}
