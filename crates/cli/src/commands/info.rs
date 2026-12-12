//! `openbutler info` — the daemon's own report, composed by the host,
//! with this client's own identity line typed here.
//!
//! The host answers the `status` action with the finished screen
//! (`lines`): the pid, the start time, the workspace and client counts,
//! the schedule and telegram rows when the host reports them, the
//! unresponsive note, the entry path, and the build trio. This module
//! prints those lines through its glyph palette, appends one blank line
//! and this client's `client:` line, and decides nothing else — each
//! client types its own identity, never shared code. The wire action
//! stays `status`: only this client's verb was renamed, so an older
//! host keeps answering this request unchanged.
//!
//! A host that cannot be reached is not an error on this screen: the
//! question is "which host, is it up", and a calm `state:` line answers
//! it with exit 0. `--json` keeps the raw contract and propagates the
//! dial failure, because that caller asked for the payload, not prose.

use std::path::Path;

use openbutler_client::ClientError;
use openbutler_protocol::DaemonStatus;

use crate::CliError;

/// Fetches `status` and prints the host's screen (or its raw answer with
/// `--json`), followed by this client's own identity line. The version
/// this client carries and the actions it knows ride along, so the host
/// can compute the skew line and the compatibility advice itself.
pub async fn run(data_dir: &Path, json: bool) -> Result<String, CliError> {
    let mut client = match crate::commands::session::open(data_dir).await {
        Ok(client) => client,
        Err(error) => return stopped_screen(error, json),
    };
    let result = super::call_request(&mut client, super::status_request("status")).await?;
    crate::visibility::persist(data_dir, &result);
    if json {
        return Ok(serde_json::to_string_pretty(&result).unwrap_or_else(|_| result.to_string()));
    }
    let status: DaemonStatus =
        serde_json::from_value(result).map_err(|source| CliError::Decode {
            action: "status",
            source,
        })?;
    // Warm the host-catalog cache on the same connection so
    // require_declared answers from facts; the compatibility advice
    // itself is the host's (it compares the actions this client sent
    // with its own catalog and composes the line).
    let about = super::call_request(
        &mut client,
        crate::commands::rpc::shaped("about.report", Vec::new()),
    )
    .await;
    if let Ok(about) = about {
        crate::catalog::store(data_dir, &about);
    }
    if status.lines.is_empty() {
        // A host that predates the screen: nothing to print is honest, but a
        // silent screen would look like a bug, so say what happened.
        return Ok("This host does not send a status screen; update it and try again.".to_owned());
    }
    Ok(format!(
        "{}\n\nclient: {}",
        crate::ui::screen(&status.lines),
        crate::identity()
    ))
}

/// The calm answer for a host that did not answer, or the error itself
/// when it is not the dial's fault. `data_dir` is set only by the local
/// pipe: a registered remote host never names this client's directory,
/// and its endpoint is the address it was registered with. `--json`
/// keeps the raw contract and propagates — that caller wants the
/// payload or nothing, never prose.
fn stopped_screen(error: CliError, json: bool) -> Result<String, CliError> {
    if json {
        return Err(error);
    }
    match error {
        CliError::Client(ClientError::Unreachable {
            endpoint, data_dir, ..
        }) => {
            let state = if data_dir.is_none() {
                format!(
                    "state:     not answering at {endpoint} — start it with: openbutler daemon start"
                )
            } else {
                "state:     no host is running — start it with: openbutler daemon start".to_owned()
            };
            Ok(format!("client: {}\n{state}", crate::identity()))
        }
        other => Err(other),
    }
}
