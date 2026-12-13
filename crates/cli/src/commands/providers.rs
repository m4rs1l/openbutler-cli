//! `openbutler providers add|list|remove` — one-shot provider
//! management. No prompts anywhere: the flags carry the entry, keys
//! arrive as repeatable `--key` values or piped on stdin (never a
//! positional argument a shell history would keep), and the daemon's
//! `settings.setup` performs the one atomic save and composes the
//! sentence this client only prints. `list` rides `config.report`
//! with the limit and filter applied host-side, so a long provider
//! list is bounded by the host, never by this client's memory.

use std::io::BufRead;
use std::path::Path;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::CliError;
use crate::commands::rpc::call_fields;
use crate::commands::session::EnsureDaemon;
use crate::ui;

/// Rows `providers list` shows when the caller names no limit (the
/// args tree's default; the bare verb rides on it).
pub const DEFAULT_LIMIT: u32 = 50;

/// One `config.report` provider row, the facts the list renders.
#[derive(Deserialize)]
struct ProviderRow {
    id: String,
    #[serde(default)]
    enabled: bool,
    #[serde(rename = "keyCount", default)]
    key_count: u64,
    #[serde(rename = "toolCapableCount", default)]
    tool_capable_count: Option<u64>,
    #[serde(default)]
    custom: bool,
}

/// The readiness block's two sentence lists (the host's own words for
/// an empty list; this client only prints them).
#[derive(Clone, Default, Deserialize)]
struct Readiness {
    #[serde(default)]
    problems: Vec<String>,
    #[serde(default)]
    hints: Vec<String>,
}

/// The slice of `config.report` the list renders.
#[derive(Deserialize)]
struct ProviderList {
    #[serde(default)]
    providers: Vec<ProviderRow>,
    #[serde(rename = "providersTotal", default)]
    providers_total: u64,
    #[serde(default)]
    readiness: Readiness,
}

/// Add or update one provider: one `settings.setup` call carrying the
/// single entry, answered with the host's own sentence.
pub async fn add(
    data_dir: &Path,
    id: String,
    url: Option<String>,
    npm: Option<String>,
    keys: Vec<String>,
    key_stdin: bool,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let keys = if key_stdin {
        let stdin = std::io::stdin();
        let mut locked = stdin.lock();
        collect_keys(keys, &mut locked)?
    } else {
        keys
    };
    let mut entry = json!({ "id": id, "keys": keys });
    if let Some(url) = url {
        entry["url"] = json!(url);
    }
    if let Some(npm) = npm {
        entry["npm"] = json!(npm);
    }
    let payload = json!({ "providers": [entry] });
    let mut client =
        crate::commands::session::connect_for(data_dir, "settings.setup", ensure).await?;
    let result = crate::commands::rpc::call_request(
        &mut client,
        crate::commands::rpc::shaped_object("settings.setup", &payload),
    )
    .await?;
    sentence(&result)
}

/// Remove one provider: `settings.setup` with an empty upsert list and
/// the id in `removeProviders` — the host deletes the record, its
/// secrets and its order slot in the same atomic save.
pub async fn remove(
    data_dir: &Path,
    id: String,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let payload = json!({ "providers": [], "removeProviders": [id] });
    let mut client =
        crate::commands::session::connect_for(data_dir, "settings.setup", ensure).await?;
    let result = crate::commands::rpc::call_request(
        &mut client,
        crate::commands::rpc::shaped_object("settings.setup", &payload),
    )
    .await?;
    sentence(&result)
}

/// The host's composed sentence out of a `settings.setup` answer. The
/// words are the daemon's; a daemon that answers without one is not
/// this contract, and that is said plainly instead of recomposed here.
fn sentence(result: &Value) -> Result<String, CliError> {
    result
        .get("sentence")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            CliError::Answer("the daemon answered settings.setup without a sentence".to_owned())
        })
}

/// List providers host-side bounded: the limit and filter ride the
/// `config.report` call, the rows come back already sliced, and the
/// footer counts only what the host reported (`providersTotal`).
pub async fn list(
    data_dir: &Path,
    limit: u32,
    filter: Option<String>,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let mut fields: Vec<(&str, Value)> = vec![("limit", json!(limit))];
    if let Some(filter) = filter {
        fields.push(("filter", json!(filter)));
    }
    let mut client =
        crate::commands::session::connect_for(data_dir, "config.report", ensure).await?;
    let result = call_fields(&mut client, "config.report", fields).await?;
    let report: ProviderList =
        serde_json::from_value(result).map_err(|source| CliError::Decode {
            action: "config.report",
            source,
        })?;
    Ok(render_list(&report))
}

/// The rows as a table, plus the host's own sentences when the slice
/// is empty and the `+N more` footer when the host cut the list off.
fn render_list(report: &ProviderList) -> String {
    if report.providers.is_empty() {
        // Nothing in the slice: the host's readiness sentences name the
        // empty state (and the way out) in its own words.
        let mut lines: Vec<String> = report
            .readiness
            .problems
            .iter()
            .chain(report.readiness.hints.iter())
            .map(|text| ui::info(text))
            .collect();
        if lines.is_empty() {
            lines.push(ui::info("No provider matches."));
        }
        return lines.join("\n");
    }
    let rows: Vec<Vec<String>> = report
        .providers
        .iter()
        .map(|row| {
            vec![
                row.id.clone(),
                if row.enabled { "on" } else { "off" }.to_owned(),
                row.key_count.to_string(),
                row.tool_capable_count
                    .map(|count| count.to_string())
                    .unwrap_or_else(|| "unknown".to_owned()),
                if row.custom {
                    "custom".to_owned()
                } else {
                    "catalog".to_owned()
                },
            ]
        })
        .collect();
    let mut lines = ui::table(&["PROVIDER", "STATE", "KEYS", "TOOLS", "KIND"], &rows);
    let shown = report.providers.len() as u64;
    if report.providers_total > shown {
        lines.push(ui::info(&format!(
            "+{} more of {} - raise --limit or narrow with --filter.",
            report.providers_total - shown,
            report.providers_total
        )));
    }
    lines.join("\n")
}

/// Flag keys first, then piped lines: each non-blank line is one key,
/// trimmed like the masked prompts trim. Order is the caller's; the
/// daemon owns the bounds (0..=16, dedupe) and refuses by name.
fn collect_keys(mut keys: Vec<String>, source: &mut dyn BufRead) -> Result<Vec<String>, CliError> {
    let mut line = String::new();
    loop {
        line.clear();
        let read = source
            .read_line(&mut line)
            .map_err(|error| CliError::Answer(format!("Reading the keys failed: {error}")))?;
        if read == 0 {
            return Ok(keys);
        }
        let key = line.trim();
        if !key.is_empty() {
            keys.push(key.to_owned());
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::io::Cursor;

    #[test]
    fn piped_keys_append_trimmed_and_skip_blanks() {
        let mut source = Cursor::new("  sk-one  \r\n\nsk-two\n   \nsk-three");
        let keys = collect_keys(vec!["sk-flag".to_owned()], &mut source).unwrap();
        assert_eq!(keys, ["sk-flag", "sk-one", "sk-two", "sk-three"]);
    }

    #[test]
    fn eof_immediately_means_no_piped_keys() {
        let mut source = Cursor::new("");
        let keys = collect_keys(Vec::new(), &mut source).unwrap();
        assert!(keys.is_empty(), "an empty pipe adds nothing");
    }

    fn report(providers: Value, total: u64, problems: &[&str], hints: &[&str]) -> ProviderList {
        serde_json::from_value(json!({
            "providers": providers,
            "providersTotal": total,
            "readiness": { "ready": false, "problems": problems, "hints": hints },
        }))
        .unwrap()
    }

    #[test]
    fn the_list_renders_rows_and_counts_only_the_cut_off() {
        let report = report(
            json!([
                { "id": "vercel", "enabled": true, "keyCount": 2, "toolCapableCount": 7, "custom": false },
                { "id": "local", "enabled": false, "keyCount": 0, "toolCapableCount": null, "custom": true },
            ]),
            5,
            &[],
            &[],
        );
        let text = render_list(&report);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with("  PROVIDER"), "{text}");
        assert!(lines[2].starts_with("  vercel"), "{text}");
        assert!(lines[2].contains("catalog"), "{text}");
        assert!(lines[3].starts_with("  local"), "{text}");
        assert!(lines[3].contains("unknown"), "{text}");
        assert!(
            lines[4].contains("+3 more of 5"),
            "the footer counts the host's total, not this slice: {text}"
        );
    }

    #[test]
    fn an_empty_list_prints_the_hosts_owned_sentences() {
        let report = report(
            json!([]),
            0,
            &["No LLM provider is enabled with an API key."],
            &["Add a provider with: openbutler providers add <provider>"],
        );
        assert_eq!(
            render_list(&report),
            "\u{b7} No LLM provider is enabled with an API key.\n\
             \u{b7} Add a provider with: openbutler providers add <provider>"
        );
    }

    #[test]
    fn the_sentence_is_the_daemons_or_a_plain_refusal() {
        assert_eq!(
            sentence(&json!({ "sentence": "Configured provider mock." })).unwrap(),
            "Configured provider mock."
        );
        let error = sentence(&json!({ "settingsFile": "/ob/settings.yaml" })).unwrap_err();
        assert!(error.to_string().contains("without a sentence"), "{error}");
    }
}
