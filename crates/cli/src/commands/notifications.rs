//! `openbutler notifications` — the inbox's read and mark surface.
//!
//! Backend-owned end to end: the host stores, filters, counts and
//! composes; this client asks over the wire and prints what came back —
//! the host's count followed by its composed lines, or the whole answer
//! under `--json`. The client never opens the store and never decides
//! what a row says.

use std::path::Path;

use serde_json::{Value, json};

use crate::CliError;

/// The parsed `openbutler notifications` arguments, handed over as one value.
pub struct Args {
    /// The sub-operation: none lists, `read` marks.
    pub action: Option<Action>,
    /// Only unread notifications.
    pub unread: bool,
    /// How many rows to ask for (the host's default is 20).
    pub limit: u32,
    /// Only this kind (`category.thing`).
    pub kind: Option<String>,
    /// Print the whole answer instead of the composed lines.
    pub json: bool,
}

/// The sub-operations.
pub enum Action {
    /// Mark one (by id) or the whole inbox (`all`).
    Read {
        /// The notification id (`notif-…`); omit with `--all`.
        id: Option<String>,
        /// Mark every notification in the inbox.
        all: bool,
    },
}

/// Lists the inbox or marks it read, always through the host's actions.
/// A quiet local pipe starts the host first: the inbox belongs to a
/// daemon that should be running anyway.
pub async fn run(data_dir: &Path, args: Args) -> Result<String, CliError> {
    let mut client = match crate::client::Client::connect(data_dir).await {
        Ok(client) => client,
        Err(_) => {
            crate::commands::daemon::start(data_dir, None, false).await?;
            crate::client::Client::connect(data_dir).await?
        }
    };

    match args.action {
        Some(Action::Read { id, all }) => {
            let mut fields: Vec<(&str, Value)> = Vec::new();
            if let Some(id) = id {
                // Never `id` on the wire: the envelope flattens payload
                // keys, and `id` / `action` / `version` belong to it.
                fields.push(("notificationId", json!(id)));
            }
            if all {
                fields.push(("all", json!(true)));
            }
            let result = crate::commands::daemon::call_fields(
                &mut client,
                "notifications.mark-read",
                fields,
            )
            .await?;
            serde_json::to_string_pretty(&result).map_err(|error| {
                CliError::Answer(format!(
                    "The mark-read answer could not be encoded: {error}"
                ))
            })
        }
        None => {
            let mut fields: Vec<(&str, Value)> = vec![("limit", json!(args.limit))];
            if args.unread {
                fields.push(("unreadOnly", json!(true)));
            }
            if let Some(kind) = &args.kind {
                fields.push(("kind", json!(kind)));
            }
            let result =
                crate::commands::daemon::call_fields(&mut client, "notifications.list", fields)
                    .await?;
            if args.json {
                return serde_json::to_string_pretty(&result).map_err(|error| {
                    CliError::Answer(format!("The inbox answer could not be encoded: {error}"))
                });
            }
            // The host's count and the host's lines, verbatim: the client
            // prints what the daemon composed and lays nothing out itself.
            let unread = result.get("unread").and_then(Value::as_u64).unwrap_or(0);
            let lines = result
                .get("lines")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    CliError::Answer("The host's inbox answer carried no lines.".to_owned())
                })?;
            let mut out = format!("{unread} unread\n");
            for line in lines {
                out.push_str(line.get("text").and_then(Value::as_str).unwrap_or_default());
                out.push('\n');
            }
            Ok(out)
        }
    }
}
