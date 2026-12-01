//! `openbutler backup`: ask the backend to snapshot its own data directory.
//!
//! Wherever the backend is, its data is with it, so this command follows
//! the client's normal discovery: with a stored remote backend it asks that
//! backend and a dial failure surfaces as itself (never a silent switch to
//! another machine); with no stored backend this machine's own daemon is
//! the target - a quiet local pipe starts it first, because the process
//! the snapshot is about should be running anyway. The host writes the
//! files and composes the screen; this client only prints the answer.

use std::path::Path;

use openbutler_protocol::{DaemonRequest, DaemonResponse, ScreenLine};

use crate::{CliError, ui};

/// Runs one snapshot and renders the host's own screen; `--json` carries
/// the raw report (`path`, `entries`, `bytes`, `database`) instead.
pub async fn run(data_dir: &Path, json: bool) -> Result<String, CliError> {
    let has_remote = crate::remote::load(data_dir)
        .map_err(CliError::Backend)?
        .is_some();
    let mut client = if has_remote {
        crate::client::Client::connect(data_dir).await?
    } else {
        match crate::client::Client::connect_local(data_dir).await {
            Ok(client) => client,
            Err(_) => {
                crate::commands::daemon::start(data_dir, None, false).await?;
                crate::client::Client::connect_local(data_dir).await?
            }
        }
    };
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
