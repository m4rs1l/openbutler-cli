//! `openbutler backup [list|delete|restore|schedule]` — the host's
//! snapshot roster and lifecycle.
//!
//! Wherever the backend is, its data is with it, so every verb follows
//! the client's normal discovery: with a stored remote backend the
//! call asks that backend and a dial failure surfaces as itself
//! (never a silent switch to another machine); with no stored backend
//! this machine's own daemon is the target. Bare `backup` creates a
//! snapshot — the process the snapshot is about should be running
//! anyway, so a quiet local pipe starts it first. Delete and restore
//! are host-local acts (the connection rule refuses them against a
//! registered remote host, like `daemon.enable`). The host writes the
//! files and composes the screen; this client only prints the answer.

use std::path::Path;

use openbutler_protocol::{DaemonRequest, DaemonResponse, ScreenLine};
use serde_json::Value;

use crate::BackupCommand;
use crate::commands::rpc::call_fields;
use crate::commands::session::EnsureDaemon;
use crate::{CliError, ui};

/// Runs one backup verb and renders the host's own screen.
pub async fn run(
    data_dir: &Path,
    json: bool,
    command: Option<BackupCommand>,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    match command {
        None => create(data_dir, json, ensure).await,
        Some(BackupCommand::List) => {
            print_lines(data_dir, "admin.backup-list", Vec::new(), ensure).await
        }
        Some(BackupCommand::Delete { id }) => {
            print_lines(
                data_dir,
                "admin.backup-delete",
                vec![("id", Value::String(id))],
                ensure,
            )
            .await
        }
        Some(BackupCommand::Restore { id }) => {
            print_lines(
                data_dir,
                "admin.backup-restore",
                vec![("id", Value::String(id))],
                ensure,
            )
            .await
        }
        Some(BackupCommand::Schedule { action, every }) => match action.as_str() {
            // Status rides the roster answer, whose last line is the
            // schedule state the daemon composed.
            "status" => print_lines(data_dir, "admin.backup-list", Vec::new(), ensure).await,
            "enable" => {
                let mut fields = vec![("enabled", Value::Bool(true))];
                if let Some(seconds) = every {
                    fields.push(("everySeconds", Value::from(seconds)));
                }
                print_lines(data_dir, "settings.set-backup-schedule", fields, ensure).await
            }
            "disable" => {
                print_lines(
                    data_dir,
                    "settings.set-backup-schedule",
                    vec![("enabled", Value::Bool(false))],
                    ensure,
                )
                .await
            }
            other => Err(CliError::Answer(format!(
                "unknown backup schedule action '{other}': use enable, disable, or status."
            ))),
        },
    }
}

/// One daemon call, answered as the host's finished lines.
async fn print_lines(
    data_dir: &Path,
    action: &'static str,
    fields: Vec<(&str, Value)>,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let mut client = crate::commands::session::connect_for(data_dir, action, ensure).await?;
    let result = call_fields(&mut client, action, fields).await?;
    let lines: Vec<ScreenLine> = result
        .get("lines")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|source| CliError::Decode { action, source })?
        .unwrap_or_default();
    Ok(ui::screen(&lines))
}

/// Runs one snapshot and renders the host's own screen; `--json` carries
/// the raw report (`path`, `entries`, `bytes`, `database`) instead.
async fn create(
    data_dir: &Path,
    json: bool,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    // `admin.backup` is a remote action; the connection rule decides the
    // dial (registered backend, or this machine's host).
    let mut client =
        crate::commands::session::connect_for(data_dir, "admin.backup", ensure).await?;
    let request = DaemonRequest::new("admin-backup", "admin.backup");
    let result = match client.call(&request).await? {
        DaemonResponse::Success { result, .. } => result,
        DaemonResponse::Failure { error, .. } => return Err(CliError::Answer(error)),
    };
    if json {
        return serde_json::to_string_pretty(&result).map_err(|error| {
            CliError::Answer(format!("The backup report could not be encoded: {error}"))
        });
    }
    let lines: Vec<ScreenLine> = result
        .get("lines")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|source| CliError::Decode {
            action: "admin.backup",
            source,
        })?
        .unwrap_or_default();
    Ok(ui::screen(&lines))
}
