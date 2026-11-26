//! Finding what was said or done earlier without putting the whole past in context.
//!
//! The records are the thread (what he and Kairos said, the jobs' reports), the journal and the
//! notes. Words are matched as character pairs over the text with spacing and punctuation
//! removed, so "김 부장님께" finds "김부장" and particles do not hide a match. Results are
//! ranked with BM25 and a mild recency weight, and kept only when they cover enough of the
//! query, weighted by how rare each pair is. For every message of the owner the desk gets at
//! most three such hits in its now-block; `recall(query, when?)` looks deeper. Each hit names
//! where and when it is from, so the model can say where it knows something from, and nothing
//! found is said as nothing found.

use std::{collections::HashMap, path::Path};

use chrono::{DateTime, Duration, FixedOffset, NaiveDate, TimeZone, Utc};
use chrono_tz::Tz;

use crate::{journal, memory};

/// What kind of record a document is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Thread,
    Journal,
    Note,
}

/// One searchable record.
#[derive(Debug, Clone, PartialEq)]
pub struct Doc {
    pub kind: Kind,
    /// Where it is from, as the model reads it: `thread #45, owner`, `journal, job …`.
    pub cite: String,
    pub at: Option<DateTime<FixedOffset>>,
    pub text: String,
    /// Came from the web, mail, a connected service or the screen.
    pub outside: bool,
    /// The thread entry, for a thread record.
    pub seq: Option<u64>,
}

/// How deep to look.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Depth {
    pub limit: usize,
    /// Share of the query (weighted by rarity) a record must cover.
    pub min_coverage: f64,
    /// Longest text shown per hit.
    pub max_chars: usize,
}

/// The harness's own look for every message of the owner.
pub const AUTO: Depth = Depth { limit: 3, min_coverage: 0.4, max_chars: 240 };
/// `recall` called by the model.
pub const DEEP: Depth = Depth { limit: 8, min_coverage: 0.25, max_chars: 700 };

/// The longest query looked at, in characters.
const MAX_QUERY_CHARS: usize = 400;
const K1: f64 = 1.2;
const B: f64 = 0.75;

/// A record found, with its rank and how much of the query it covers.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit<'a> {
    pub doc: &'a Doc,
    pub rank: f64,
    pub coverage: f64,
}

/// The character pairs of a text, with everything but letters and digits removed and letters
/// lowercased. A text of one letter is its own term.
pub fn terms(text: &str) -> Vec<String> {
    let chars: Vec<char> =
        text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect();
    match chars.len() {
        0 => Vec::new(),
        1 => vec![chars[0].to_string()],
        _ => chars.windows(2).map(|pair| pair.iter().collect()).collect(),
    }
}

/// Whether a message is worth looking up at all: a short yes ("응 보내") or a word or two is not.
pub fn worth_recalling(text: &str) -> bool {
    let mut distinct: Vec<String> = terms(text);
    distinct.sort();
    distinct.dedup();
    distinct.len() >= 4
}

/// A record with its terms counted once, for being searched again and again (the thread, which
/// only grows, is indexed once per entry instead of once per message).
#[derive(Debug, Clone)]
pub struct Indexed {
    pub doc: Doc,
    counts: HashMap<String, usize>,
    length: usize,
}

impl Indexed {
    pub fn new(doc: Doc) -> Self {
        let (counts, length) = count(&doc.text);
        Self { doc, counts, length }
    }
}

fn count(text: &str) -> (HashMap<String, usize>, usize) {
    let mut counts: HashMap<String, usize> = HashMap::new();
    let list = terms(text);
    let length = list.len();
    for term in list {
        *counts.entry(term).or_default() += 1;
    }
    (counts, length)
}

/// The records that best match `query`, best first, at most `depth.limit`, each covering at
/// least `depth.min_coverage` of it. `range` keeps records from that span only.
pub fn search<'a>(
    docs: &'a [Doc],
    query: &str,
    now: DateTime<FixedOffset>,
    depth: Depth,
    range: Option<(DateTime<Utc>, DateTime<Utc>)>,
) -> Vec<Hit<'a>> {
    let counted: Vec<(HashMap<String, usize>, usize)> =
        docs.iter().map(|doc| count(&doc.text)).collect();
    let pool = docs.iter().zip(&counted).map(|(doc, (counts, length))| (doc, counts, *length));
    rank(pool, query, now, depth, range)
}

/// [`search`] over records indexed beforehand.
pub fn search_indexed<'a>(
    docs: impl IntoIterator<Item = &'a Indexed>,
    query: &str,
    now: DateTime<FixedOffset>,
    depth: Depth,
    range: Option<(DateTime<Utc>, DateTime<Utc>)>,
) -> Vec<Hit<'a>> {
    let pool = docs.into_iter().map(|indexed| (&indexed.doc, &indexed.counts, indexed.length));
    rank(pool, query, now, depth, range)
}

fn rank<'a, 'b>(
    pool: impl Iterator<Item = (&'a Doc, &'b HashMap<String, usize>, usize)>,
    query: &str,
    now: DateTime<FixedOffset>,
    depth: Depth,
    range: Option<(DateTime<Utc>, DateTime<Utc>)>,
) -> Vec<Hit<'a>> {
    let query: String = query.chars().take(MAX_QUERY_CHARS).collect();
    let mut wanted = terms(&query);
    wanted.sort();
    wanted.dedup();
    if wanted.is_empty() {
        return Vec::new();
    }
    let pool: Vec<(&Doc, &HashMap<String, usize>, usize)> = pool
        .filter(|(doc, _, _)| match (range, doc.at) {
            (Some((from, to)), Some(at)) => at >= from && at < to,
            (Some(_), None) => false,
            (None, _) => true,
        })
        .collect();
    if pool.is_empty() {
        return Vec::new();
    }
    let n = pool.len() as f64;
    let average = pool.iter().map(|(_, _, len)| *len as f64).sum::<f64>() / n;
    let idf: Vec<(String, f64, usize)> = wanted
        .iter()
        .map(|term| {
            let df = pool.iter().filter(|(_, counts, _)| counts.contains_key(term)).count();
            (term.clone(), (1.0 + (n - df as f64 + 0.5) / (df as f64 + 0.5)).ln(), df)
        })
        .collect();
    // A pair no record has says nothing about which record is meant.
    let known: f64 = idf.iter().filter(|(_, _, df)| *df > 0).map(|(_, w, _)| w).sum();
    if known <= 0.0 {
        return Vec::new();
    }
    let mut hits: Vec<Hit<'a>> = pool
        .iter()
        .filter_map(|(doc, counts, length)| {
            let mut score = 0.0;
            let mut covered = 0.0;
            let mut matched = 0;
            for (term, weight, _) in &idf {
                let Some(&tf) = counts.get(term) else { continue };
                let tf = tf as f64;
                let norm = 1.0 - B + B * (*length as f64 / average.max(1.0));
                score += weight * tf * (K1 + 1.0) / (tf + K1 * norm);
                covered += weight;
                matched += 1;
            }
            let coverage = covered / known;
            let enough = matched >= wanted.len().min(2) && coverage >= depth.min_coverage;
            enough.then(|| {
                let age =
                    doc.at.map_or(365.0, |at| (now - at).num_minutes().max(0) as f64 / 1440.0);
                let recency = 0.75 + 0.25 * (-age / 30.0).exp();
                Hit { doc, rank: score * recency, coverage }
            })
        })
        .collect();
    hits.sort_by(|a, b| b.rank.total_cmp(&a.rank));
    hits.truncate(depth.limit);
    hits
}

/// The hits as lines the model reads: where, when, and the text.
pub fn render(hits: &[Hit<'_>], zone: &Tz, max_chars: usize) -> Vec<String> {
    hits.iter()
        .map(|hit| {
            let when = hit
                .doc
                .at
                .map(|at| at.with_timezone(zone).format(" · %Y-%m-%d (%a) %H:%M").to_string())
                .unwrap_or_default();
            format!("[{}{when}] {}", hit.doc.cite, clip(&hit.doc.text, max_chars))
        })
        .collect()
}

fn clip(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max {
        return flat;
    }
    let mut out: String = flat.chars().take(max).collect();
    out.push('…');
    out
}

/// The span `when` names, in the owner's zone: a day (`2026-11-20`), a month (`2026-11`) or a
/// range of days (`2026-11-16..2026-11-22`, both included).
pub fn parse_when(text: &str, zone: &Tz) -> Result<(DateTime<Utc>, DateTime<Utc>), String> {
    let text = text.trim();
    let start_of = |day: NaiveDate| -> Result<DateTime<Utc>, String> {
        let midnight = day.and_hms_opt(0, 0, 0).ok_or("not a day")?;
        zone.from_local_datetime(&midnight)
            .earliest()
            .map(|at| at.with_timezone(&Utc))
            .ok_or_else(|| format!("{day} has no midnight in {}", zone.name()))
    };
    let day = |part: &str| {
        NaiveDate::parse_from_str(part.trim(), "%Y-%m-%d")
            .map_err(|_| format!("`{part}` is not a date like 2026-11-20"))
    };
    if let Some((from, to)) = text.split_once("..") {
        let (from, to) = (day(from)?, day(to)?);
        if to < from {
            return Err("the range ends before it starts".to_owned());
        }
        return Ok((start_of(from)?, start_of(to + Duration::days(1))?));
    }
    if text.len() == 7 {
        let first = day(&format!("{text}-01"))?;
        let next = first.checked_add_months(chrono::Months::new(1)).ok_or("not a month")?;
        return Ok((start_of(first)?, start_of(next)?));
    }
    let only = day(text)?;
    Ok((start_of(only)?, start_of(only + Duration::days(1))?))
}

/// The journal and the notes of a data directory as records. The thread is the server's.
pub fn records(root: &Path, memories: Option<&Path>) -> Vec<Doc> {
    let mut docs: Vec<Doc> = journal::read(root)
        .into_iter()
        .map(|entry| Doc {
            kind: Kind::Journal,
            cite: format!(
                "journal, {}{}",
                entry.kind,
                entry.id.as_deref().map(|id| format!(" {id}")).unwrap_or_default()
            ),
            at: DateTime::parse_from_rfc3339(&entry.at).ok(),
            text: entry.text(),
            outside: false,
            seq: entry.seq,
        })
        .collect();
    if let Some(memories) = memories {
        let store = memory::MemoryStore::new(root, memories);
        docs.extend(store.notes().into_iter().map(|note| Doc {
            kind: Kind::Note,
            cite: format!(
                "note {}, {}, {}",
                note.id,
                note.topic.as_deref().unwrap_or("general"),
                note.source.words()
            ),
            at: DateTime::parse_from_rfc3339(&note.at).ok(),
            text: format!("{}: {}", note.topic.as_deref().unwrap_or(""), note.text),
            outside: note.source == memory::Source::Outside,
            seq: note.seq,
        }));
    }
    docs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> DateTime<FixedOffset> {
        DateTime::parse_from_rfc3339(text).expect("time")
    }

    fn doc(kind: Kind, cite: &str, when: &str, text: &str) -> Doc {
        Doc {
            kind,
            cite: cite.to_owned(),
            at: Some(at(when)),
            text: text.to_owned(),
            outside: false,
            seq: None,
        }
    }

    fn corpus() -> Vec<Doc> {
        vec![
            doc(
                Kind::Thread,
                "thread #3, owner",
                "2026-11-18T09:00:00+09:00",
                "김부장님께 견적서 보내야 해",
            ),
            doc(
                Kind::Thread,
                "thread #9, owner",
                "2026-11-19T10:00:00+09:00",
                "참고로 법인 카드 끝 네 자리는 4821이야. 기억해 둬.",
            ),
            doc(
                Kind::Journal,
                "journal, job",
                "2026-11-20T16:00:00+09:00",
                "11월 보고서 만들기 (done). Files: C:\\Users\\kim\\문서\\보고서_11월.docx",
            ),
            doc(Kind::Thread, "thread #12, Kairos", "2026-11-21T11:00:00+09:00", "네, 알겠어요."),
            doc(
                Kind::Thread,
                "thread #13, owner",
                "2026-11-22T11:00:00+09:00",
                "점심 뭐 먹을까 고민이야",
            ),
        ]
    }

    #[test]
    fn spacing_and_particles_do_not_hide_a_match() {
        assert_eq!(terms("김 부장님께"), ["김부", "부장", "장님", "님께"]);
        let docs = corpus();
        let now = at("2026-11-25T14:32:10+09:00");
        let hits = search(&docs, "김 부장 연락처", now, DEEP, None);
        assert_eq!(hits[0].doc.cite, "thread #3, owner");
        let hits = search(&docs, "법인 카드 끝 네 자리가 뭐였지?", now, AUTO, None);
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(hits[0].doc.text.contains("4821"));
        let hits = search(&docs, "지난주 보고서 어디 있어?", now, DEEP, None);
        assert_eq!(hits[0].doc.kind, Kind::Journal);
        let lines = render(&hits, &chrono_tz::Asia::Seoul, 80);
        assert!(
            lines[0].starts_with("[journal, job · 2026-11-20 (Fri) 16:00] 11월 보고서"),
            "{lines:?}"
        );
    }

    #[test]
    fn nothing_found_is_nothing_and_a_short_yes_is_not_looked_up() {
        let docs = corpus();
        let now = at("2026-11-25T14:32:10+09:00");
        assert!(search(&docs, "세무사 사무실 전화번호", now, DEEP, None).is_empty());
        assert!(!worth_recalling("응 보내"));
        assert!(!worth_recalling("네"));
        assert!(worth_recalling("지난주 보고서 어디 있어?"));
        assert!(search(&[], "보고서", now, DEEP, None).is_empty());
    }

    #[test]
    fn when_keeps_a_span_and_newer_records_rank_higher() {
        let zone = chrono_tz::Asia::Seoul;
        let (from, to) = parse_when("2026-11-16..2026-11-22", &zone).expect("range");
        assert_eq!(from.to_rfc3339(), "2026-11-15T15:00:00+00:00");
        assert_eq!(to.to_rfc3339(), "2026-11-22T15:00:00+00:00");
        let (from, to) = parse_when("2026-12", &zone).expect("month");
        assert_eq!(
            (from.to_rfc3339().as_str(), to.to_rfc3339().as_str()),
            ("2026-11-30T15:00:00+00:00", "2026-12-31T15:00:00+00:00")
        );
        assert!(parse_when("last week", &zone).is_err());
        let docs = vec![
            doc(Kind::Note, "note N1", "2026-10-01T09:00:00+09:00", "한빛 담당 김 차장"),
            doc(Kind::Note, "note N2", "2026-11-24T09:00:00+09:00", "한빛 담당 김 차장"),
        ];
        let now = at("2026-11-25T14:32:10+09:00");
        let hits = search(&docs, "한빛 담당이 누구야", now, DEEP, None);
        assert_eq!(hits[0].doc.cite, "note N2");
        let day = parse_when("2026-10-01", &zone).expect("day");
        let hits = search(&docs, "한빛 담당이 누구야", now, DEEP, Some(day));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].doc.cite, "note N1");
    }
}

#[cfg(test)]
mod cost {
    use super::*;

    #[test]
    #[ignore = "a measurement, run by hand"]
    fn search_cost_on_a_year_of_thread() {
        let now = DateTime::parse_from_rfc3339("2026-11-25T14:32:00+09:00").expect("time");
        let words = [
            "견적",
            "한빛상사",
            "세무사",
            "보고서",
            "계약서",
            "김 차장",
            "11월",
            "합계",
            "거래처",
            "다운로드",
        ];
        let docs: Vec<Doc> = (0..25_000)
            .map(|n| Doc {
                kind: Kind::Thread,
                cite: format!("thread #{n}, owner"),
                at: Some(now - chrono::Duration::minutes(n as i64 * 20)),
                text: format!(
                    "{}의 {} 건으로 {}에게 보낼 {} 정리를 부탁드려요. 지난번 {} 이야기도 같이요. 번호 {n}",
                    words[n % 10], words[(n / 3) % 10], words[(n / 7) % 10], words[(n / 11) % 10], words[(n / 13) % 10]
                ),
                outside: false,
                seq: Some(n as u64),
            })
            .collect();
        let query = "지난주 한빛상사 견적서 어디 있어?";
        let started = std::time::Instant::now();
        let hits = search(&docs, query, now, AUTO, None);
        eprintln!("25,000 docs, counted per search: {:?}, {} hits", started.elapsed(), hits.len());
        let indexed: Vec<Indexed> = docs.iter().cloned().map(Indexed::new).collect();
        let started = std::time::Instant::now();
        let again = search_indexed(&indexed, query, now, AUTO, None);
        eprintln!("25,000 docs, indexed once: {:?}, {} hits", started.elapsed(), again.len());
        assert_eq!(hits.len(), again.len());
    }
}
