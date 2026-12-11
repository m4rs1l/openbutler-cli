//! `openbutler whoami` - who this connection is, one line from the
//! host: the account (or the machine on the pipe), its role, and the
//! door it came through. `--full` adds the keys the host reports and
//! this client's own registration and session - its files, its facts.

use std::path::Path;

use serde::Deserialize;

use crate::CliError;
use crate::commands::session::EnsureDaemon;

/// The host's answer: the identity line and the facts it owns.
#[derive(Deserialize)]
struct Answer {
    /// The composed identity line, verbatim.
    line: String,
    /// The keys this connection holds (absent = nothing visible).
    #[serde(default)]
    keys: Vec<String>,
}

/// Asks the host who this connection is and prints the line; with
/// `full`, the keys and this client's own registration follow.
pub async fn run(
    data_dir: &Path,
    full: bool,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let mut client = crate::commands::session::connect_for(data_dir, "whoami", ensure).await?;
    let request = openbutler_protocol::DaemonRequest::new("whoami", "whoami");
    let result = crate::commands::call_request(&mut client, request).await?;
    let answer: Answer = serde_json::from_value(result).map_err(|source| CliError::Decode {
        action: "whoami",
        source,
    })?;
    if !full {
        return Ok(answer.line);
    }
    let mut lines = vec![answer.line];
    lines.push(format!("keys:      {}", answer.keys.join(", ")));
    // The registration and the session are this client's own files:
    // the client states its own facts, never the host's.
    if let Ok(Some(target)) = openbutler_client::remote::load_target(data_dir) {
        lines.push(format!("target:    {}:{}", target.host, target.port));
    }
    if let Ok(Some(session)) = openbutler_client::remote::load_session(data_dir) {
        lines.push(format!("session:   until {}", session.expires_at));
    }
    Ok(lines.join("\n"))
}
