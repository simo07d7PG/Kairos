//! Changing single settings in the config file text without rewriting the
//! rest of it: comments, key order and keys not mentioned stay as they were.

use serde_json::Value;
use toml_edit::{Array, DocumentMut, Item, Value as TomlValue};

/// One change: set `key` (dotted, `section.name`) to a value, or remove it
/// (`None`) so the built-in default applies again.
pub type Edit<'a> = (&'a str, Option<&'a Value>);

/// Applies `edits` to `existing` (an empty string for a missing file) and
/// returns the new file text.
pub fn apply(existing: &str, edits: &[Edit<'_>]) -> Result<String, String> {
    let mut doc: DocumentMut = existing.parse().map_err(|error| format!("{error}"))?;
    for (key, value) in edits {
        let (section, name) =
            key.split_once('.').ok_or_else(|| format!("{key} is not a section.name setting"))?;
        match value {
            Some(value) => set(&mut doc, section, name, to_toml(value)?)?,
            None => remove(&mut doc, section, name),
        }
    }
    Ok(doc.to_string())
}

fn to_toml(value: &Value) -> Result<TomlValue, String> {
    Ok(match value {
        Value::String(text) => text.as_str().into(),
        Value::Bool(flag) => (*flag).into(),
        Value::Number(number) => match number.as_i64() {
            Some(int) => int.into(),
            None => number.as_f64().ok_or("number out of range")?.into(),
        },
        Value::Array(items) => {
            let mut array = Array::new();
            for item in items {
                array.push(to_toml(item)?);
            }
            array.into()
        }
        other => return Err(format!("cannot write {other} to the config file")),
    })
}

fn set(
    doc: &mut DocumentMut,
    section: &str,
    name: &str,
    mut value: TomlValue,
) -> Result<(), String> {
    let table = doc
        .as_table_mut()
        .entry(section)
        .or_insert_with(|| Item::Table(toml_edit::Table::new()))
        .as_table_like_mut()
        .ok_or_else(|| format!("[{section}] in the config file is not a table"))?;
    // Replacing in place keeps the comments around the key and after its value.
    if let Some(item) = table.get_mut(name) {
        if let Some(old) = item.as_value() {
            *value.decor_mut() = old.decor().clone();
        }
        *item = Item::Value(value);
    } else {
        table.insert(name, Item::Value(value));
    }
    Ok(())
}

fn remove(doc: &mut DocumentMut, section: &str, name: &str) {
    let Some(table) = doc.get_mut(section).and_then(Item::as_table_like_mut) else {
        return;
    };
    table.remove(name);
    let empty = table.is_empty();
    // A section left empty goes away unless it carries a comment of its own.
    let commented = doc[section]
        .as_table()
        .and_then(|t| t.decor().prefix())
        .is_some_and(|prefix| prefix.as_str().is_some_and(|text| text.contains('#')));
    if empty && !commented {
        doc.as_table_mut().remove(section);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::config::Config;

    #[test]
    fn creates_sections_in_an_empty_file() {
        let text = apply(
            "",
            &[
                ("llm.model", Some(&json!("claude-sonnet-5-5"))),
                ("budget.daily_usd", Some(&json!(30.0))),
            ],
        )
        .expect("edit");
        let config = Config::from_toml_str(&text).expect("valid");
        assert_eq!(config.llm.model, "claude-sonnet-5-5");
        assert_eq!(config.budget.daily_usd, 30.0);
    }

    #[test]
    fn keeps_comments_order_and_other_keys() {
        let before = "# my settings\n[llm]\n# the model\nmodel = \"a\" # inline note\neffort = \"low\"\n\n[mcp]\nwindows_registry = false\n";
        let text = apply(before, &[("llm.model", Some(&json!("b")))]).expect("edit");
        assert!(text.contains("# my settings"));
        assert!(text.contains("# the model"));
        assert!(text.contains("model = \"b\" # inline note"), "{text}");
        assert!(text.contains("effort = \"low\""));
        assert!(text.contains("windows_registry = false"));
    }

    #[test]
    fn unknown_keys_survive_an_edit() {
        let before = "[llm]\nmodel = \"a\"\nfuture_setting = 3\n";
        let text = apply(before, &[("llm.effort", Some(&json!("max")))]).expect("edit");
        assert!(text.contains("future_setting = 3"));
        assert!(text.contains("effort = \"max\""));
    }

    #[test]
    fn removing_a_key_restores_the_default_and_drops_empty_sections() {
        let before = "[budget]\ndaily_usd = 50\n\n[llm]\nmodel = \"x\"\n";
        let text = apply(before, &[("budget.daily_usd", None)]).expect("edit");
        assert!(!text.contains("budget"), "{text}");
        assert_eq!(Config::from_toml_str(&text).expect("valid").budget.daily_usd, 20.0);
        // Removing what is not there is fine.
        assert!(apply("", &[("llm.model", None)]).is_ok());
    }

    #[test]
    fn writes_lists_booleans_and_whole_floats() {
        let text = apply(
            "",
            &[
                ("policy.require_approval", Some(&json!(["payment", "send"]))),
                ("tools.web", Some(&json!(false))),
                ("budget.per_task_usd", Some(&json!(2.0))),
            ],
        )
        .expect("edit");
        let config = Config::from_toml_str(&text).expect("valid");
        assert_eq!(config.policy.require_approval.len(), 2);
        assert!(!config.tools.web);
        assert!(text.contains("per_task_usd = 2.0"), "{text}");
    }

    #[test]
    fn inline_tables_and_bad_files_are_handled() {
        let text = apply("llm = { model = \"a\" }\n", &[("llm.effort", Some(&json!("low")))])
            .expect("edit");
        assert!(Config::from_toml_str(&text).is_ok(), "{text}");
        assert!(apply("llm = 5\n", &[("llm.model", Some(&json!("x")))]).is_err());
        assert!(apply("[llm\n", &[]).is_err());
        assert!(apply("", &[("model", Some(&json!("x")))]).is_err());
    }
}
