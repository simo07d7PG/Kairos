//! Short conversation titles from one small request to a cheap model.

use kairos_llm::{Block, Client, Message, MessageRequest, models, pricing};
use serde_json::json;

use crate::usage::Ledger;

/// Longest title, in characters.
pub const MAX_TITLE_CHARS: usize = 40;
/// How much of the prompt is sent; the start is enough to name it.
const MAX_PROMPT_CHARS: usize = 2000;
const MAX_TOKENS: u32 = 64;

const INSTRUCTION: &str = "You name conversations. Reply with a title for the user's request: at most 40 characters, in the same language as the request, no quotes, no trailing punctuation, no explanation. Reply with the title only.";

/// The first line of a prompt, shortened: the title a conversation has until
/// a better one exists.
pub fn default_title(prompt: &str) -> String {
    let line = prompt.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("");
    shorten(line)
}

/// A title for `prompt`, or `None` when the day's budget is spent, the
/// request fails, or the reply is unusable. Costs one small request, which
/// counts in the usage ledger.
pub async fn generate(
    client: &Client,
    small_model: &str,
    prompt: &str,
    ledger: &Ledger,
    daily_usd: f64,
) -> Option<String> {
    if ledger.today() >= daily_usd {
        return None;
    }
    let excerpt: String = prompt.chars().take(MAX_PROMPT_CHARS).collect();
    let mut request = MessageRequest::new(
        small_model,
        MAX_TOKENS,
        vec![Message::user(vec![Block::text(excerpt)])],
    );
    request.system = vec![Block(json!({"type": "text", "text": INSTRUCTION}))];
    // Thinking tokens count toward the limit; without this the reply can be empty.
    models::find(small_model).shape_small(&mut request, MAX_TOKENS);
    let response = client.stream(&request, &mut |_| {}).await.ok()?;
    let cost = pricing::estimate_cost(small_model, &response.usage);
    if let Err(error) = ledger.add_for(small_model, cost) {
        tracing::warn!(%error, "cannot record spending");
    }
    clean(&response.answer_text())
}

/// First line of the reply without quotes or closing punctuation, or `None`
/// when nothing is left.
fn clean(reply: &str) -> Option<String> {
    let line = reply.lines().map(str::trim).find(|line| !line.is_empty())?;
    let line = line.trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '“' | '”' | '‘' | '’'));
    let line = line.trim_start_matches('#').trim().trim_end_matches(['.', '。']);
    let title = shorten(line.trim());
    (!title.is_empty()).then_some(title)
}

fn shorten(line: &str) -> String {
    if line.chars().count() <= MAX_TITLE_CHARS {
        return line.to_owned();
    }
    let cut: String = line.chars().take(MAX_TITLE_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_title_is_the_first_line() {
        assert_eq!(default_title("\n  Fix the build\nand then more"), "Fix the build");
        assert_eq!(default_title(""), "");
        let long = "가".repeat(60);
        let title = default_title(&long);
        assert_eq!(title.chars().count(), MAX_TITLE_CHARS);
        assert!(title.ends_with('…'));
    }

    #[test]
    fn replies_are_cleaned() {
        assert_eq!(clean("\"월별 지출 정리\"\n설명"), Some("월별 지출 정리".to_owned()));
        assert_eq!(clean("# Fix the build."), Some("Fix the build".to_owned()));
        assert_eq!(clean("  \n "), None);
        assert_eq!(clean("\"\""), None);
    }
}
