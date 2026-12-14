//! `openbutler sandbox network|allowlist` — one-shot sandbox
//! egress management. The daemon owns every decision (mode
//! spelling, domain validity, the own-account rule) and composes
//! the sentence this client only prints; the answer snapshot
//! (`network` + `allowlist`) renders verbatim.

use std::path::Path;

use serde_json::{Value, json};

use crate::CliError;
use crate::args::{AllowlistCommand, SandboxCommand};
use crate::commands::session::EnsureDaemon;

/// One `sandbox.network` round trip: the daemon answers with its
/// sentence plus the effective snapshot.
async fn call(
    data_dir: &Path,
    payload: Value,
    ensure: &dyn EnsureDaemon,
) -> Result<Value, CliError> {
    let mut client =
        crate::commands::session::connect_for(data_dir, "sandbox.network", ensure).await?;
    crate::commands::rpc::call_request(
        &mut client,
        crate::commands::rpc::shaped_object("sandbox.network", &payload),
    )
    .await
}

/// The daemon's composed sentence; a daemon answering without one
/// is not this contract and is said plainly.
fn sentence(result: &Value) -> Result<String, CliError> {
    result
        .get("sentence")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            CliError::Answer("the daemon answered sandbox.network without a sentence".to_owned())
        })
}

/// The `get` rendering: the daemon's summary sentence, then the
/// effective allowlist verbatim (the daemon already sorted the
/// truth it stores; this client only lines it up).
fn render_snapshot(result: &Value) -> Result<String, CliError> {
    let mut text = sentence(result)?;
    let domains: Vec<String> = result
        .get("allowlist")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if !domains.is_empty() {
        text.push_str("\n\nallowlist:\n");
        for domain in &domains {
            text.push_str(domain);
            text.push('\n');
        }
        text.pop();
    }
    Ok(text)
}

/// `sandbox network [off|restricted|open]`: reads the current
/// mode (with the allowlist), or sets it when a mode is named.
pub async fn network(
    data_dir: &Path,
    mode: Option<String>,
    account: Option<String>,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let mut payload = json!({ "command": if mode.is_some() { "set" } else { "get" } });
    if let Some(mode) = &mode {
        payload["network"] = json!(mode);
    }
    if let Some(account) = &account {
        payload["account"] = json!(account);
    }
    let result = call(data_dir, payload, ensure).await?;
    if mode.is_some() {
        sentence(&result)
    } else {
        render_snapshot(&result)
    }
}

/// `sandbox allowlist [list|add <domain>|remove <domain>]`: edits
/// ride the same action; the read half renders like `network`.
pub async fn allowlist(
    data_dir: &Path,
    command: Option<AllowlistCommand>,
    account: Option<String>,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let (payload_command, domain) = match &command {
        None | Some(AllowlistCommand::List) => ("get", None),
        Some(AllowlistCommand::Add { domain }) => ("allow", Some(domain.clone())),
        Some(AllowlistCommand::Remove { domain }) => ("remove", Some(domain.clone())),
    };
    let mut payload = json!({ "command": payload_command });
    if let Some(domain) = domain {
        payload["domain"] = json!(domain);
    }
    if let Some(account) = &account {
        payload["account"] = json!(account);
    }
    let result = call(data_dir, payload, ensure).await?;
    if payload_command == "get" {
        render_snapshot(&result)
    } else {
        sentence(&result)
    }
}

/// Routes one `sandbox` invocation (bare `sandbox` shows the
/// network state, like bare `sandbox network`).
pub async fn run(
    data_dir: &Path,
    command: Option<SandboxCommand>,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    match command {
        None
        | Some(SandboxCommand::Network {
            mode: None,
            account: None,
        }) => network(data_dir, None, None, ensure).await,
        Some(SandboxCommand::Network { mode, account }) => {
            network(data_dir, mode, account, ensure).await
        }
        Some(SandboxCommand::Allowlist { command, account }) => {
            allowlist(data_dir, command, account, ensure).await
        }
    }
}
