//! `openbutler agent-computer [enable|disable|remove]` — the agent
//! computer switch: the per-account docker containers as one feature.
//!
//! Bare, the status screen answers (its `agent computer:` row is the
//! daemon's computed state). With an op, one
//! `settings.set-agent-computer` call carries it and the host answers
//! the finished lines — this module prints them and decides nothing;
//! the op grammar lives in the protocol payload, docker presence is
//! validated host-side.

use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::CliError;
use crate::commands::rpc::call_fields;
use crate::commands::session::EnsureDaemon;

/// The host's answer: the finished lines.
#[derive(Deserialize)]
struct AgentComputerReport {
    lines: Vec<crate::ui::ScreenLine>,
}

/// Runs the command and prints the host's screen.
pub async fn run(
    data_dir: &Path,
    op: Option<String>,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    match op {
        None => crate::commands::info::run(data_dir, false).await,
        Some(op) => {
            let mut client = crate::commands::session::connect_for(
                data_dir,
                "settings.set-agent-computer",
                ensure,
            )
            .await?;
            let result = call_fields(
                &mut client,
                "settings.set-agent-computer",
                vec![("op", Value::String(op))],
            )
            .await?;
            let report: AgentComputerReport =
                serde_json::from_value(result).map_err(|source| CliError::Decode {
                    action: "settings.set-agent-computer",
                    source,
                })?;
            Ok(crate::ui::screen(&report.lines))
        }
    }
}
