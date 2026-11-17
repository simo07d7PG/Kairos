//! Helpers for keeping tool output within a sensible size.

/// Default cap for text returned to the model.
pub const DEFAULT_LIMIT: usize = 30_000;

/// Shortens `text` to about `limit` characters, keeping its start and end.
pub fn truncate_middle(text: &str, limit: usize) -> String {
    let total = text.chars().count();
    if total <= limit {
        return text.to_owned();
    }
    let keep = limit / 2;
    let head: String = text.chars().take(keep).collect();
    let tail: String = text.chars().skip(total - keep).collect();
    format!("{head}\n\n[... {} characters omitted ...]\n\n{tail}", total - 2 * keep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_is_unchanged() {
        assert_eq!(truncate_middle("hello", 10), "hello");
    }

    #[test]
    fn long_text_keeps_both_ends() {
        let text = format!("{}{}", "a".repeat(50), "가".repeat(50));
        let out = truncate_middle(&text, 20);
        assert!(out.starts_with(&"a".repeat(10)));
        assert!(out.ends_with(&"가".repeat(10)));
        assert!(out.contains("80 characters omitted"));
    }
}
