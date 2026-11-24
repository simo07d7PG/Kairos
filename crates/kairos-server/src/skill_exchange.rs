//! Bringing skills in and taking them out as files.
//!
//! A skill travels as `<name>/SKILL.md` (frontmatter `name` and `description`, then Markdown),
//! with optional plain-text supporting files beside it; this is also the layout of Agent Skills
//! in other Claude products. Exporting writes a `.zip` of such folders. Importing is a user
//! action in the UI only (Claude has no tool for it): the uploaded `.zip` or single `SKILL.md`
//! is checked completely and shown to the user first, and nothing is written until the user
//! confirms, skill by skill.
//!
//! Nothing in an archive is trusted: entry names that could leave the skills folder or are
//! absolute refuse the whole archive; sizes and counts are capped, also while reading;
//! only `SKILL.md` and small text files of known kinds are kept, and everything else is skipped
//! and listed.

use std::{
    io::{Cursor, Read, Write},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use kairos_tools::skills::{self, Incoming, Skills};
use serde::{Deserialize, Serialize};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

/// Largest upload accepted.
pub const MAX_UPLOAD_BYTES: usize = 5 * 1024 * 1024;
/// Most entries an archive may hold.
const MAX_ENTRIES: usize = 500;
/// Most skills one archive may hold.
const MAX_SKILLS: usize = 50;
/// Most bytes read from an archive in total, whatever its headers claim.
const MAX_UNPACKED_BYTES: u64 = 16 * 1024 * 1024;
/// `SKILL.md` itself: the body limit plus room for the header.
const MAX_SKILL_FILE_BYTES: u64 = skills::MAX_BODY_BYTES as u64 + 8 * 1024;
const STAGING_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_STAGED: usize = 5;
const SCRIPT_EXTENSIONS: &[&str] = &[
    "sh", "bash", "zsh", "bat", "cmd", "ps1", "psm1", "vbs", "py", "pyw", "js", "mjs", "cjs", "ts",
    "rb", "pl", "php", "exe", "dll", "so", "dylib", "jar", "class", "com", "msi", "scr", "lnk",
    "app", "apk", "bin", "o", "a", "wasm",
];

/// A skill found in an upload, as shown before the user confirms.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportSkill {
    pub name: String,
    pub description: String,
    /// The Markdown instructions, in full.
    pub content: String,
    pub files: Vec<ImportFile>,
    /// Things that were changed or left out of this skill (shown, not blocking).
    pub warnings: Vec<String>,
    /// Why this skill cannot be imported; empty when it can.
    pub error: Option<String>,
    /// A skill of this name exists already.
    pub conflict: bool,
}

/// A supporting file that would be kept.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportFile {
    pub path: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: u64,
    /// The file's text, in full.
    pub text: String,
}

/// Something in the upload that is not imported.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Skipped {
    pub path: String,
    pub reason: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportPreview {
    /// Hand this back to import.
    pub id: String,
    /// The uploaded file's name.
    pub source: String,
    pub skills: Vec<ImportSkill>,
    pub skipped: Vec<Skipped>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Deserialize)]
pub struct ImportDecision {
    /// The skill's name as the preview showed it.
    pub name: String,
    /// `import` (no conflict), `skip`, `overwrite` or `rename`.
    pub action: String,
    /// The new name, for `rename`.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub new_name: Option<String>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Deserialize)]
pub struct ImportBody {
    pub id: String,
    pub decisions: Vec<ImportDecision>,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportOutcome {
    pub name: String,
    /// `imported`, `overwritten`, `renamed`, `skipped` or `failed`.
    pub result: String,
    /// The name it was saved under, or why it failed.
    pub detail: String,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImportResult {
    pub outcomes: Vec<ImportOutcome>,
}

/// A skill that passed every check, kept until the user decides.
#[derive(Debug, Clone)]
struct Parsed {
    name: String,
    incoming: Incoming,
}

struct Staged {
    id: String,
    at: Instant,
    source: String,
    skills: Vec<Parsed>,
}

/// Uploads waiting for the user's decision. Kept in memory only.
#[derive(Default)]
pub struct ImportStaging {
    items: Mutex<Vec<Staged>>,
}

impl ImportStaging {
    fn put(&self, source: String, skills: Vec<Parsed>) -> Result<String, String> {
        let mut bytes = [0u8; 12];
        getrandom::fill(&mut bytes).map_err(|error| error.to_string())?;
        let id: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        items.retain(|item| item.at.elapsed() < STAGING_TTL);
        while items.len() >= MAX_STAGED {
            items.remove(0);
        }
        items.push(Staged { id: id.clone(), at: Instant::now(), source, skills });
        Ok(id)
    }

    fn take(&self, id: &str) -> Option<(String, Vec<Parsed>)> {
        let mut items = self.items.lock().unwrap_or_else(PoisonError::into_inner);
        let at = items.iter().position(|item| item.id == id)?;
        let staged = items.remove(at);
        (staged.at.elapsed() < STAGING_TTL).then_some((staged.source, staged.skills))
    }
}

/// What went wrong with an upload as a whole (Korean, for the user).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub String);

fn refuse<T>(message: impl Into<String>) -> Result<T, Refused> {
    Err(Refused(message.into()))
}

/// Reads an upload and checks it. Nothing is written.
pub fn preview(
    staging: &ImportStaging,
    store: &Skills,
    source: &str,
    bytes: &[u8],
) -> Result<ImportPreview, Refused> {
    if bytes.is_empty() {
        return refuse("빈 파일입니다.");
    }
    let (found, skipped) =
        if bytes.starts_with(b"PK") { read_zip(bytes)? } else { read_single(bytes)? };
    let existing: Vec<String> = store.list().into_iter().map(|skill| skill.name).collect();
    let mut shown = Vec::new();
    let mut parsed = Vec::new();
    for skill in found {
        let conflict = skill.error.is_none() && existing.contains(&skill.name);
        if skill.error.is_none() {
            parsed.push(Parsed {
                name: skill.name.clone(),
                incoming: Incoming {
                    name: skill.name.clone(),
                    description: skill.description.clone(),
                    body: skill.content.clone(),
                    files: skill.files.iter().map(|f| (f.path.clone(), f.text.clone())).collect(),
                },
            });
        }
        shown.push(ImportSkill { conflict, ..skill });
    }
    if shown.is_empty() {
        return refuse(
            "가져올 스킬이 없습니다. zip 안에 '스킬이름/SKILL.md' 형태의 폴더가 있어야 합니다.",
        );
    }
    let source: String = source.chars().filter(|c| !c.is_control()).take(100).collect();
    let id = staging.put(source.clone(), parsed).map_err(Refused)?;
    Ok(ImportPreview { id, source, skills: shown, skipped })
}

/// Writes the skills the user chose. Each is checked again against what exists now.
pub fn import(
    staging: &ImportStaging,
    store: &Skills,
    body: &ImportBody,
) -> Result<ImportResult, Refused> {
    let Some((source, parsed)) = staging.take(&body.id) else {
        return refuse("가져오기 요청이 만료되었습니다. 파일을 다시 올려 주세요.");
    };
    let mut outcomes = Vec::new();
    for skill in parsed {
        let decision = body.decisions.iter().find(|d| d.name == skill.name);
        let outcome = |result: &str, detail: String| ImportOutcome {
            name: skill.name.clone(),
            result: result.to_owned(),
            detail,
        };
        let Some(decision) = decision else {
            outcomes.push(outcome("skipped", "선택하지 않았습니다.".to_owned()));
            continue;
        };
        let exists = |name: &str| store.list().iter().any(|s| s.name == name);
        let mut incoming = skill.incoming.clone();
        let (replace, done) = match decision.action.as_str() {
            "skip" => {
                outcomes.push(outcome("skipped", "건너뛰었습니다.".to_owned()));
                continue;
            }
            "import" => (false, "imported"),
            "overwrite" => (true, "overwritten"),
            "rename" => {
                let new_name = decision.new_name.as_deref().unwrap_or("").trim().to_owned();
                if let Err(error) = skills::check_name(&new_name) {
                    outcomes.push(outcome("failed", name_message(&error)));
                    continue;
                }
                incoming.name = new_name;
                (false, "renamed")
            }
            other => {
                outcomes.push(outcome("failed", format!("알 수 없는 선택입니다: {other}")));
                continue;
            }
        };
        if !replace && exists(&incoming.name) {
            outcomes.push(outcome(
                "failed",
                format!("'{}' 스킬이 이미 있습니다. 덮어쓰기나 새 이름을 고르세요.", incoming.name),
            ));
            continue;
        }
        match store.install(&incoming, replace) {
            Ok(()) => {
                tracing::info!(
                    skill = %incoming.name,
                    files = incoming.files.len(),
                    action = done,
                    source = %source,
                    "skill imported by the user"
                );
                outcomes.push(outcome(done, incoming.name.clone()));
            }
            Err(error) => {
                tracing::warn!(skill = %incoming.name, %error, "skill import failed");
                outcomes.push(outcome("failed", "저장하지 못했습니다.".to_owned()));
            }
        }
    }
    Ok(ImportResult { outcomes })
}

fn name_message(error: &str) -> String {
    if error.contains("invalid skill name") {
        format!(
            "스킬 이름은 영문 소문자, 숫자, 하이픈(-)으로 {}자까지 쓸 수 있고 하이픈으로 시작하거나 끝날 수 없습니다.",
            skills::MAX_NAME_CHARS
        )
    } else {
        error.to_owned()
    }
}

type Found = (Vec<ImportSkill>, Vec<Skipped>);

fn read_single(bytes: &[u8]) -> Result<Found, Refused> {
    if bytes.len() as u64 > MAX_SKILL_FILE_BYTES {
        return refuse(format!(
            "SKILL.md가 너무 큽니다. 지시문은 {}KB까지입니다.",
            skills::MAX_BODY_BYTES / 1024
        ));
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return refuse("SKILL.md 또는 .zip 파일만 가져올 수 있습니다.");
    };
    if text.contains('\0') {
        return refuse("SKILL.md 또는 .zip 파일만 가져올 수 있습니다.");
    }
    Ok((vec![check_skill(text, None, Vec::new(), &mut Vec::new())], Vec::new()))
}

/// One entry of an archive, after its name was checked.
struct Entry {
    index: usize,
    /// Normalized name, `/`-separated, no leading or trailing slash.
    path: String,
    size: u64,
    link: bool,
}

fn read_zip(bytes: &[u8]) -> Result<Found, Refused> {
    let Ok(mut archive) = ZipArchive::new(Cursor::new(bytes)) else {
        return refuse("올바른 zip 파일이 아닙니다.");
    };
    if archive.len() > MAX_ENTRIES {
        return refuse(format!("zip 안의 항목이 너무 많습니다 (최대 {MAX_ENTRIES}개)."));
    }
    let mut skipped = Vec::new();
    let mut entries = Vec::new();
    let mut declared: u64 = 0;
    for index in 0..archive.len() {
        let Ok(file) = archive.by_index_raw(index) else {
            return refuse("zip 파일을 읽을 수 없습니다.");
        };
        let raw = String::from_utf8_lossy(file.name_raw()).into_owned();
        let path = match checked_name(&raw) {
            Ok(path) => path,
            Err(reason) => {
                return refuse(format!("안전하지 않은 항목이 있어 가져오지 않았습니다: {reason}"));
            }
        };
        if file.is_dir() || path.is_empty() {
            continue;
        }
        if is_junk(&path) {
            continue;
        }
        declared = declared.saturating_add(file.size());
        let link = file.unix_mode().is_some_and(|mode| mode & 0o170_000 == 0o120_000);
        if file.encrypted() {
            skipped
                .push(Skipped {
                    path, reason: "암호가 걸린 파일은 가져오지 않습니다.".to_owned()
                });
            continue;
        }
        entries.push(Entry { index, path, size: file.size(), link });
    }
    if declared > MAX_UNPACKED_BYTES {
        return refuse("압축을 풀면 너무 큽니다 (최대 16MB).");
    }

    let layout = layout(&entries);
    let mut unpacked: u64 = 0;
    let mut found = Vec::new();
    let claimed: Vec<usize> = layout.iter().flat_map(|root| root.members.clone()).collect();
    for entry in &entries {
        if !claimed.contains(&entry.index) {
            skipped.push(Skipped {
                path: entry.path.clone(),
                reason: "SKILL.md가 있는 스킬 폴더 밖의 파일입니다.".to_owned(),
            });
        }
    }
    if layout.len() > MAX_SKILLS {
        return refuse(format!("스킬이 너무 많습니다 (최대 {MAX_SKILLS}개)."));
    }
    for root in layout {
        let mut warnings = Vec::new();
        let mut files: Vec<ImportFile> = Vec::new();
        let mut skill_text: Option<Result<String, String>> = None;
        let mut total: usize = 0;
        for &index in &root.members {
            let entry = entries.iter().find(|e| e.index == index).expect("member of the layout");
            let relative = entry.path[root.prefix.len()..].to_owned();
            let is_skill_file = relative == "SKILL.md";
            if entry.link {
                skipped.push(Skipped {
                    path: entry.path.clone(),
                    reason: "링크는 가져오지 않습니다.".to_owned(),
                });
                continue;
            }
            if !is_skill_file {
                if let Some(reason) = unsupported(&relative, entry.size) {
                    skipped.push(Skipped { path: entry.path.clone(), reason });
                    continue;
                }
                if files.len() >= skills::MAX_SUPPORT_FILES
                    || total + entry.size as usize > skills::MAX_SUPPORT_TOTAL_BYTES
                {
                    skipped.push(Skipped {
                        path: entry.path.clone(),
                        reason: format!(
                            "보조 파일은 스킬당 {}개, 합계 {}KB까지입니다.",
                            skills::MAX_SUPPORT_FILES,
                            skills::MAX_SUPPORT_TOTAL_BYTES / 1024
                        ),
                    });
                    continue;
                }
                if files.iter().any(|f| f.path.eq_ignore_ascii_case(&relative)) {
                    skipped.push(Skipped {
                        path: entry.path.clone(),
                        reason: "대소문자만 다른 같은 이름의 파일이 이미 있습니다.".to_owned(),
                    });
                    continue;
                }
            } else if entry.size > MAX_SKILL_FILE_BYTES {
                skill_text = Some(Err(format!(
                    "SKILL.md가 너무 큽니다. 지시문은 {}KB까지입니다.",
                    skills::MAX_BODY_BYTES / 1024
                )));
                continue;
            }
            // The headers may lie about sizes, so what is actually read is capped too.
            let limit = if is_skill_file {
                MAX_SKILL_FILE_BYTES
            } else {
                skills::MAX_SUPPORT_FILE_BYTES as u64
            };
            let Ok(file) = archive.by_index(entry.index) else {
                skipped.push(Skipped {
                    path: entry.path.clone(),
                    reason: "읽을 수 없는 파일입니다.".to_owned(),
                });
                continue;
            };
            let mut data = Vec::new();
            if file.take(limit + 1).read_to_end(&mut data).is_err() || data.len() as u64 > limit {
                if is_skill_file {
                    skill_text = Some(Err("SKILL.md를 읽을 수 없거나 너무 큽니다.".to_owned()));
                } else {
                    skipped.push(Skipped {
                        path: entry.path.clone(),
                        reason: "읽을 수 없거나 너무 큰 파일입니다.".to_owned(),
                    });
                }
                continue;
            }
            unpacked += data.len() as u64;
            if unpacked > MAX_UNPACKED_BYTES {
                return refuse("압축을 풀면 너무 큽니다 (최대 16MB).");
            }
            match String::from_utf8(data) {
                Ok(text) if !text.contains('\0') => {
                    if is_skill_file {
                        skill_text = Some(Ok(text));
                    } else {
                        total += text.len();
                        files.push(ImportFile { path: relative, size: text.len() as u64, text });
                    }
                }
                _ if is_skill_file => {
                    skill_text = Some(Err("SKILL.md가 텍스트 파일이 아닙니다.".to_owned()));
                }
                _ => skipped.push(Skipped {
                    path: entry.path.clone(),
                    reason: "텍스트 파일이 아닙니다.".to_owned(),
                }),
            }
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let folder =
            Some(root.prefix.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_owned())
                .filter(|f| !f.is_empty());
        let skill = match skill_text {
            Some(Ok(text)) => check_skill(&text, folder.as_deref(), files, &mut warnings),
            Some(Err(error)) => failed_skill(folder.as_deref().unwrap_or("SKILL.md"), error),
            None => failed_skill(
                folder.as_deref().unwrap_or("SKILL.md"),
                "SKILL.md를 읽지 못했습니다.".to_owned(),
            ),
        };
        let mut skill = skill;
        skill.warnings.extend(warnings);
        found.push(skill);
    }
    // The same name twice would silently drop one of them.
    let mut seen: Vec<String> = Vec::new();
    for skill in &mut found {
        if skill.error.is_none() {
            if seen.contains(&skill.name) {
                skill.error = Some("같은 이름의 스킬이 파일 안에 두 번 있습니다.".to_owned());
            } else {
                seen.push(skill.name.clone());
            }
        }
    }
    Ok((found, skipped))
}

/// A skill folder of an archive: its prefix (`""` or `"name/"`) and the entries inside it.
struct Root {
    prefix: String,
    members: Vec<usize>,
}

/// Finds the skill folders: a `SKILL.md` at the top makes the whole archive one skill;
/// otherwise each folder that holds a `SKILL.md` directly is a skill, and when the archive
/// wraps its skills in one more folder, that is looked through.
fn layout(entries: &[Entry]) -> Vec<Root> {
    let depth = |path: &str| path.matches('/').count();
    let skill_files = |wanted: usize| -> Vec<&Entry> {
        entries
            .iter()
            .filter(|e| depth(&e.path) == wanted && e.path.rsplit('/').next() == Some("SKILL.md"))
            .collect()
    };
    if !skill_files(0).is_empty() {
        return vec![Root {
            prefix: String::new(),
            members: entries.iter().map(|e| e.index).collect(),
        }];
    }
    let mut roots = skill_files(1);
    if roots.is_empty() {
        roots = skill_files(2);
    }
    roots
        .into_iter()
        .map(|skill_file| {
            let prefix = skill_file.path[..skill_file.path.len() - "SKILL.md".len()].to_owned();
            let members =
                entries.iter().filter(|e| e.path.starts_with(&prefix)).map(|e| e.index).collect();
            Root { prefix, members }
        })
        .collect()
}

/// A supporting file the importer does not keep, and why; `None` when it is acceptable.
fn unsupported(relative: &str, size: u64) -> Option<String> {
    let extension = relative.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    if extension.as_deref().is_some_and(|e| SCRIPT_EXTENSIONS.contains(&e)) {
        return Some("스크립트와 실행 파일은 가져오지 않습니다.".to_owned());
    }
    if skills::check_support_path(relative).is_err() {
        let known = extension.as_deref().is_some_and(|e| skills::SUPPORT_EXTENSIONS.contains(&e));
        return Some(if known {
            "파일 이름이나 폴더 깊이가 허용되지 않습니다.".to_owned()
        } else {
            "텍스트 문서(md, txt, json, yaml, csv 등)만 가져옵니다.".to_owned()
        });
    }
    (size > skills::MAX_SUPPORT_FILE_BYTES as u64)
        .then(|| format!("보조 파일은 {}KB까지입니다.", skills::MAX_SUPPORT_FILE_BYTES / 1024))
}

fn is_junk(path: &str) -> bool {
    path.starts_with("__MACOSX/")
        || path.split('/').any(|part| matches!(part, ".DS_Store" | "Thumbs.db" | "desktop.ini"))
}

/// The entry name with `\` turned into `/`, or why it cannot be accepted. Absolute names and
/// names that climb out of the folder (`..`) are not accepted.
fn checked_name(raw: &str) -> Result<String, String> {
    let shown: String = raw.chars().filter(|c| !c.is_control()).take(80).collect();
    if raw.chars().any(|c| c == '\0' || (c.is_control() && c != '\t')) {
        return Err(format!("'{shown}' 이름에 제어 문자가 있습니다."));
    }
    let name = raw.replace('\\', "/");
    let bytes = name.as_bytes();
    if name.starts_with('/')
        || (bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic())
    {
        return Err(format!("'{shown}' 은(는) 절대 경로입니다."));
    }
    if name.split('/').any(|part| part == "..") {
        return Err(format!("'{shown}' 은(는) 폴더 밖으로 나가는 경로입니다."));
    }
    let parts: Vec<&str> = name.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    Ok(parts.join("/"))
}

fn failed_skill(name: &str, error: String) -> ImportSkill {
    ImportSkill {
        name: name.to_owned(),
        description: String::new(),
        content: String::new(),
        files: Vec::new(),
        warnings: Vec::new(),
        error: Some(error),
        conflict: false,
    }
}

/// Reads one `SKILL.md` and applies the skill rules. `folder` is the name of the folder it
/// came in; `files` are its supporting files already kept.
fn check_skill(
    text: &str,
    folder: Option<&str>,
    files: Vec<ImportFile>,
    warnings: &mut Vec<String>,
) -> ImportSkill {
    let label = folder.unwrap_or("SKILL.md");
    let header = match skills::parse_header(text) {
        Ok(header) => header,
        Err(reason) => return failed_skill(label, format!("헤더를 읽을 수 없습니다: {reason}")),
    };
    let Some(name) = header.name.filter(|n| !n.is_empty()) else {
        return failed_skill(label, "헤더에 name이 없습니다.".to_owned());
    };
    let fail = |error: String| ImportSkill { name: name.clone(), ..failed_skill(&name, error) };
    if let Err(error) = skills::check_name(&name) {
        return fail(name_message(&error));
    }
    let Some(description) = header.description.filter(|d| !d.is_empty()) else {
        return fail("헤더에 description이 없습니다.".to_owned());
    };
    if description.chars().any(char::is_control) {
        return fail("설명에 제어 문자가 있습니다.".to_owned());
    }
    let description = if description.chars().count() > skills::MAX_DESCRIPTION_CHARS {
        warnings.push(format!(
            "설명이 {}자를 넘어 앞부분만 가져옵니다.",
            skills::MAX_DESCRIPTION_CHARS
        ));
        description.chars().take(skills::MAX_DESCRIPTION_CHARS).collect()
    } else {
        description
    };
    if header.body.trim().is_empty() {
        return fail("지시문(본문)이 비어 있습니다.".to_owned());
    }
    if header.body.len() > skills::MAX_BODY_BYTES {
        return fail(format!(
            "지시문이 너무 깁니다. {}KB까지 저장할 수 있습니다.",
            skills::MAX_BODY_BYTES / 1024
        ));
    }
    if let Some(folder) = folder.filter(|f| *f != name) {
        warnings.push(format!("폴더 이름({folder})과 name({name})이 다릅니다. name을 씁니다."));
    }
    if !header.other_keys.is_empty() {
        warnings.push(format!(
            "헤더의 다음 항목은 가져오지 않습니다: {}.",
            header.other_keys.join(", ")
        ));
    }
    ImportSkill {
        name,
        description,
        content: header.body,
        files,
        warnings: Vec::new(),
        error: None,
        conflict: false,
    }
}

// ----- export -----

/// A `.zip` with one folder per skill: `<name>/SKILL.md` and its supporting files.
pub fn export(store: &Skills, names: &[String]) -> Result<Vec<u8>, String> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for name in names {
        let text = store.raw(name)?;
        let mut add = |path: String, data: &str| -> Result<(), String> {
            writer.start_file(path, options).map_err(|e| e.to_string())?;
            writer.write_all(data.as_bytes()).map_err(|e| e.to_string())
        };
        add(format!("{name}/SKILL.md"), &text)?;
        for file in store.support_files(name)? {
            let data = store.read_support(name, &file.path)?;
            add(format!("{name}/{}", file.path), &data)?;
        }
    }
    let cursor = writer.finish().map_err(|e| e.to_string())?;
    Ok(cursor.into_inner())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn store() -> (tempfile::TempDir, Skills) {
        let dir = tempfile::tempdir().expect("temp dir");
        let skills = Skills::new(dir.path().join("skills"));
        (dir, skills)
    }

    fn skill_md(name: &str, body: &str) -> String {
        format!("---\nname: {name}\ndescription: Does {name}.\n---\n\n{body}\n")
    }

    fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, options).expect("start");
            writer.write_all(data).expect("write");
        }
        writer.finish().expect("finish").into_inner()
    }

    fn preview_of(entries: &[(&str, &[u8])]) -> Result<ImportPreview, Refused> {
        let (_dir, store) = store();
        preview(&ImportStaging::default(), &store, "skills.zip", &zip_of(entries))
    }

    #[test]
    fn exports_one_folder_per_skill_and_imports_the_same_layout_back() {
        let (_dir, source) = store();
        source
            .install(
                &Incoming {
                    name: "export-pdf".into(),
                    description: "Export to PDF".into(),
                    body: "1. Open\n2. Export".into(),
                    files: vec![("refs/api.md".into(), "# API".into())],
                },
                false,
            )
            .expect("install");
        source
            .install(
                &Incoming {
                    name: "weekly".into(),
                    description: "Weekly report".into(),
                    body: "Write it".into(),
                    files: Vec::new(),
                },
                false,
            )
            .expect("install");
        let bytes =
            export(&source, &["export-pdf".to_owned(), "weekly".to_owned()]).expect("export");

        let mut archive = ZipArchive::new(Cursor::new(&bytes)).expect("zip");
        let mut names: Vec<String> = (0..archive.len())
            .map(|i| {
                String::from_utf8_lossy(archive.by_index(i).expect("entry").name_raw()).into_owned()
            })
            .collect();
        names.sort();
        assert_eq!(names, ["export-pdf/SKILL.md", "export-pdf/refs/api.md", "weekly/SKILL.md"]);
        let mut text = String::new();
        archive
            .by_name("export-pdf/SKILL.md")
            .expect("file")
            .read_to_string(&mut text)
            .expect("text");
        assert!(text.starts_with("---\nname: export-pdf\ndescription: Export to PDF\n---\n"));

        let (_other, target) = store();
        let staging = ImportStaging::default();
        let shown = preview(&staging, &target, "back.zip", &bytes).expect("preview");
        assert_eq!(shown.skills.len(), 2);
        assert!(shown.skipped.is_empty());
        let pdf = shown.skills.iter().find(|s| s.name == "export-pdf").expect("pdf");
        assert_eq!(pdf.description, "Export to PDF");
        assert_eq!(pdf.content, "1. Open\n2. Export");
        assert_eq!(pdf.files[0].path, "refs/api.md");
        assert!(!pdf.conflict && pdf.error.is_none());
    }

    #[test]
    fn a_single_skill_md_is_previewed_and_imported() {
        let (dir, store) = store();
        let staging = ImportStaging::default();
        let text = skill_md("one-file", "Steps");
        let shown = preview(&staging, &store, "SKILL.md", text.as_bytes()).expect("preview");
        assert_eq!(shown.skills.len(), 1);
        assert_eq!(shown.skills[0].name, "one-file");
        assert!(!dir.path().join("skills").exists(), "a preview writes nothing");
        let body = ImportBody {
            id: shown.id,
            decisions: vec![ImportDecision {
                name: "one-file".into(),
                action: "import".into(),
                new_name: None,
            }],
        };
        let result = import(&staging, &store, &body).expect("import");
        assert_eq!(result.outcomes[0].result, "imported");
        assert_eq!(store.read("one-file").expect("read").1, "Steps");
        assert!(import(&staging, &store, &body).is_err(), "a preview can be confirmed once");
    }

    #[test]
    fn imports_are_logged_in_the_history_as_user_changes() {
        let (dir, store) = store();
        let history = kairos_tools::memory::History {
            dir: skills::history_dir(&dir.path().join("skills")).expect("dir"),
            time: "2026-11-24T10:00:00+09:00".to_owned(),
            task: None,
            origin: Some("user".to_owned()),
        };
        let store = store.with_history(history);
        let staging = ImportStaging::default();
        let shown = preview(&staging, &store, "SKILL.md", skill_md("logged", "x").as_bytes())
            .expect("preview");
        let body = ImportBody {
            id: shown.id,
            decisions: vec![ImportDecision {
                name: "logged".into(),
                action: "import".into(),
                new_name: None,
            }],
        };
        import(&staging, &store, &body).expect("import");
        let log = fs::read_to_string(dir.path().join("skills-history/log.jsonl")).expect("log");
        let entry: serde_json::Value =
            serde_json::from_str(log.lines().next().expect("line")).expect("json");
        assert_eq!(entry["origin"], "user");
        assert_eq!(entry["command"], "import");
        assert_eq!(entry["name"], "logged");
    }

    #[test]
    fn archives_that_climb_out_or_use_absolute_paths_are_refused_whole() {
        for bad in [
            "../evil/SKILL.md",
            "ok/../../evil/SKILL.md",
            "/etc/evil/SKILL.md",
            "C:\\evil\\SKILL.md",
            "c:/evil/SKILL.md",
            "ok\\..\\..\\SKILL.md",
            "a/b/../../../c.md",
        ] {
            let good = skill_md("fine", "x");
            let result = preview_of(&[("fine/SKILL.md", good.as_bytes()), (bad, b"x")]);
            let Err(Refused(message)) = result else { panic!("{bad} was accepted") };
            assert!(message.contains("안전하지 않은"), "{bad}: {message}");
        }
    }

    #[test]
    fn size_and_count_limits_refuse_the_archive() {
        let many: Vec<(String, Vec<u8>)> = (0..=MAX_ENTRIES)
            .map(|i| (format!("s{i}/SKILL.md"), skill_md(&format!("s{i}"), "x").into_bytes()))
            .collect();
        let refs: Vec<(&str, &[u8])> =
            many.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
        assert!(preview_of(&refs).expect_err("too many entries").0.contains("항목이 너무 많"));

        let few: Vec<(String, Vec<u8>)> = (0..=MAX_SKILLS)
            .map(|i| (format!("s{i}/SKILL.md"), skill_md(&format!("s{i}"), "x").into_bytes()))
            .collect();
        let refs: Vec<(&str, &[u8])> =
            few.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
        assert!(preview_of(&refs).expect_err("too many skills").0.contains("스킬이 너무 많"));

        // Compresses to almost nothing but is far too big unpacked.
        let big = vec![b'a'; 3 * 1024 * 1024];
        let entries: Vec<(String, &[u8])> =
            (0..8).map(|i| (format!("big/refs/f{i}.md"), big.as_slice())).collect();
        let mut all: Vec<(&str, &[u8])> = entries.iter().map(|(n, d)| (n.as_str(), *d)).collect();
        let skill = skill_md("big", "x");
        all.push(("big/SKILL.md", skill.as_bytes()));
        assert!(preview_of(&all).expect_err("too large unpacked").0.contains("너무 큽니다"));

        assert!(preview(&ImportStaging::default(), &store().1, "x.zip", b"").is_err());
        assert!(preview_of(&[]).is_err());
    }

    #[test]
    fn a_skill_file_that_is_too_large_or_malformed_is_listed_as_not_importable() {
        let huge = skill_md("huge", &"x".repeat(skills::MAX_BODY_BYTES + 10));
        let no_header = "just text";
        let no_name = "---\ndescription: d\n---\nbody";
        let bad_name = skill_md("Bad Name", "x");
        let no_body = "---\nname: empty\ndescription: d\n---\n";
        let fine = skill_md("fine", "x");
        let shown = preview_of(&[
            ("huge/SKILL.md", huge.as_bytes()),
            ("nohead/SKILL.md", no_header.as_bytes()),
            ("noname/SKILL.md", no_name.as_bytes()),
            ("badname/SKILL.md", bad_name.as_bytes()),
            ("empty/SKILL.md", no_body.as_bytes()),
            ("fine/SKILL.md", fine.as_bytes()),
        ])
        .expect("preview");
        assert_eq!(shown.skills.len(), 6);
        let errors: Vec<bool> = shown.skills.iter().map(|s| s.error.is_some()).collect();
        assert_eq!(errors.iter().filter(|e| **e).count(), 5, "{:?}", shown.skills);
        assert!(shown.skills.iter().find(|s| s.name == "fine").expect("fine").error.is_none());
        let bad = shown.skills.iter().find(|s| s.name == "Bad Name").expect("bad name");
        assert!(bad.error.as_deref().expect("error").contains("스킬 이름은"));
    }

    #[test]
    fn executables_and_unknown_files_are_skipped_and_listed() {
        let skill = skill_md("tools", "Use refs");
        let long_name = format!("tools/refs/{}.md", "n".repeat(70));
        let shown = preview_of(&[
            ("tools/SKILL.md", skill.as_bytes()),
            ("tools/refs/guide.md", b"# Guide"),
            ("tools/data/table.csv", b"a,b"),
            ("tools/run.sh", b"#!/bin/sh\nrm -rf /"),
            ("tools/setup.ps1", b"Remove-Item"),
            ("tools/helper.py", b"print(1)"),
            ("tools/bin/tool.exe", b"MZ\x90\x00"),
            ("tools/logo.png", b"\x89PNG\r\n"),
            ("tools/notes.md.exe", b"x"),
            ("tools/binary.txt", b"\x00\x01\x02 not text"),
            ("tools/a/b/c/d.md", b"too deep"),
            ("tools/sp ace.md", b"bad name"),
            (long_name.as_str(), b"long name"),
            ("outside.md", b"not in a skill folder"),
            ("__MACOSX/tools/._SKILL.md", b"junk"),
            ("tools/.DS_Store", b"junk"),
        ])
        .expect("preview");
        let skill = &shown.skills[0];
        let kept: Vec<&str> = skill.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(kept, ["data/table.csv", "refs/guide.md"]);
        let skipped: Vec<&str> = shown.skipped.iter().map(|s| s.path.as_str()).collect();
        for expected in [
            "tools/run.sh",
            "tools/setup.ps1",
            "tools/helper.py",
            "tools/bin/tool.exe",
            "tools/logo.png",
            "tools/notes.md.exe",
            "tools/binary.txt",
            "tools/a/b/c/d.md",
            "tools/sp ace.md",
            "outside.md",
        ] {
            assert!(skipped.contains(&expected), "{expected} not listed: {skipped:?}");
        }
        assert!(skipped.iter().any(|p| p.ends_with(".md") && p.len() > 70), "{skipped:?}");
        assert!(!skipped.iter().any(|p| p.contains("__MACOSX") || p.contains(".DS_Store")));
        let script = shown.skipped.iter().find(|s| s.path == "tools/run.sh").expect("script");
        assert!(script.reason.contains("스크립트"));
    }

    #[test]
    fn limits_on_supporting_files_are_applied() {
        let skill = skill_md("refs", "x");
        let big = vec![b'a'; skills::MAX_SUPPORT_FILE_BYTES + 1];
        let ok = vec![b'b'; 1000];
        let mut entries: Vec<(String, Vec<u8>)> = vec![
            ("refs/SKILL.md".to_owned(), skill.into_bytes()),
            ("refs/big.md".to_owned(), big),
            ("refs/dup.md".to_owned(), ok.clone()),
            ("refs/DUP.md".to_owned(), ok.clone()),
        ];
        for i in 0..skills::MAX_SUPPORT_FILES + 2 {
            entries.push((format!("refs/f{i}.md"), ok.clone()));
        }
        let refs: Vec<(&str, &[u8])> =
            entries.iter().map(|(n, d)| (n.as_str(), d.as_slice())).collect();
        let shown = preview_of(&refs).expect("preview");
        assert_eq!(shown.skills[0].files.len(), skills::MAX_SUPPORT_FILES);
        let reasons: Vec<&str> = shown.skipped.iter().map(|s| s.reason.as_str()).collect();
        assert!(reasons.iter().any(|r| r.contains("64KB")), "{reasons:?}");
        assert!(reasons.iter().any(|r| r.contains("대소문자")), "{reasons:?}");
        assert!(reasons.iter().any(|r| r.contains("스킬당")), "{reasons:?}");
    }

    #[test]
    fn conflicts_are_shown_and_each_choice_does_what_it_says() {
        let (_dir, store) = store();
        store
            .install(
                &Incoming {
                    name: "taken".into(),
                    description: "Old".into(),
                    body: "old body".into(),
                    files: vec![("old.md".into(), "o".into())],
                },
                false,
            )
            .expect("install");
        let staging = ImportStaging::default();
        let build = || {
            zip_of(&[
                ("taken/SKILL.md", skill_md("taken", "new body").as_bytes()),
                ("taken/new.md", b"n"),
                ("other/SKILL.md", skill_md("other", "other body").as_bytes()),
                ("third/SKILL.md", skill_md("third", "third body").as_bytes()),
            ])
        };
        let shown = preview(&staging, &store, "x.zip", &build()).expect("preview");
        let conflicts: Vec<(&str, bool)> =
            shown.skills.iter().map(|s| (s.name.as_str(), s.conflict)).collect();
        assert_eq!(conflicts, [("taken", true), ("other", false), ("third", false)]);

        let decide = |name: &str, action: &str, new_name: Option<&str>| ImportDecision {
            name: name.into(),
            action: action.into(),
            new_name: new_name.map(str::to_owned),
        };
        // Skip keeps the old one; a plain import over an existing skill is refused.
        let body = ImportBody {
            id: shown.id.clone(),
            decisions: vec![decide("taken", "import", None), decide("other", "skip", None)],
        };
        let result = import(&staging, &store, &body).expect("import");
        let by_name =
            |name: &str| result.outcomes.iter().find(|o| o.name == name).expect("outcome");
        assert_eq!(by_name("taken").result, "failed");
        assert_eq!(by_name("other").result, "skipped");
        assert_eq!(by_name("third").result, "skipped", "undecided skills are not imported");
        assert_eq!(store.read("taken").expect("read").1, "old body");
        assert!(store.read("other").is_err());

        // Overwrite replaces the skill and its supporting files; rename keeps both.
        let shown = preview(&staging, &store, "x.zip", &build()).expect("preview");
        let body = ImportBody {
            id: shown.id,
            decisions: vec![
                decide("taken", "overwrite", None),
                decide("other", "rename", Some("renamed-copy")),
                decide("third", "rename", Some("Bad Name")),
            ],
        };
        let result = import(&staging, &store, &body).expect("import");
        let by_name =
            |name: &str| result.outcomes.iter().find(|o| o.name == name).expect("outcome");
        assert_eq!(by_name("taken").result, "overwritten");
        assert_eq!(by_name("other").result, "renamed");
        assert_eq!(by_name("other").detail, "renamed-copy");
        assert_eq!(by_name("third").result, "failed");
        assert_eq!(store.read("taken").expect("read").1, "new body");
        let files: Vec<String> =
            store.support_files("taken").expect("files").into_iter().map(|f| f.path).collect();
        assert_eq!(files, ["new.md"]);
        assert_eq!(store.read("renamed-copy").expect("renamed").1, "other body");
        assert!(store.read("other").is_err() && store.read("third").is_err());

        // Renaming onto a name that exists is refused too.
        let shown = preview(&staging, &store, "x.zip", &build()).expect("preview");
        let body =
            ImportBody { id: shown.id, decisions: vec![decide("other", "rename", Some("taken"))] };
        let result = import(&staging, &store, &body).expect("import");
        let other = result.outcomes.iter().find(|o| o.name == "other").expect("outcome");
        assert_eq!(other.result, "failed");
        assert_eq!(store.read("taken").expect("read").1, "new body");
    }

    #[test]
    fn headers_from_other_tools_and_wrapper_folders_are_understood() {
        let long = "d".repeat(500);
        let text = format!(
            "---\nname: wrapped\ndescription: >\n  {long}\nlicense: MIT\nallowed-tools: Bash\n---\nBody"
        );
        let shown = preview_of(&[("pack/wrapped/SKILL.md", text.as_bytes())]).expect("preview");
        let skill = &shown.skills[0];
        assert_eq!(skill.name, "wrapped");
        assert_eq!(skill.description.chars().count(), skills::MAX_DESCRIPTION_CHARS);
        assert!(skill.warnings.iter().any(|w| w.contains("앞부분만")));
        assert!(skill.warnings.iter().any(|w| w.contains("allowed-tools")));
        let mismatch = preview_of(&[("folder/SKILL.md", skill_md("other-name", "x").as_bytes())])
            .expect("preview");
        assert!(mismatch.skills[0].warnings.iter().any(|w| w.contains("다릅니다")));
        let duplicate = preview_of(&[
            ("a/SKILL.md", skill_md("same", "x").as_bytes()),
            ("b/SKILL.md", skill_md("same", "y").as_bytes()),
        ])
        .expect("preview");
        assert_eq!(duplicate.skills.iter().filter(|s| s.error.is_some()).count(), 1);
    }

    #[test]
    fn not_a_skill_or_an_archive_is_refused() {
        let (_dir, store) = store();
        let staging = ImportStaging::default();
        assert!(preview(&staging, &store, "x.bin", &[0xff, 0xfe, 0, 1, 2]).is_err());
        assert!(preview(&staging, &store, "x.zip", b"PK\x03\x04 truncated").is_err());
        assert!(
            preview(&staging, &store, "x.md", b"no header at all").is_ok(),
            "reported as a skill that cannot be imported"
        );
        let shown = preview(&staging, &store, "x.md", b"no header at all").expect("preview");
        assert!(shown.skills[0].error.is_some());
        // An archive without a SKILL.md has nothing to import.
        assert!(preview_of(&[("readme.md", b"hi")]).is_err());
    }
}
