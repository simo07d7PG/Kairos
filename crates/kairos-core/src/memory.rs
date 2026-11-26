//! What Kairos keeps about the owner between sessions: the profile and the notes, each line
//! with where it came from, and the history of every change.
//!
//! - **Profile** (`profile.json` in the data directory): short lines that every session opens
//!   with: how to address him, his work, people, key folders, how he wants reports, standing
//!   instructions, what not to mention, and a section the harness writes about the PC. It is
//!   bounded (about 1,500 tokens) and deduplicated. Facts from outside (web, mail, the screen)
//!   never enter it.
//! - **Notes** (`memories/notes.json`): everything else worth keeping, by topic, searched with
//!   `recall` rather than loaded whole. Free-form files an earlier version kept in `memories/`
//!   are carried over once as notes (source `earlier`) and set aside in `memories/.imported`.
//!
//! Every line carries its provenance: the source (he said it, seen in his files, from outside,
//! inferred and confirmed, from the PC, carried over), when, who wrote it, and the thread entry
//! it came from. Every change is appended to `memory-history/changes.jsonl` with the line
//! before and after, so any version can be restored. Writes from a run pass the approval policy
//! in `agent/tools.rs` first; these functions only keep the records.

use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::proactive::{StoreError, one_line, read_json, with_lock, write_json};

pub const PROFILE_FILE: &str = "profile.json";
/// A profile written by hand (or an earlier placeholder), carried over once.
pub const LEGACY_PROFILE: &str = "profile.md";
/// The notes, inside the memory folder.
pub const NOTES_FILE: &str = "notes.json";
/// Where carried-over memory files are set aside, inside the memory folder (hidden).
pub const IMPORTED_DIR: &str = ".imported";
const HISTORY_DIR: &str = "memory-history";
const HISTORY_FILE: &str = "changes.jsonl";
/// The history log is rotated once it is this big; one old log is kept.
const HISTORY_MAX_BYTES: u64 = 1024 * 1024;
/// The profile's size bound, in estimated tokens.
pub const MAX_PROFILE_TOKENS: usize = 1500;
/// Longest profile line, in characters.
pub const MAX_LINE_CHARS: usize = 300;
/// Longest note, in characters.
pub const MAX_NOTE_CHARS: usize = 2000;
pub const MAX_TOPIC_CHARS: usize = 60;
/// Most notes kept.
pub const MAX_NOTES: usize = 3000;
/// Lines the harness writes about the PC at most.
const MAX_PC_LINES: usize = 8;

/// Where a line lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    Profile,
    Note,
}

/// A section of the profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    /// How to address him, and what he calls Kairos.
    Address,
    Work,
    People,
    Folders,
    Reports,
    Standing,
    /// Things not to mention, and kinds of message he does not want.
    Quiet,
    /// Written by the harness from its look at the PC.
    Pc,
}

impl Section {
    pub const ALL: [Section; 8] = [
        Self::Address,
        Self::Work,
        Self::People,
        Self::Folders,
        Self::Reports,
        Self::Standing,
        Self::Quiet,
        Self::Pc,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Address => "address",
            Self::Work => "work",
            Self::People => "people",
            Self::Folders => "folders",
            Self::Reports => "reports",
            Self::Standing => "standing",
            Self::Quiet => "quiet",
            Self::Pc => "pc",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|section| section.as_str() == text)
    }

    /// The heading the opener shows.
    fn title(self) -> &'static str {
        match self {
            Self::Address => "How to address him",
            Self::Work => "His work",
            Self::People => "People",
            Self::Folders => "Key folders",
            Self::Reports => "How he wants reports",
            Self::Standing => "Standing instructions",
            Self::Quiet => "Not to mention",
            Self::Pc => "This PC (Kairos's own read-only look)",
        }
    }
}

/// Where a line came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// He said it.
    Owner,
    /// Seen in his files.
    Observed,
    /// From the web, mail, a connected service or the screen. Notes only.
    Outside,
    /// Proposed by the daily consolidation and confirmed by him.
    Inferred,
    /// Written by the harness from its look at the PC.
    Pc,
    /// Carried over from an earlier version's files.
    Earlier,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Observed => "observed",
            Self::Outside => "outside",
            Self::Inferred => "inferred",
            Self::Pc => "pc",
            Self::Earlier => "earlier",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Owner, Self::Observed, Self::Outside, Self::Inferred, Self::Pc, Self::Earlier]
            .into_iter()
            .find(|source| source.as_str() == text)
    }

    /// How the opener and recall say it.
    pub fn words(self) -> &'static str {
        match self {
            Self::Owner => "he said",
            Self::Observed => "seen in his files",
            Self::Outside => "from outside",
            Self::Inferred => "inferred, he confirmed",
            Self::Pc => "from the PC",
            Self::Earlier => "from an earlier file",
        }
    }
}

/// A kind of unsolicited message a `quiet` line stops. The harness, not the model, holds them
/// back, so "이런 건 알리지 마" keeps working whatever a later session reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mute {
    /// Names of new files in Downloads and Desktop when he returns.
    NewFiles,
    /// Things put aside long ago and never emptied.
    HeldReminders,
    /// What finished while he was away, told when he returns.
    DailySummary,
    /// News from a promise's probe: held for his return instead of interrupting.
    ProbeNews,
}

impl Mute {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NewFiles => "new_files",
            Self::HeldReminders => "held_reminders",
            Self::DailySummary => "daily_summary",
            Self::ProbeNews => "probe_news",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::NewFiles, Self::HeldReminders, Self::DailySummary, Self::ProbeNews]
            .into_iter()
            .find(|mute| mute.as_str() == text)
    }
}

/// One kept line: a profile sentence or a note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    /// `P3` in the profile, `N12` in the notes.
    pub id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section: Option<Section>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    pub source: Source,
    /// When it was written (RFC 3339 with the owner's offset).
    pub at: String,
    /// Who wrote it: `desk`, `job`, `owner` (his own edit), `consolidation`, `onboarding`,
    /// `kairos` (the harness) or `import`.
    #[serde(default)]
    pub by: String,
    /// The thread entry it came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seq: Option<u64>,
    /// The job that wrote it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mutes: Option<Mute>,
}

impl Line {
    pub fn place(&self) -> Place {
        if self.id.starts_with('P') { Place::Profile } else { Place::Note }
    }

    /// The date part of `at`, `YYYY-MM-DD`.
    pub fn day(&self) -> &str {
        self.at.get(..10).unwrap_or(&self.at)
    }
}

/// Who writes, and from where.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Provenance {
    /// RFC 3339, from the clock the run reads.
    pub at: String,
    pub by: String,
    pub seq: Option<u64>,
    pub job: Option<String>,
}

/// A line to keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewLine {
    pub place: Place,
    pub text: String,
    pub section: Option<Section>,
    pub topic: Option<String>,
    pub source: Source,
    pub mutes: Option<Mute>,
    /// The id of the line this one replaces.
    pub replaces: Option<String>,
}

/// What a write did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
    Added(Line),
    Replaced {
        before: Line,
        after: Line,
    },
    /// The same thing is already kept; nothing changed.
    Duplicate(Line),
}

impl Written {
    pub fn line(&self) -> &Line {
        match self {
            Self::Added(line) | Self::Duplicate(line) => line,
            Self::Replaced { after, .. } => after,
        }
    }
}

/// One change in the history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub at: String,
    /// `added`, `replaced`, `edited`, `forgotten`, `restored`, `cancelled` or `imported`.
    pub action: String,
    pub id: String,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub before: Option<Line>,
    #[serde(default)]
    pub after: Option<Line>,
}

/// One version of a line, as its history shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub at: String,
    /// A change's action, or `earlier` for the text the oldest kept change started from.
    pub action: String,
    pub by: String,
    /// The line as it stood after this version; `None` when it was taken away.
    pub line: Option<Line>,
    /// What was taken away, when it was.
    pub gone: Option<Line>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Book {
    #[serde(default)]
    next: u64,
    #[serde(default)]
    lines: Vec<Line>,
    /// Earlier files carried over (memory files, the hand-written profile).
    #[serde(default)]
    imported: Vec<String>,
}

/// The profile and the notes of one data directory.
#[derive(Debug, Clone)]
pub struct MemoryStore {
    profile: PathBuf,
    notes: PathBuf,
    memories: PathBuf,
    root: PathBuf,
}

impl MemoryStore {
    /// The store of the data directory `root`, whose notes live in `memories`.
    pub fn new(root: &Path, memories: &Path) -> Self {
        Self {
            profile: root.join(PROFILE_FILE),
            notes: memories.join(NOTES_FILE),
            memories: memories.to_path_buf(),
            root: root.to_path_buf(),
        }
    }

    fn path(&self, place: Place) -> &Path {
        match place {
            Place::Profile => &self.profile,
            Place::Note => &self.notes,
        }
    }

    pub fn profile_path(&self) -> &Path {
        &self.profile
    }

    fn read(&self, place: Place) -> Book {
        read_json(self.path(place))
    }

    fn save(&self, place: Place, book: &Book) -> Result<(), StoreError> {
        write_json(self.path(place), book)?;
        if place == Place::Note {
            // The memory folder is watched as a whole: the write is Kairos's own.
            kairos_tools::trust::note_write(&self.memories);
        }
        Ok(())
    }

    pub fn profile(&self) -> Vec<Line> {
        self.read(Place::Profile).lines
    }

    pub fn notes(&self) -> Vec<Line> {
        self.read(Place::Note).lines
    }

    pub fn get(&self, id: &str) -> Option<Line> {
        let place = place_of(id)?;
        self.read(place).lines.into_iter().find(|line| line.id == id)
    }

    /// The profile's size, in estimated tokens.
    pub fn profile_tokens(&self) -> usize {
        book_tokens(&self.profile())
    }

    /// Whether a `quiet` line of the profile stops `mute`.
    pub fn muted(&self, mute: Mute) -> bool {
        self.profile().iter().any(|line| line.mutes == Some(mute))
    }

    /// Keeps a line, or replaces the one it names. A line that says what one kept already says
    /// is not added twice.
    pub fn write(&self, new: NewLine, by: &Provenance) -> Result<Written, StoreError> {
        let text = clean(&new.text, new.place)?;
        if new.place == Place::Profile && new.source == Source::Outside {
            return Err(StoreError::Invalid(
                "facts from outside (the web, mail, a connected service, the screen) never enter the profile; keep it as a note".to_owned(),
            ));
        }
        let section = match new.place {
            Place::Profile => Some(new.section.unwrap_or(Section::Work)),
            Place::Note => None,
        };
        let topic = match new.place {
            Place::Note => Some(
                new.topic
                    .as_deref()
                    .map(|topic| one_line(topic, MAX_TOPIC_CHARS))
                    .filter(|topic| !topic.is_empty())
                    .unwrap_or_else(|| "general".to_owned()),
            ),
            Place::Profile => None,
        };
        let mutes = new.mutes.filter(|_| section == Some(Section::Quiet));
        let path = self.path(new.place).to_path_buf();
        with_lock(&path, || {
            let mut book = self.read(new.place);
            let line = Line {
                id: String::new(),
                text: text.clone(),
                section,
                topic: topic.clone(),
                source: new.source,
                at: by.at.clone(),
                by: by.by.clone(),
                seq: by.seq,
                job: by.job.clone(),
                mutes,
            };
            if let Some(replaces) = new.replaces.as_deref().map(str::trim).filter(|r| !r.is_empty())
            {
                let wanted = normalize_id(replaces);
                if place_of(&wanted) != Some(new.place) {
                    return Err(StoreError::Invalid(format!(
                        "{replaces} is not a {} line; replace a line where it is",
                        place_name(new.place)
                    )));
                }
                let Some(at) = book.lines.iter().position(|line| line.id == wanted) else {
                    return Err(StoreError::NotFound);
                };
                let before = book.lines[at].clone();
                if similar(&before.text, &text) && before.section == section {
                    return Ok(Written::Duplicate(before));
                }
                let after = Line { id: before.id.clone(), ..line };
                book.lines[at] = after.clone();
                if new.place == Place::Profile && book_tokens(&book.lines) > MAX_PROFILE_TOKENS {
                    return Err(full(&book.lines));
                }
                self.save(new.place, &book)?;
                self.log("replaced", &after.id, &by.by, Some(&before), Some(&after), &by.at);
                return Ok(Written::Replaced { before, after });
            }
            if let Some(same) = book.lines.iter().find(|kept| {
                similar(&kept.text, &text)
                    && (new.place == Place::Profile || kept.topic == topic)
                    && kept.section != Some(Section::Pc)
            }) {
                return Ok(Written::Duplicate(same.clone()));
            }
            if new.place == Place::Note && book.lines.len() >= MAX_NOTES {
                return Err(StoreError::Limit(format!(
                    "{MAX_NOTES} notes are kept already; replace an old one (`replaces`)"
                )));
            }
            book.next = book.next.max(next_number(&book.lines)) + 1;
            let line = Line { id: format!("{}{}", prefix(new.place), book.next), ..line };
            book.lines.push(line.clone());
            if new.place == Place::Profile && book_tokens(&book.lines) > MAX_PROFILE_TOKENS {
                book.lines.pop();
                return Err(full(&book.lines));
            }
            self.save(new.place, &book)?;
            self.log("added", &line.id, &by.by, None, Some(&line), &by.at);
            Ok(Written::Added(line))
        })
    }

    /// His correction of a line, from the 기억 screen: its text becomes his own words.
    pub fn edit(&self, id: &str, text: &str, by: &Provenance) -> Result<Line, StoreError> {
        let place = place_of(id).ok_or(StoreError::NotFound)?;
        let text = clean(text, place)?;
        let path = self.path(place).to_path_buf();
        with_lock(&path, || {
            let mut book = self.read(place);
            let at =
                book.lines.iter().position(|line| line.id == id).ok_or(StoreError::NotFound)?;
            let before = book.lines[at].clone();
            let after = Line {
                text,
                source: if before.source == Source::Pc { Source::Pc } else { Source::Owner },
                at: by.at.clone(),
                by: by.by.clone(),
                seq: by.seq,
                job: None,
                ..before.clone()
            };
            book.lines[at] = after.clone();
            if place == Place::Profile && book_tokens(&book.lines) > MAX_PROFILE_TOKENS {
                return Err(full(&book.lines));
            }
            self.save(place, &book)?;
            self.log("edited", id, &by.by, Some(&before), Some(&after), &by.at);
            Ok(after)
        })
    }

    /// Forgets a line. Its versions stay in the history.
    pub fn forget(&self, id: &str, by: &Provenance) -> Result<Line, StoreError> {
        self.remove(id, by, "forgotten")
    }

    fn remove(&self, id: &str, by: &Provenance, action: &str) -> Result<Line, StoreError> {
        let place = place_of(id).ok_or(StoreError::NotFound)?;
        let path = self.path(place).to_path_buf();
        with_lock(&path, || {
            let mut book = self.read(place);
            let at =
                book.lines.iter().position(|line| line.id == id).ok_or(StoreError::NotFound)?;
            let before = book.lines.remove(at);
            self.save(place, &book)?;
            self.log(action, id, &by.by, Some(&before), None, &by.at);
            Ok(before)
        })
    }

    /// Takes back the newest change of a line (the 취소 on "기억해 둘게요"): a new line is
    /// forgotten, a replaced one gets its earlier text back. Returns the line as it is now.
    pub fn cancel(&self, id: &str, by: &Provenance) -> Result<Option<Line>, StoreError> {
        let last = self.history(id).pop().ok_or(StoreError::NotFound)?;
        match (last.action.as_str(), last.before) {
            ("added", _) => {
                self.remove(id, by, "cancelled")?;
                Ok(None)
            }
            ("replaced", Some(before)) => {
                let place = place_of(id).ok_or(StoreError::NotFound)?;
                let path = self.path(place).to_path_buf();
                with_lock(&path, || {
                    let mut book = self.read(place);
                    let at = book
                        .lines
                        .iter()
                        .position(|line| line.id == id)
                        .ok_or(StoreError::NotFound)?;
                    let now = book.lines[at].clone();
                    book.lines[at] = before.clone();
                    self.save(place, &book)?;
                    self.log("cancelled", id, &by.by, Some(&now), Some(&before), &by.at);
                    Ok(Some(before))
                })
            }
            _ => Err(StoreError::Invalid("the line changed again since".to_owned())),
        }
    }

    /// Puts version `version` (an index into [`MemoryStore::history`]) of a line back.
    pub fn restore(&self, id: &str, version: usize, by: &Provenance) -> Result<Line, StoreError> {
        let versions = self.versions(id);
        let wanted = versions
            .get(version)
            .and_then(|v| v.line.clone().or_else(|| v.gone.clone()))
            .ok_or(StoreError::NotFound)?;
        let place = place_of(id).ok_or(StoreError::NotFound)?;
        let path = self.path(place).to_path_buf();
        with_lock(&path, || {
            let mut book = self.read(place);
            let restored = Line { id: id.to_owned(), ..wanted };
            let before = match book.lines.iter().position(|line| line.id == id) {
                Some(at) => Some(std::mem::replace(&mut book.lines[at], restored.clone())),
                None => {
                    book.lines.push(restored.clone());
                    None
                }
            };
            if place == Place::Profile && book_tokens(&book.lines) > MAX_PROFILE_TOKENS {
                return Err(full(&book.lines));
            }
            self.save(place, &book)?;
            self.log("restored", id, &by.by, before.as_ref(), Some(&restored), &by.at);
            Ok(restored)
        })
    }

    /// Every change of line `id`, oldest first.
    pub fn history(&self, id: &str) -> Vec<Change> {
        self.changes().into_iter().filter(|change| change.id == id).collect()
    }

    /// The versions of line `id`, oldest first, as the owner picks one to restore. When the
    /// oldest change kept starts from an earlier text (written before the log, or rotated out
    /// of it), that text is the first version.
    pub fn versions(&self, id: &str) -> Vec<Version> {
        let history = self.history(id);
        let mut versions = Vec::new();
        if let Some(first) = history.first().and_then(|change| change.before.clone()) {
            versions.push(Version {
                at: first.at.clone(),
                action: "earlier".to_owned(),
                by: first.by.clone(),
                line: Some(first),
                gone: None,
            });
        }
        for change in history {
            let line = change.after.clone();
            let gone = if line.is_none() { change.before.clone() } else { None };
            versions.push(Version {
                at: change.at,
                action: change.action,
                by: change.by,
                line,
                gone,
            });
        }
        versions
    }

    /// Every change, oldest first (the rotated log included).
    pub fn changes(&self) -> Vec<Change> {
        let dir = self.root.join(HISTORY_DIR);
        let mut text = fs::read_to_string(dir.join("changes.old.jsonl")).unwrap_or_default();
        text.push_str(&fs::read_to_string(dir.join(HISTORY_FILE)).unwrap_or_default());
        text.lines().filter_map(|line| serde_json::from_str(line).ok()).collect()
    }

    /// Replaces the harness-written PC section with `lines`.
    pub fn set_pc(&self, lines: &[String], by: &Provenance) -> Result<(), StoreError> {
        let path = self.profile.clone();
        with_lock(&path, || {
            let mut book = self.read(Place::Profile);
            let old: Vec<Line> =
                book.lines.iter().filter(|l| l.section == Some(Section::Pc)).cloned().collect();
            book.lines.retain(|line| line.section != Some(Section::Pc));
            let mut added = Vec::new();
            for text in lines.iter().take(MAX_PC_LINES) {
                let text = one_line(text, MAX_LINE_CHARS);
                if text.is_empty() {
                    continue;
                }
                book.next = book.next.max(next_number(&book.lines)) + 1;
                let line = Line {
                    id: format!("P{}", book.next),
                    text,
                    section: Some(Section::Pc),
                    topic: None,
                    source: Source::Pc,
                    at: by.at.clone(),
                    by: by.by.clone(),
                    seq: None,
                    job: None,
                    mutes: None,
                };
                book.lines.push(line.clone());
                added.push(line);
            }
            while book_tokens(&book.lines) > MAX_PROFILE_TOKENS
                && book.lines.last().is_some_and(|line| line.section == Some(Section::Pc))
            {
                book.lines.pop();
                added.pop();
            }
            self.save(Place::Profile, &book)?;
            for line in &old {
                self.log("forgotten", &line.id, &by.by, Some(line), None, &by.at);
            }
            for line in &added {
                self.log("added", &line.id, &by.by, None, Some(line), &by.at);
            }
            Ok(())
        })
    }

    /// The topics of the notes, newest first: (topic, lines, newest date).
    pub fn topics(&self) -> Vec<(String, usize, String)> {
        let mut topics: Vec<(String, usize, String)> = Vec::new();
        for note in self.notes() {
            let topic = note.topic.clone().unwrap_or_else(|| "general".to_owned());
            match topics.iter_mut().find(|(name, _, _)| *name == topic) {
                Some(entry) => {
                    entry.1 += 1;
                    if note.day() > entry.2.as_str() {
                        entry.2 = note.day().to_owned();
                    }
                }
                None => topics.push((topic, 1, note.day().to_owned())),
            }
        }
        topics.sort_by(|a, b| b.2.cmp(&a.2).then(a.0.cmp(&b.0)));
        topics
    }

    /// The profile as a session opener shows it, or `None` when it is empty. A profile changed
    /// by a command (not by Kairos or the owner) is left out until he confirms the change.
    pub fn opener(&self) -> Option<String> {
        if kairos_tools::trust::is_untrusted(&self.profile) {
            return Some(
                "The profile changed outside Kairos (not by Kairos or the owner) and is not used \
                 until he confirms the change under 서랍 › 고급 › 보호."
                    .to_owned(),
            );
        }
        let lines = self.profile();
        if lines.is_empty() {
            return None;
        }
        let mut text = String::from(
            "What Kairos keeps about him. Each line says where it came from; correct one with \
             `remember` and its id in `replaces`.",
        );
        for section in Section::ALL {
            let of: Vec<&Line> = lines.iter().filter(|l| l.section == Some(section)).collect();
            if of.is_empty() {
                continue;
            }
            text.push_str(&format!("\n{}:", section.title()));
            for line in of {
                text.push_str(&format!(
                    "\n- {} [{} · {} · {}]",
                    one_line(&line.text, MAX_LINE_CHARS),
                    line.id,
                    line.source.words(),
                    line.day()
                ));
            }
        }
        Some(text)
    }

    /// The notes' index as a session opener shows it.
    pub fn note_index(&self, max: usize) -> String {
        let topics = self.topics();
        if topics.is_empty() {
            return "None yet.".to_owned();
        }
        let shown: Vec<String> = topics
            .iter()
            .take(max)
            .map(|(topic, count, day)| format!("- {topic} ({count}, newest {day})"))
            .collect();
        let mut text = format!("Search them with `recall`.\n{}", shown.join("\n"));
        if topics.len() > max {
            text.push_str(&format!("\n(The {max} newest of {} topics are listed.)", topics.len()));
        }
        text
    }

    /// Carries over what an earlier version kept as files: a hand-written `profile.md` becomes
    /// profile lines, free-form files in the memory folder become notes. The files are set
    /// aside, not deleted. Returns how many lines came over.
    pub fn migrate(&self, at: &str) -> usize {
        let by = Provenance { at: at.to_owned(), by: "import".to_owned(), ..Provenance::default() };
        let mut count = 0;
        let legacy = self.root.join(LEGACY_PROFILE);
        if legacy.is_file() {
            count += self.import_profile(&legacy, &by);
        }
        count + self.import_notes(&by)
    }

    fn import_profile(&self, legacy: &Path, by: &Provenance) -> usize {
        let Ok(text) = fs::read_to_string(legacy) else { return 0 };
        let day = modified_day(legacy).unwrap_or_else(|| by.at.clone());
        let mut count = 0;
        let mut section = Section::Work;
        for raw in text.lines() {
            let trimmed = raw.trim();
            if let Some(heading) = trimmed.strip_prefix('#') {
                section = section_of_heading(heading.trim_start_matches('#').trim());
                continue;
            }
            let line = strip_mark(trimmed);
            if line.is_empty() || line.starts_with("<!--") {
                continue;
            }
            let new = NewLine {
                place: Place::Profile,
                text: line.to_owned(),
                section: Some(section),
                topic: None,
                source: Source::Earlier,
                mutes: None,
                replaces: None,
            };
            let at = Provenance { at: day.clone(), ..by.clone() };
            // What does not fit the profile is kept as a note.
            let written = self.write(new.clone(), &at).or_else(|_| {
                self.write(
                    NewLine {
                        place: Place::Note,
                        section: None,
                        topic: Some("예전 프로필".to_owned()),
                        ..new
                    },
                    &at,
                )
            });
            if matches!(written, Ok(Written::Added(_))) {
                count += 1;
            }
        }
        let aside = self.root.join(format!("{LEGACY_PROFILE}.imported"));
        if let Err(error) = fs::rename(legacy, &aside) {
            tracing::warn!(%error, "cannot set the old profile aside");
        }
        self.log_import("profile.md", by);
        tracing::info!(count, "carried the old profile over");
        count
    }

    fn import_notes(&self, by: &Provenance) -> usize {
        let mut files = Vec::new();
        collect_note_files(&self.memories, &self.memories, &mut files);
        if files.is_empty() {
            return 0;
        }
        let mut count = 0;
        for (path, relative) in files {
            let Ok(text) = fs::read_to_string(&path) else { continue };
            let day = modified_day(&path).unwrap_or_else(|| by.at.clone());
            let topic = relative
                .trim_end_matches(".md")
                .trim_end_matches(".txt")
                .replace(['-', '_'], " ")
                .replace('/', " › ");
            let at = Provenance { at: day, ..by.clone() };
            let mut fenced = false;
            for raw in text.lines() {
                if raw.trim().starts_with("```") {
                    fenced = !fenced;
                    continue;
                }
                let line = strip_mark(raw.trim());
                if fenced || line.is_empty() || raw.trim().starts_with('#') {
                    continue;
                }
                let new = NewLine {
                    place: Place::Note,
                    text: line.to_owned(),
                    section: None,
                    topic: Some(topic.clone()),
                    source: Source::Earlier,
                    mutes: None,
                    replaces: None,
                };
                if matches!(self.write(new, &at), Ok(Written::Added(_))) {
                    count += 1;
                }
            }
            let aside = self.memories.join(IMPORTED_DIR).join(&relative);
            let moved = aside
                .parent()
                .map_or(Ok(()), fs::create_dir_all)
                .and_then(|()| fs::rename(&path, &aside));
            if let Err(error) = moved {
                tracing::warn!(%error, file = %relative, "cannot set an old memory file aside");
            }
            let with = self.notes.clone();
            let _ = with_lock(&with, || {
                let mut book = self.read(Place::Note);
                book.imported.push(relative.clone());
                self.save(Place::Note, &book)
            });
            self.log_import(&relative, by);
        }
        kairos_tools::trust::note_write(&self.memories);
        tracing::info!(count, "carried the old memory files over as notes");
        count
    }

    fn log_import(&self, what: &str, by: &Provenance) {
        self.log("imported", what, &by.by, None, None, &by.at);
    }

    fn log(
        &self,
        action: &str,
        id: &str,
        by: &str,
        before: Option<&Line>,
        after: Option<&Line>,
        at: &str,
    ) {
        let change = Change {
            at: at.to_owned(),
            action: action.to_owned(),
            id: id.to_owned(),
            by: by.to_owned(),
            before: before.cloned(),
            after: after.cloned(),
        };
        let dir = self.root.join(HISTORY_DIR);
        let path = dir.join(HISTORY_FILE);
        let written = fs::create_dir_all(&dir).and_then(|()| {
            if fs::metadata(&path).is_ok_and(|m| m.len() > HISTORY_MAX_BYTES) {
                fs::rename(&path, dir.join("changes.old.jsonl"))?;
            }
            let line = serde_json::to_string(&change).map_err(io::Error::other)?;
            let mut file = fs::OpenOptions::new().create(true).append(true).open(&path)?;
            writeln!(file, "{line}")
        });
        if let Err(error) = written {
            tracing::warn!(%error, "cannot write the memory history");
        }
    }
}

/// The place an id names.
pub fn place_of(id: &str) -> Option<Place> {
    let (head, rest) = id.split_at_checked(1)?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    match head {
        "P" => Some(Place::Profile),
        "N" => Some(Place::Note),
        _ => None,
    }
}

/// `p-3`, `P 3` and `P3` all name P3.
pub fn normalize_id(text: &str) -> String {
    let compact: String = text.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    compact.to_ascii_uppercase()
}

fn prefix(place: Place) -> char {
    match place {
        Place::Profile => 'P',
        Place::Note => 'N',
    }
}

fn place_name(place: Place) -> &'static str {
    match place {
        Place::Profile => "profile",
        Place::Note => "note",
    }
}

fn next_number(lines: &[Line]) -> u64 {
    lines.iter().filter_map(|line| line.id.get(1..)?.parse().ok()).max().unwrap_or(0)
}

fn clean(text: &str, place: Place) -> Result<String, StoreError> {
    let text = match place {
        Place::Profile => one_line(text, MAX_LINE_CHARS),
        Place::Note => crate::proactive::block(text, MAX_NOTE_CHARS),
    };
    if text.trim().is_empty() {
        return Err(StoreError::Invalid("the text is empty".to_owned()));
    }
    Ok(text)
}

fn full(lines: &[Line]) -> StoreError {
    StoreError::Limit(format!(
        "the profile is full (about {} of {MAX_PROFILE_TOKENS} tokens); replace or shorten a line \
         (`replaces`), or keep this as a note",
        book_tokens(lines)
    ))
}

/// A rough token count that errs on the high side: Hangul and other non-ASCII characters
/// count one each, ASCII about a third.
pub fn estimate_tokens(text: &str) -> usize {
    let tenths: usize = text.chars().map(|c| if c.is_ascii() { 3 } else { 10 }).sum();
    tenths.div_ceil(10)
}

fn book_tokens(lines: &[Line]) -> usize {
    // Each line also carries its id, source and date in the opener.
    lines.iter().map(|line| estimate_tokens(&line.text) + 12).sum()
}

/// Letters and digits only, lowercased: spacing and punctuation do not make a new fact.
fn normalized(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// Whether two lines say the same: equal once normalized, or nearly all their character
/// pairs shared.
fn similar(a: &str, b: &str) -> bool {
    let (a, b) = (normalized(a), normalized(b));
    if a == b {
        return true;
    }
    let pairs = |text: &str| -> std::collections::HashSet<(char, char)> {
        let chars: Vec<char> = text.chars().collect();
        chars.windows(2).map(|w| (w[0], w[1])).collect()
    };
    let (x, y) = (pairs(&a), pairs(&b));
    if x.len() < 4 || y.len() < 4 {
        return false;
    }
    let shared = x.intersection(&y).count();
    2.0 * shared as f64 / (x.len() + y.len()) as f64 >= 0.92
}

fn strip_mark(line: &str) -> &str {
    let line = line.trim_start_matches(['-', '*', '+', '>']).trim_start();
    let digits = line.find(|c: char| !c.is_ascii_digit()).unwrap_or(0);
    let numbered = digits > 0 && line[digits..].starts_with(['.', ')']);
    if numbered { line[digits + 1..].trim() } else { line.trim() }
}

fn section_of_heading(heading: &str) -> Section {
    let lower = heading.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| lower.contains(w));
    if has(&["호칭", "부르", "address", "name"]) {
        Section::Address
    } else if has(&["사람", "people", "연락"]) {
        Section::People
    } else if has(&["폴더", "folder"]) {
        Section::Folders
    } else if has(&["보고", "report"]) {
        Section::Reports
    } else if has(&["지시", "standing", "늘", "항상"]) {
        Section::Standing
    } else if has(&["알리지", "말하지", "quiet", "not to"]) {
        Section::Quiet
    } else {
        Section::Work
    }
}

fn modified_day(path: &Path) -> Option<String> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    let local: chrono::DateTime<chrono::Local> = modified.into();
    Some(local.to_rfc3339())
}

/// Text files an earlier version kept in the memory folder (not this store's own, not the
/// hidden ones).
fn collect_note_files(root: &Path, dir: &Path, out: &mut Vec<(PathBuf, String)>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == NOTES_FILE || name.ends_with(".tmp") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            collect_note_files(root, &path, out);
            continue;
        }
        let lower = name.to_lowercase();
        if !(lower.ends_with(".md") || lower.ends_with(".txt")) {
            continue;
        }
        if let Ok(relative) = path.strip_prefix(root) {
            let parts: Vec<String> = relative
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            out.push((path.clone(), parts.join("/")));
        }
    }
    out.sort();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, MemoryStore) {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = MemoryStore::new(dir.path(), &dir.path().join("memories"));
        (dir, store)
    }

    fn said(seq: u64) -> Provenance {
        Provenance {
            at: "2026-11-25T14:32:10+09:00".to_owned(),
            by: "desk".to_owned(),
            seq: Some(seq),
            job: None,
        }
    }

    fn profile(text: &str, section: Section) -> NewLine {
        NewLine {
            place: Place::Profile,
            text: text.to_owned(),
            section: Some(section),
            topic: None,
            source: Source::Owner,
            mutes: None,
            replaces: None,
        }
    }

    #[test]
    fn a_line_keeps_its_provenance_and_a_correction_replaces_it_with_history() {
        let (_dir, store) = store();
        let first = store.write(profile("한빛 담당은 김 과장이에요.", Section::People), &said(12));
        let Ok(Written::Added(line)) = first else { panic!("{first:?}") };
        assert_eq!((line.id.as_str(), line.seq, line.by.as_str()), ("P1", Some(12), "desk"));
        assert_eq!(line.day(), "2026-11-25");
        // Said again with other spacing: not twice.
        let again = store.write(profile("한빛 담당은 김과장이에요", Section::People), &said(13));
        assert!(matches!(again, Ok(Written::Duplicate(_))), "{again:?}");
        let fix = NewLine {
            replaces: Some("p-1".to_owned()),
            ..profile("한빛 담당은 김 차장이에요.", Section::People)
        };
        let Ok(Written::Replaced { before, after }) = store.write(fix, &said(20)) else {
            panic!("not replaced")
        };
        assert_eq!((before.text.as_str(), after.id.as_str()), ("한빛 담당은 김 과장이에요.", "P1"));
        assert_eq!(store.profile().len(), 1);
        assert_eq!(store.profile()[0].seq, Some(20));
        let history = store.history("P1");
        assert_eq!(
            history.iter().map(|c| c.action.as_str()).collect::<Vec<_>>(),
            ["added", "replaced"]
        );
        // Every version restores.
        let restored = store.restore("P1", 0, &said(30)).expect("restored");
        assert_eq!(restored.text, "한빛 담당은 김 과장이에요.");
        let opener = store.opener().expect("opener");
        assert!(
            opener.contains("People:\n- 한빛 담당은 김 과장이에요. [P1 · he said · 2026-11-25]")
        );
    }

    #[test]
    fn a_line_from_before_the_log_keeps_its_first_text_as_a_version() {
        let (dir, store) = store();
        let old = Line {
            id: "P1".to_owned(),
            text: "세무사님은 박 세무사님이에요.".to_owned(),
            section: Some(Section::People),
            topic: None,
            source: Source::Observed,
            at: "2026-11-20T11:00:00+09:00".to_owned(),
            by: "job".to_owned(),
            seq: None,
            job: Some("J-3".to_owned()),
            mutes: None,
        };
        let book = Book { next: 1, lines: vec![old], imported: Vec::new() };
        fs::write(dir.path().join(PROFILE_FILE), serde_json::to_string(&book).expect("json"))
            .expect("profile");
        store.edit("P1", "세무사님은 박지현 세무사님이에요.", &said(10)).expect("edited");
        let versions = store.versions("P1");
        assert_eq!(
            versions.iter().map(|v| v.action.as_str()).collect::<Vec<_>>(),
            ["earlier", "edited"]
        );
        let restored = store.restore("P1", 0, &said(11)).expect("restored");
        assert_eq!(
            (restored.text.as_str(), restored.source),
            ("세무사님은 박 세무사님이에요.", Source::Observed)
        );
    }

    #[test]
    fn outside_facts_never_enter_the_profile_and_the_profile_is_bounded() {
        let (_dir, store) = store();
        let outside =
            NewLine { source: Source::Outside, ..profile("생일은 1월 1일", Section::Work) };
        assert!(matches!(store.write(outside.clone(), &said(1)), Err(StoreError::Invalid(_))));
        let note = NewLine { place: Place::Note, topic: Some("웹".to_owned()), ..outside };
        assert!(matches!(store.write(note, &said(1)), Ok(Written::Added(_))));
        let mut refused = None;
        for n in 0..200u32 {
            // Distinct syllables, so no line reads as a repeat of another.
            let text: String = (0..30u32)
                .filter_map(|i| char::from_u32(0xAC00 + (n * 397 + i * 113) % 11_000))
                .collect();
            if let Err(error) = store.write(profile(&text, Section::Work), &said(u64::from(n))) {
                refused = Some(error);
                break;
            }
        }
        assert!(matches!(refused, Some(StoreError::Limit(_))), "{refused:?}");
        assert!(store.profile_tokens() <= MAX_PROFILE_TOKENS);
    }

    #[test]
    fn cancel_takes_back_the_newest_change_and_forget_keeps_the_history() {
        let (_dir, store) = store();
        let Ok(Written::Added(line)) =
            store.write(profile("보고는 표 없이", Section::Reports), &said(1))
        else {
            panic!("added")
        };
        assert_eq!(store.cancel(&line.id, &said(2)), Ok(None));
        assert!(store.profile().is_empty());
        let Ok(Written::Added(line)) =
            store.write(profile("보고는 문장으로", Section::Reports), &said(3))
        else {
            panic!("added")
        };
        let replace = NewLine {
            replaces: Some(line.id.clone()),
            ..profile("보고는 표로 해 줘요", Section::Reports)
        };
        store.write(replace, &said(4)).expect("replaced");
        let back = store.cancel(&line.id, &said(5)).expect("cancelled").expect("line");
        assert_eq!(back.text, "보고는 문장으로");
        store.forget(&line.id, &said(6)).expect("forgotten");
        assert!(store.get(&line.id).is_none());
        assert_eq!(store.history(&line.id).last().map(|c| c.action.as_str()), Some("forgotten"));
    }

    #[test]
    fn a_quiet_line_mutes_a_kind_of_message() {
        let (_dir, store) = store();
        assert!(!store.muted(Mute::NewFiles));
        let quiet = NewLine {
            mutes: Some(Mute::NewFiles),
            ..profile("다운로드 새 파일 이름은 말하지 않아요.", Section::Quiet)
        };
        store.write(quiet, &said(1)).expect("kept");
        assert!(store.muted(Mute::NewFiles) && !store.muted(Mute::ProbeNews));
        // A mute only means something on a quiet line.
        let work = NewLine { mutes: Some(Mute::ProbeNews), ..profile("세무 일", Section::Work) };
        store.write(work, &said(2)).expect("kept");
        assert!(!store.muted(Mute::ProbeNews));
    }

    #[test]
    fn earlier_files_come_over_once_and_are_set_aside() {
        let (dir, store) = store();
        fs::write(dir.path().join(LEGACY_PROFILE), "# 호칭\n- 대표님\n\n# 일\n- 세무 회계\n")
            .expect("profile");
        fs::create_dir_all(dir.path().join("memories/업무")).expect("dir");
        fs::write(
            dir.path().join("memories/preferences.md"),
            "- 보고서는 한국어\n- 폴더: D:/work\n",
        )
        .expect("note");
        fs::write(dir.path().join("memories/업무/양식.md"), "# 양식\n1. 표지\n```\ncode\n```\n")
            .expect("note");
        fs::write(dir.path().join("memories/chart.png"), b"png").expect("image");
        assert_eq!(store.migrate("2026-11-25T14:32:10+09:00"), 5);
        let lines = store.profile();
        assert_eq!(lines[0].section, Some(Section::Address));
        assert_eq!(lines[1].text, "세무 회계");
        assert_eq!(lines[1].source, Source::Earlier);
        let notes = store.notes();
        assert_eq!(notes.len(), 3);
        assert!(
            notes.iter().any(|n| n.topic.as_deref() == Some("업무 › 양식") && n.text == "표지")
        );
        assert!(dir.path().join("profile.md.imported").exists());
        assert!(dir.path().join("memories/.imported/preferences.md").exists());
        assert!(dir.path().join("memories/chart.png").exists(), "not a text note");
        assert_eq!(store.migrate("2026-11-25T14:32:10+09:00"), 0, "once");
        assert_eq!(store.topics()[0].1 + store.topics()[1].1, 3);
    }

    #[test]
    fn the_pc_section_is_replaced_whole() {
        let (_dir, store) = store();
        let by = Provenance { by: "kairos".to_owned(), ..said(0) };
        store
            .set_pc(&["시간대 Asia/Seoul".to_owned(), "바탕화면 파일 12개".to_owned()], &by)
            .expect("pc");
        store.set_pc(&["시간대 Asia/Seoul".to_owned()], &by).expect("pc");
        let pc: Vec<Line> = store.profile();
        assert_eq!(pc.len(), 1);
        assert_eq!(pc[0].source, Source::Pc);
        assert!(store.opener().expect("opener").contains("This PC"));
    }

    #[test]
    fn ids_and_tokens() {
        assert_eq!(place_of("P12"), Some(Place::Profile));
        assert_eq!(place_of("N3"), Some(Place::Note));
        assert_eq!(place_of("P"), None);
        assert_eq!(place_of("X1"), None);
        assert_eq!(normalize_id(" n-12 "), "N12");
        assert_eq!(estimate_tokens("보고서"), 3);
        assert_eq!(estimate_tokens("abcdefghij"), 3);
    }
}
