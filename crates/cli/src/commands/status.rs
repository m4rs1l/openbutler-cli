//! `openbutler status` — the daemon's own report, composed by the host.
//!
//! The host answers `DaemonStatus` with the finished screen (`lines`): the
//! pid, the start time, the workspace and client counts, the schedule and
//! telegram rows when the host reports them, the unresponsive note, the
//! entry path, and the build trio. This module prints those lines through
//! its glyph palette and decides nothing.

use std::path::Path;

use openbutler_protocol::DaemonStatus;

use crate::CliError;

/// Fetches `status` and prints the host's screen (or its raw answer with
/// `--json`). The version this client carries rides along, so the host
/// can compute the skew sentence itself.
pub async fn run(data_dir: &Path, json: bool) -> Result<String, CliError> {
    let mut client = crate::client::Client::connect(data_dir).await?;
    let result = super::call_request(&mut client, super::status_request("status")).await?;
    if json {
        return Ok(serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string()));
    }
    let status: DaemonStatus =
        serde_json::from_value(result).map_err(|source| CliError::Decode {
            action: "status",
            source,
        })?;
    // Compatibility from facts, on the same connection: the host's
    // declared actions cache beside the answer, and the screen names the
    // ones this build does not know. Version numbers alone prove nothing
    // (two builds may differ and still speak one contract).
    let about = super::call_request(
        &mut client,
        openbutler_protocol::DaemonRequest::new("catalog-refresh", "about.report"),
    )
    .await;
    if let Ok(about) = about {
        crate::catalog::store(data_dir, &about);
    }
    let lacking = crate::catalog::host_lacks(data_dir);
    if status.lines.is_empty() {
        // A host that predates the screen: nothing to print is honest, but a
        // silent status would look like a bug, so say what happened.
        return Ok("This host does not send a status screen; update it and try again.".to_owned());
    }
    let mut text = crate::ui::screen(&status.lines);
    if !lacking.is_empty() {
        text.push('\n');
        text.push_str(&crate::ui::info(&format!(
            "daemon declares {} action(s) this build does not know: {}",
            lacking.len(),
            lacking.join(", ")
        )));
    }
    Ok(text)
}
