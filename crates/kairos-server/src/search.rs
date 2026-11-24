//! Case-insensitive substring search over conversation text, safe for Korean
//! and other text where bytes and characters differ.

use serde::Serialize;

/// Characters of the snippet before and after the match.
const BEFORE: usize = 24;
const AFTER: usize = 56;
/// Longest query, in characters.
pub const MAX_QUERY_CHARS: usize = 100;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Title,
    Prompt,
    User,
    Assistant,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hit {
    pub task_id: String,
    pub title: String,
    pub field: Field,
    /// A short stretch of text around the first match, on one line.
    pub snippet: String,
}

/// A lowercase form with one character per original character, so a position
/// found in it is a position in the original.
fn fold(text: &str) -> Vec<char> {
    text.chars()
        .map(|c| {
            let mut lower = c.to_lowercase();
            match (lower.next(), lower.next()) {
                (Some(one), None) => one,
                _ => c,
            }
        })
        .collect()
}

/// A prepared query.
pub struct Needle(Vec<char>);

impl Needle {
    /// `None` for an empty (or all-blank) query.
    pub fn new(query: &str) -> Option<Self> {
        let query = query.trim();
        let folded = fold(query);
        (!folded.is_empty()).then_some(Self(folded))
    }

    /// The snippet around the first match in `text`, if there is one.
    pub fn snippet(&self, text: &str) -> Option<String> {
        let haystack = fold(text);
        let needle = &self.0;
        if needle.len() > haystack.len() {
            return None;
        }
        let at = haystack.windows(needle.len()).position(|window| window == needle.as_slice())?;
        let chars: Vec<char> = text
            .chars()
            .map(|c| if c.is_whitespace() || c.is_control() { ' ' } else { c })
            .collect();
        let start = at.saturating_sub(BEFORE);
        let end = (at + needle.len() + AFTER).min(chars.len());
        let body: String = chars[start..end].iter().collect();
        let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
        let lead = if start > 0 { "…" } else { "" };
        let tail = if end < chars.len() { "…" } else { "" };
        Some(format!("{lead}{body}{tail}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snippet(text: &str, query: &str) -> Option<String> {
        Needle::new(query)?.snippet(text)
    }

    #[test]
    fn matches_ignoring_case() {
        assert_eq!(
            snippet("Fix the Build script", "BUILD").as_deref(),
            Some("Fix the Build script")
        );
        assert_eq!(snippet("nothing here", "build"), None);
        assert!(Needle::new("   ").is_none());
    }

    #[test]
    fn korean_text_is_matched_by_character() {
        let text = "월별 지출을 정리한 summary.csv 파일을 만들어줘";
        assert_eq!(snippet(text, "지출").as_deref(), Some(text));
        assert!(snippet(text, "SUMMARY").is_some());
        assert!(snippet(text, "만들어줘").expect("match").ends_with("만들어줘"));
    }

    #[test]
    fn snippets_are_bounded_and_marked() {
        let text = format!("{}needle{}", "가".repeat(100), "나".repeat(200));
        let snippet = snippet(&text, "needle").expect("match");
        assert!(snippet.starts_with('…') && snippet.ends_with('…'));
        assert_eq!(snippet.chars().count(), 1 + BEFORE + "needle".len() + AFTER + 1);
        assert!(snippet.contains("needle"));
    }

    #[test]
    fn newlines_become_spaces() {
        assert_eq!(snippet("a\n\nb needle\tc", "needle").as_deref(), Some("a b needle c"));
    }

    #[test]
    fn characters_that_change_length_when_lowercased_do_not_shift_the_match() {
        // 'İ' lowercases to two characters; the text after it must still be found.
        let text = "İİİ then target here";
        assert!(snippet(text, "target").expect("match").contains("target"));
    }
}
