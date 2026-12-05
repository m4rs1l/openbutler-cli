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
/// The connection rule decides where the inbox lives: the registered
/// backend, or this machine's host (brought up when absent).
pub async fn run(data_dir: &Path, args: Args) -> Result<String, CliError> {
    let mut client = crate::commands::target::connect_for(data_dir, "notifications.list").await?;

    match args.action {
        Some(Action::Read { id, all }) => {
            // `read all` is the inbox form of the same request: the word
            // is what a hand types, so it maps to the flag instead of
            // looking up a notification nobody ever created.
            let (id, all) = read_targets(id, all);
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

/// What a mark-read request targets: the literal word `all` is the inbox
/// form, a real id marks that one row, and `--all` wins over any id.
fn read_targets(id: Option<String>, all: bool) -> (Option<String>, bool) {
    let all = all || id.as_deref() == Some("all");
    let id = if all { None } else { id };
    (id, all)
}

#[cfg(test)]
mod tests {
    use super::read_targets;

    /// The word a hand types reaches the same wire shape as `--all`, and
    /// a real notification id is never mistaken for it.
    #[test]
    fn the_word_all_is_the_inbox_form_and_a_real_id_stays_one_row() {
        assert_eq!(read_targets(Some("all".to_owned()), false), (None, true));
        assert_eq!(
            read_targets(Some("notif-abc".to_owned()), false),
            (Some("notif-abc".to_owned()), false)
        );
        assert_eq!(read_targets(None, true), (None, true));
        // `--all` wins even when an id was typed along with it.
        assert_eq!(
            read_targets(Some("notif-abc".to_owned()), true),
            (None, true)
        );
    }
}
