//! `openbutler audit` — the audit chain's read surface.
//!
//! Evidence, not a log: the host appends to a hash-chained file and this
//! client only asks `audit.query` and prints what comes back, one record
//! per line (JSONL). Nothing here opens, filters or verifies a file —
//! the chain's integrity belongs to the host that writes it (and its
//! tests), so a client cannot show a view the daemon did not compute.
//!
//! A bare `openbutler audit` is the newest 20 records. `--action` names
//! an `audit.*` event (it travels as the payload's `event` field — the
//! envelope already claims the word `action`); `--actor` is who (a
//! session id, `local`, a username), `--result` is `ok | denied |
//! failed`, and `since`/`until` bound the window (RFC 3339).

use std::path::Path;

use serde_json::{Value, json};

use crate::CliError;

/// The parsed `openbutler audit` arguments.
pub struct Args {
    /// `--action`: the exact `audit.*` event name.
    pub action: Option<String>,
    /// `--actor`: who acted (session id, `local`, username).
    pub actor: Option<String>,
    /// `--result`: `ok | denied | failed`.
    pub result: Option<String>,
    /// `--since`: RFC 3339 lower bound.
    pub since: Option<String>,
    /// `--until`: RFC 3339 upper bound.
    pub until: Option<String>,
    /// `--limit`: how many records to ask for (the host's default 20).
    pub limit: u32,
    /// `--oldest`: ask for the oldest matches first (the default is
    /// newest first).
    pub oldest: bool,
}

/// Runs one chain query and prints the host's records as JSONL.
pub async fn run(data_dir: &Path, args: Args) -> Result<String, CliError> {
    let mut client = match crate::client::Client::connect(data_dir).await {
        Ok(client) => client,
        Err(_) => {
            crate::commands::daemon::start(data_dir, None, false).await?;
            crate::client::Client::connect(data_dir).await?
        }
    };
    let fields = query_fields(&args);
    let result = crate::commands::daemon::call_fields(&mut client, "audit.query", fields).await?;
    let records = result
        .get("records")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            CliError::Answer("The host's audit answer carried no records.".to_owned())
        })?;
    if records.is_empty() {
        return Ok("No audit records.\n".to_owned());
    }
    let mut out = String::new();
    for record in records {
        out.push_str(&record.to_string());
        out.push('\n');
    }
    Ok(out)
}

/// The query payload: `limit` always, every filter that was set, and the
/// order only when it differs from the host's newest-first default.
fn query_fields(args: &Args) -> Vec<(&'static str, Value)> {
    let mut fields: Vec<(&'static str, Value)> = vec![("limit", json!(args.limit))];
    for (name, value) in [
        ("event", &args.action),
        ("actor", &args.actor),
        ("result", &args.result),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> Args {
        Args {
            action: None,
            actor: None,
            result: None,
            since: None,
            until: None,
            limit: 20,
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
