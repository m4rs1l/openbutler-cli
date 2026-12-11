//! `openbutler device list` and `openbutler device revoke <id>` - this
//! account's own device sessions: who signed in from where, and the door
//! out of one of them. It is the stolen-token recovery a user runs from
//! any device they still hold; another account's sessions are not
//! reachable through these two (the host refuses them on the `self` key).
//!
//! The host composes every screen: the list, the answer, the refusals.
//! This module sends the ask and prints what came back.

use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::CliError;
use crate::commands::session::EnsureDaemon;

/// The host's answer: the finished screen lines.
#[derive(Deserialize)]
struct Answer {
    lines: Vec<crate::ui::ScreenLine>,
}

/// Lists this account's device sessions.
pub async fn list(data_dir: &Path, ensure: &dyn EnsureDaemon) -> Result<String, CliError> {
    let mut client = crate::commands::session::connect_for(data_dir, "device.list", ensure).await?;
    let request = openbutler_protocol::DaemonRequest::new("device-list", "device.list");
    let result = crate::commands::call_request(&mut client, request).await?;
    render(result, "device.list")
}

/// Revokes one of this account's device sessions by its id.
pub async fn revoke(
    data_dir: &Path,
    id: &str,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let mut client =
        crate::commands::session::connect_for(data_dir, "device.revoke", ensure).await?;
    let mut request = openbutler_protocol::DaemonRequest::new("device-revoke", "device.revoke");
    request
        .payload
        .insert("sessionId".to_owned(), Value::String(id.to_owned()));
    let result = crate::commands::call_request(&mut client, request).await?;
    render(result, "device.revoke")
}

/// The host's lines, verbatim - the client lays nothing out itself.
fn render(result: Value, action: &'static str) -> Result<String, CliError> {
    let answer: Answer =
        serde_json::from_value(result).map_err(|source| CliError::Decode { action, source })?;
    Ok(crate::ui::screen(&answer.lines))
}
