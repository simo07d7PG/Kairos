//! Changing single settings in the config file text without rewriting the
//! rest of it: comments, key order and keys not mentioned stay as they were.

use std::collections::BTreeMap;

use serde_json::Value;
use toml_edit::{Array, ArrayOfTables, DocumentMut, InlineTable, Item, Table, Value as TomlValue};

use crate::config::{McpApproval, McpServerConfig};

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

fn strings(items: &[String]) -> TomlValue {
    let mut array = Array::new();
    for item in items {
        array.push(item.as_str());
    }
    array.into()
}

/// Sets `name` in `table` to `value`, or removes it for `None`. A value that
/// is replaced keeps the comments around it.
fn put(table: &mut Table, name: &str, value: Option<TomlValue>) {
    match value {
        Some(mut value) => {
            if let Some(item) = table.get_mut(name) {
                if let Some(old) = item.as_value() {
                    *value.decor_mut() = old.decor().clone();
                }
                *item = Item::Value(value);
            } else {
                table.insert(name, Item::Value(value));
            }
        }
        None => {
            table.remove(name);
        }
    }
}

/// Makes the string table `name` hold exactly `map`, in place when it already exists.
fn put_map(table: &mut Table, name: &str, map: &BTreeMap<String, String>) {
    if map.is_empty() {
        table.remove(name);
        return;
    }
    if let Some(existing) = table.get_mut(name).and_then(Item::as_table_like_mut) {
        let stale: Vec<String> = existing
            .iter()
            .map(|(key, _)| key.to_owned())
            .filter(|k| !map.contains_key(k))
            .collect();
        for key in stale {
            existing.remove(&key);
        }
        for (key, value) in map {
            match existing.get_mut(key) {
                Some(item) => {
                    let mut new: TomlValue = value.as_str().into();
                    if let Some(old) = item.as_value() {
                        *new.decor_mut() = old.decor().clone();
                    }
                    *item = Item::Value(new);
                }
                None => {
                    existing.insert(key, Item::Value(value.as_str().into()));
                }
            }
        }
        return;
    }
    let mut inline = InlineTable::new();
    for (key, value) in map {
        inline.insert(key, value.as_str().into());
    }
    table.insert(name, Item::Value(inline.into()));
}

/// Adds the connected service `server` to the config text, or replaces the
/// one with the same name. Only non-secret settings are written (the names of
/// secrets, never their values). Comments and other entries stay as they were.
pub fn upsert_mcp_server(existing: &str, server: &McpServerConfig) -> Result<String, String> {
    let mut doc: DocumentMut = existing.parse().map_err(|error| format!("{error}"))?;
    let servers = servers_of(&mut doc)?;
    let found = servers
        .iter()
        .position(|table| table.get("name").and_then(Item::as_str) == Some(server.name.as_str()));
    let table = match found {
        Some(index) => servers.get_mut(index).ok_or("server entry vanished")?,
        None => {
            servers.push(Table::new());
            servers.iter_mut().last().ok_or("cannot add a server entry")?
        }
    };
    put(table, "name", Some(server.name.as_str().into()));
    let remote = server.url.is_some();
    put(table, "command", (!remote).then(|| server.command.as_str().into()));
    put(table, "args", (!remote && !server.args.is_empty()).then(|| strings(&server.args)));
    put(table, "url", server.url.as_deref().map(Into::into));
    put_map(table, "env", &server.env);
    put_map(table, "headers", &server.headers);
    put(table, "secret_env", (!server.secret_env.is_empty()).then(|| strings(&server.secret_env)));
    put(
        table,
        "secret_headers",
        (!server.secret_headers.is_empty()).then(|| strings(&server.secret_headers)),
    );
    put(table, "oauth", server.oauth.then(|| true.into()));
    put(table, "enabled", (!server.enabled).then(|| false.into()));
    put(
        table,
        "disabled_tools",
        (!server.disabled_tools.is_empty()).then(|| strings(&server.disabled_tools)),
    );
    let approval = match server.approval {
        McpApproval::ReadOnly => "read_only",
        McpApproval::Ask => "ask",
        McpApproval::Auto => "auto",
    };
    put(table, "approval", Some(approval.into()));
    Ok(doc.to_string())
}

/// Removes the connected service called `name` from the config text.
pub fn remove_mcp_server(existing: &str, name: &str) -> Result<String, String> {
    let mut doc: DocumentMut = existing.parse().map_err(|error| format!("{error}"))?;
    let servers = servers_of(&mut doc)?;
    let index = servers
        .iter()
        .position(|table| table.get("name").and_then(Item::as_str) == Some(name))
        .ok_or_else(|| format!("no server named {name}"))?;
    servers.remove(index);
    let empty = servers.is_empty();
    if empty {
        // Leave the section only when it carries other settings.
        if let Some(mcp) = doc.get_mut("mcp").and_then(Item::as_table_mut) {
            mcp.remove("servers");
            if mcp.is_empty() && mcp.is_implicit() {
                doc.as_table_mut().remove("mcp");
            }
        }
    }
    Ok(doc.to_string())
}

/// The `[[mcp.servers]]` list, created when missing.
fn servers_of(doc: &mut DocumentMut) -> Result<&mut ArrayOfTables, String> {
    let mcp = doc.as_table_mut().entry("mcp").or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    let mcp = mcp.as_table_mut().ok_or("[mcp] in the config file is not a table")?;
    let servers = mcp.entry("servers").or_insert_with(|| Item::ArrayOfTables(ArrayOfTables::new()));
    servers.as_array_of_tables_mut().ok_or_else(|| {
        "mcp.servers in the config file is written as an inline list, which cannot be edited here"
            .to_owned()
    })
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

    fn server_with_secrets() -> McpServerConfig {
        let mut server = McpServerConfig::remote("notes", "https://example.test/mcp");
        server.headers.insert("X-Team".into(), "kairos".into());
        server.secret_headers = vec!["Authorization".into()];
        server.oauth = true;
        server.disabled_tools = vec!["delete_all".into()];
        server.approval = McpApproval::Ask;
        server
    }

    #[test]
    fn adds_a_server_and_keeps_everything_else() {
        let before = "# my settings
[llm]
# the model
model = \"a\" # note
\n# my first server\n[[mcp.servers]]\nname = \"files\"\ncommand = \"npx\" # runs it\nargs = [\"-y\", \"x\"]\n\n[mcp.servers.env]\n# where\nHOME_DIR = \"D:/notes\"\n";
        let text = upsert_mcp_server(before, &server_with_secrets()).expect("edit");
        for kept in [
            "# my settings",
            "# the model",
            "model = \"a\" # note",
            "# my first server",
            "command = \"npx\" # runs it",
            "# where",
        ] {
            assert!(text.contains(kept), "lost {kept}: {text}");
        }
        let config = Config::from_toml_str(&text).expect("valid");
        assert_eq!(config.mcp.servers.len(), 2);
        assert_eq!(config.mcp.servers[1], server_with_secrets());
        assert_eq!(config.mcp.servers[0].env["HOME_DIR"], "D:/notes");
    }

    #[test]
    fn editing_a_server_changes_it_in_place() {
        let before = "[[mcp.servers]]\n# the notes server\nname = \"notes\"\nurl = \"https://old.test/mcp\" # old\nenabled = false\n\n[[mcp.servers]]\nname = \"other\"\ncommand = \"x\"\n";
        let mut server = McpServerConfig::remote("notes", "https://new.test/mcp");
        server.secret_headers = vec!["X-Key".into()];
        let text = upsert_mcp_server(before, &server).expect("edit");
        assert!(text.contains("# the notes server") && text.contains("# old"), "{text}");
        let config = Config::from_toml_str(&text).expect("valid");
        assert_eq!(config.mcp.servers.len(), 2);
        assert_eq!(config.mcp.servers[0].url.as_deref(), Some("https://new.test/mcp"));
        // `enabled = false` was dropped because the default (on) applies again.
        assert!(config.mcp.servers[0].enabled);
        assert_eq!(config.mcp.servers[1].command, "x");
    }

    #[test]
    fn removes_a_server_and_an_emptied_section() {
        let text = upsert_mcp_server("# top\n", &server_with_secrets()).expect("add");
        let other =
            upsert_mcp_server(&text, &McpServerConfig::local("files", "node")).expect("add");
        let removed = remove_mcp_server(&other, "notes").expect("remove");
        let config = Config::from_toml_str(&removed).expect("valid");
        assert_eq!(config.mcp.servers.len(), 1);
        assert!(removed.contains("# top"));
        let none = remove_mcp_server(&removed, "files").expect("remove");
        assert!(!none.contains("mcp"), "{none}");
        assert!(none.contains("# top"));
        assert!(remove_mcp_server(&none, "files").is_err());
    }

    #[test]
    fn a_server_entry_never_gets_secret_values() {
        let mut server = McpServerConfig::local("files", "node");
        server.secret_env = vec!["API_TOKEN".into()];
        let text = upsert_mcp_server("", &server).expect("add");
        assert!(text.contains("secret_env = [\"API_TOKEN\"]"), "{text}");
        assert!(!text.contains("API_TOKEN ="), "{text}");
        assert!(upsert_mcp_server("mcp = 5\n", &server).is_err());
        assert!(
            upsert_mcp_server("[mcp]\nservers = [{name = \"a\", command = \"b\"}]\n", &server)
                .is_err()
        );
    }

    #[test]
    fn old_server_entries_still_load() {
        let old = "[[mcp.servers]]\nname = \"windows-mcp\"\ncommand = \"uvx\"\nargs = [\"windows-mcp\"]\n";
        let config = Config::from_toml_str(old).expect("valid");
        let server = &config.mcp.servers[0];
        assert!(server.enabled && !server.oauth && server.url.is_none());
        assert!(server.secret_env.is_empty() && server.disabled_tools.is_empty());
    }
}
