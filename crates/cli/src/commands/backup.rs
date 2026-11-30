//! `openbutler backup`: ask the host to snapshot its own data directory.
//!
//! The host writes the files and composes the screen — this client only
//! asks over the local pipe and prints what came back. The target is this
//! machine's own host, so the call always dials the local endpoint: a
//! stored remote backend must not snapshot someone else's directory
//! (`admin create`'s rule, the same boundary), and a quiet local pipe
//! starts the host first — the process the snapshot is about should be
//! running anyway.

use std::path::Path;

use openbutler_protocol::{DaemonRequest, DaemonResponse, ScreenLine};

use crate::{CliError, ui};

/// Runs one snapshot and renders the host's own screen; `--json` carries
/// the raw report (`path`, `entries`, `bytes`, `database`) instead.
pub async fn run(data_dir: &Path, json: bool) -> Result<String, CliError> {
    let mut client = match crate::client::Client::connect_local(data_dir).await {
        Ok(client) => client,
        Err(_) => {
            crate::commands::daemon::start(data_dir, None, false).await?;
            crate::client::Client::connect_local(data_dir).await?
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
