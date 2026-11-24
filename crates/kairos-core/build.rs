//! Stamps the build with the git commit and the date (`KAIROS_GIT_COMMIT`, `KAIROS_BUILD_DATE`).
//!
//! Both can be set in the environment instead (a source archive has no git). Without git or
//! without a repository the commit is `unknown`; the build never fails because of it.

use std::{
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// A short hexadecimal id and nothing else, so odd output never reaches the source.
fn clean_commit(text: &str) -> Option<String> {
    let text = text.trim();
    (4..=40).contains(&text.len()).then_some(())?;
    text.bytes().all(|b| b.is_ascii_hexdigit()).then(|| text.to_ascii_lowercase())
}

/// Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn date_from_epoch(seconds: u64) -> String {
    let (year, month, day) = civil((seconds / 86_400) as i64);
    format!("{year:04}-{month:02}-{day:02}")
}

fn main() {
    println!("cargo:rerun-if-env-changed=KAIROS_GIT_COMMIT");
    println!("cargo:rerun-if-env-changed=KAIROS_BUILD_DATE");
    println!("cargo:rerun-if-env-changed=SOURCE_DATE_EPOCH");

    let commit = std::env::var("KAIROS_GIT_COMMIT")
        .ok()
        .and_then(|value| clean_commit(&value))
        .or_else(|| git(&["rev-parse", "--short=7", "HEAD"]).and_then(|v| clean_commit(&v)))
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=KAIROS_GIT_COMMIT={commit}");

    // Rebuild when the checked-out commit changes (HEAD, and the branch file it points to).
    if let Some(head) = git(&["rev-parse", "--git-path", "HEAD"]) {
        let head = PathBuf::from(head);
        if head.exists() {
            println!("cargo:rerun-if-changed={}", head.display());
        }
        if let Some(reference) = git(&["symbolic-ref", "-q", "HEAD"])
            && let Some(path) = git(&["rev-parse", "--git-path", &reference])
        {
            // A missing file would make cargo rerun this script on every build.
            if std::path::Path::new(&path).exists() {
                println!("cargo:rerun-if-changed={path}");
            }
        }
    }

    let date = std::env::var("KAIROS_BUILD_DATE")
        .ok()
        .filter(|value| {
            let parts: Vec<&str> = value.split('-').collect();
            parts.len() == 3 && parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit()))
        })
        .unwrap_or_else(|| {
            let seconds = std::env::var("SOURCE_DATE_EPOCH")
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .or_else(|| {
                    SystemTime::now().duration_since(UNIX_EPOCH).ok().map(|since| since.as_secs())
                })
                .unwrap_or(0);
            date_from_epoch(seconds)
        });
    println!("cargo:rustc-env=KAIROS_BUILD_DATE={date}");
}
