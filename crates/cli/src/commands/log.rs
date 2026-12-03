//! `openbutler log` — the log system's read and control surface.
//!
//! Backend-owned end to end: the host reads its own segmented ring and
//! answers `logs.query`; this client asks over the wire and prints the
//! records as JSONL — one host-built object per line, exactly as they
//! came back. The client never opens a log file, never learns its path
//! and never filters on its own; every decision in this command is the
//! daemon's.
//!
//! A bare `openbutler log` is the host's newest 20 records (the owner's
//! default). `--follow` keeps asking the same query every 500 ms and
//! prints only records it has not shown yet — the contract's query is
//! one request and one answer, so the live view is a poll loop rather
//! than a stream, and a dead host ends the command with its own error.
//! `--set-level` moves the host's thresholds (optionally one category's)
//! and prints the snapshot the host answered with, so the operator sees
//! what the daemon actually applied.

use std::collections::HashSet;
use std::path::Path;

use serde_json::{Value, json};

use crate::CliError;

/// The parsed `openbutler log` arguments, handed over as one value.
pub struct Args {
    /// `--set-level <level>`: move a threshold instead of querying.
    pub set_level: Option<String>,
    /// `--level`: the query's level filter.
    pub level: Option<String>,
    /// `--event`: exact event name filter.
    pub event: Option<String>,
    /// `--session`: the correlation column filter.
    pub session: Option<String>,
    /// `--code`: the status/error code filter.
    pub code: Option<String>,
    /// `--category`: the subsystem filter (and `--set-level`'s target).
    pub category: Option<String>,
    /// `--since`: RFC 3339 lower bound.
    pub since: Option<String>,
    /// `--until`: RFC 3339 upper bound.
    pub until: Option<String>,
    /// `--limit`: how many records to ask for (the host's default is 20).
    pub limit: u32,
    /// `--follow`: keep printing new records until interrupted.
    pub follow: bool,
    /// `--oldest`: ask for the oldest matches first (the default is
    /// newest first).
    pub oldest: bool,
}

/// Runs one query (or one level change) and renders the host's answer.
/// A quiet local pipe starts the host first: the log being read belongs
/// to a daemon that should be running anyway.
pub async fn run(data_dir: &Path, args: Args) -> Result<String, CliError> {
    let mut client = match crate::client::Client::connect(data_dir).await {
        Ok(client) => client,
        Err(_) => {
            crate::commands::daemon::start(data_dir, None, false).await?;
            crate::client::Client::connect(data_dir).await?
        }
    };

    if let Some(level) = args.set_level {
        let mut fields: Vec<(&str, Value)> = vec![("level", json!(level))];
        if let Some(category) = &args.category {
            fields.push(("category", json!(category)));
        }
        let result =
            crate::commands::daemon::call_fields(&mut client, "logs.set-level", fields).await?;
        return serde_json::to_string_pretty(&result).map_err(|error| {
            CliError::Answer(format!("The level report could not be encoded: {error}"))
        });
    }

    let query = query_fields(&args);
    let result =
        crate::commands::daemon::call_fields(&mut client, "logs.query", query.clone()).await?;
    let mut seen = HashSet::new();
    let mut out = render(&result, &mut seen)?;
    if !args.follow {
        if out.is_empty() {
            out.push_str("No log records.\n");
        }
        return Ok(out);
    }

    // The live view: same query, newest records, only unseen ones — each
    // batch printed as it arrives so a pipe consumer sees records live.
    use std::io::Write;
    print!("{out}");
    let _ = std::io::stdout().flush();
    out.clear();
    loop {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        let result =
            crate::commands::daemon::call_fields(&mut client, "logs.query", query.clone()).await?;
        let chunk = render(&result, &mut seen)?;
        if !chunk.is_empty() {
            print!("{chunk}");
            let _ = std::io::stdout().flush();
        }
    }
}

/// The query payload: `limit` always, every filter that was set, and the
/// order only when it differs from the host's newest-first default.
fn query_fields(args: &Args) -> Vec<(&'static str, Value)> {
    let mut fields: Vec<(&'static str, Value)> = vec![("limit", json!(args.limit))];
    for (name, value) in [
        ("level", &args.level),
        ("event", &args.event),
        ("session", &args.session),
        ("code", &args.code),
        ("category", &args.category),
        ("since", &args.since),
        ("until", &args.until),
    ] {
        if let Some(text) = value {
            fields.push((name, json!(text)));
        }
    }
    if args.oldest {
        fields.push(("order", json!("oldest")));
    }
    fields
}

/// One JSON object per line, in the host's order, skipping anything
/// already shown (by `eventid`; a legacy record without one dedupes by
/// its own line).
fn render(result: &Value, seen: &mut HashSet<String>) -> Result<String, CliError> {
    let records = result
        .get("records")
        .and_then(Value::as_array)
        .ok_or_else(|| CliError::Answer("The host's log answer carried no records.".to_owned()))?;
    let mut out = String::new();
    for record in records {
        let line = record.to_string();
        let key = record
            .get("eventid")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| line.clone());
        if !seen.insert(key) {
            continue;
        }
        out.push_str(&line);
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> Args {
        Args {
            set_level: None,
            level: None,
            event: None,
            session: None,
            code: None,
            category: None,
            since: None,
            until: None,
            limit: 20,
            follow: false,
            oldest: false,
        }
    }

    /// The default query states only its limit and filters: the order is
    /// the host's decision (newest first) unless the flag asks otherwise.
    #[test]
    fn the_default_query_leaves_the_order_to_the_host() {
        let fields = query_fields(&args());
        assert!(
            !fields.iter().any(|(name, _)| *name == "order"),
            "no order field by default: {fields:?}"
        );
    }

    #[test]
    fn oldest_sends_its_order() {
        let mut requested = args();
        requested.oldest = true;
        assert!(
            query_fields(&requested).contains(&("order", json!("oldest"))),
            "order: oldest travels"
        );
    }
}
