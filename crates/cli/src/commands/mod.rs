//! The S1 commands: one file per verb, each = envelope in, rendered text
//! out. Shared plumbing (dial, correlate, unwrap the success/failure union)
//! lives in [`ask`].

pub mod about;
pub mod agent_computer;
pub mod approve;
pub mod audit;
pub mod backup;
pub mod config;
pub mod connect;
pub mod daemon;
pub mod device;
pub mod executor;
pub mod info;
pub mod keys;
pub mod ledger;
pub mod log;
pub mod login;
pub mod logout;
pub mod mcp;
pub mod models;
pub mod notifications;
pub mod permissions;
pub mod run;
pub mod signin;

pub mod sessions;
pub mod setup;
pub mod skills;
pub mod target;
pub mod terminal;
pub mod usage;
pub mod user;
pub mod whoami;

use std::path::Path;

use openbutler_protocol::{DaemonRequest, DaemonResponse};
use serde_json::Value;

use crate::CliError;

/// Sends one stateless action and returns the daemon's `result` payload.
///
/// Connection, correlation and envelope validation happen in the client;
/// here the success/failure union splits into `Ok(result)` or the daemon's
/// own refusal sentence.
pub async fn ask(data_dir: &Path, action: &str) -> Result<Value, CliError> {
    let mut client = crate::commands::signin::open(data_dir).await?;
    let mut request = DaemonRequest::new(uuid::Uuid::new_v4().to_string(), action);
    stamp_identity(&mut request);
    match client.call(&request).await? {
        DaemonResponse::Success { result, .. } => {
            // The host publishes its keys with the answer; remember them
            // so the next help renders this account's own surface.
            crate::visibility::persist(data_dir, &result);
            Ok(result)
        }
        DaemonResponse::Failure { error, .. } => Err(CliError::Answer(error)),
    }
}

/// One stateless action carrying a single payload field, stamped with
/// this client's identity before it travels.
pub async fn ask_with(
    data_dir: &Path,
    action: &str,
    field: (&str, Value),
) -> Result<Value, CliError> {
    let mut client = crate::commands::signin::open(data_dir).await?;
    let mut request = DaemonRequest::new(uuid::Uuid::new_v4().to_string(), action);
    request.payload.insert(field.0.to_owned(), field.1);
    stamp_identity(&mut request);
    call_request(&mut client, request).await
}

/// States who is asking: the package name and this build's version,
/// inserted only when the caller has not set them. The host's roster
/// reads both to name an attached connection, so a request without them
/// would show up there unnamed. Admission frames (`login`, `auth`) are
/// the client ring's own lane and are never stamped here.
pub(crate) fn stamp_identity(request: &mut DaemonRequest) {
    request
        .payload
        .entry("clientName".to_owned())
        .or_insert_with(|| Value::String(env!("CARGO_PKG_NAME").to_owned()));
    request
        .payload
        .entry("clientVersion".to_owned())
        .or_insert_with(|| Value::String(env!("CARGO_PKG_VERSION").to_owned()));
}

/// Every `status` request is built here so it always carries this
/// client's identity, the client version and the actions this build
/// knows: the host compares the facts with its own catalog and composes
/// the answer (skew line and advice) - no status path can silently lose
/// any of them.
pub(crate) fn status_request(label: &str) -> DaemonRequest {
    let mut request = DaemonRequest::new(label.to_owned(), "status");
    stamp_identity(&mut request);
    request.payload.insert(
        "actions".to_owned(),
        Value::Array(
            openbutler_protocol::ACTIONS
                .iter()
                .map(|action| Value::String(action.name.to_owned()))
                .collect(),
        ),
    );
    request
}

/// Send one already-shaped request: catalog gate, correlation and the
/// success/failure union live in exactly one place. Every shaped
/// request is stamped with this client's identity on the way out.
pub(crate) async fn call_request(
    client: &mut crate::client::Client,
    mut request: DaemonRequest,
) -> Result<Value, CliError> {
    stamp_identity(&mut request);
    daemon::require_declared(&request.action)?;
    match client.call(&request).await? {
        DaemonResponse::Success { result, .. } => Ok(result),
        DaemonResponse::Failure { error, .. } => Err(CliError::Answer(error)),
    }
}

/// The host's identity line for this connection: one request, one
/// composed line. Identity transitions (sign-in, connect-and-sign-in)
/// print it instead of pasting the status screen - the host states
/// who this connection is, the client only renders it.
pub async fn whoami_line(client: &mut crate::client::Client) -> Result<String, CliError> {
    let request = DaemonRequest::new(uuid::Uuid::new_v4().to_string(), "whoami");
    let result = call_request(client, request).await?;
    Ok(result
        .get("line")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Every status request states this client's identity and version
    /// and this build's action list - the host needs all of it to
    /// compose the skew line and the compatibility advice, and a
    /// silently missing field would hide a mismatch from the operator.
    #[test]
    fn every_status_request_states_the_client_identity() {
        let request = status_request("status-after-connect");
        assert_eq!(request.action, "status");
        assert_eq!(
            request.payload.get("clientName"),
            Some(&Value::String(env!("CARGO_PKG_NAME").to_owned())),
            "the client's package name travels with every status request"
        );
        assert_eq!(
            request.payload.get("clientVersion"),
            Some(&Value::String(env!("CARGO_PKG_VERSION").to_owned())),
            "the client version travels with every status request"
        );
        assert_eq!(
            request
                .payload
                .get("actions")
                .and_then(Value::as_array)
                .map(|names| names.len()),
            Some(openbutler_protocol::ACTIONS.len()),
            "the client's own catalog travels with every status request"
        );
    }

    /// The stamp fills only what is missing: a caller that named its own
    /// client keeps that name, and the version is never left behind.
    #[test]
    fn stamp_identity_fills_only_missing_fields() {
        let mut request = DaemonRequest::new("probe", "about.report");
        stamp_identity(&mut request);
        assert_eq!(
            request.payload.get("clientName"),
            Some(&Value::String(env!("CARGO_PKG_NAME").to_owned()))
        );
        assert_eq!(
            request.payload.get("clientVersion"),
            Some(&Value::String(env!("CARGO_PKG_VERSION").to_owned()))
        );

        let mut custom = DaemonRequest::new("probe", "about.report");
        custom.payload.insert(
            "clientName".to_owned(),
            Value::String("other-client".to_owned()),
        );
        stamp_identity(&mut custom);
        assert_eq!(
            custom.payload.get("clientName"),
            Some(&Value::String("other-client".to_owned())),
            "an explicit name is never overwritten"
        );
        assert_eq!(
            custom.payload.get("clientVersion"),
            Some(&Value::String(env!("CARGO_PKG_VERSION").to_owned()))
        );
    }

    /// Source scan: outside this file (the single builder), no command may
    /// assemble a bare `status` request - they all go through
    /// `status_request`, so none can forget the identity fields.
    #[test]
    fn no_command_builds_a_status_request_around_the_builder() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let src = manifest.join("src");
        let mut violations = Vec::new();
        for entry in walk(&src, &mut Vec::new()) {
            let text = std::fs::read_to_string(&entry).expect("read source");
            if entry.ends_with("commands/mod.rs") {
                continue; // the builder itself lives here
            }
            // A real assembly of a bare `status` request, on one line:
            // everything else (`status_request(...)`, decode labels) is not
            // a request builder.
            if text
                .lines()
                .any(|line| line.contains("DaemonRequest::new") && line.contains("\"status\""))
            {
                violations.push(entry.display().to_string());
            }
        }
        assert!(
            violations.is_empty(),
            "build status through status_request(): {violations:?}"
        );
    }

    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) -> Vec<std::path::PathBuf> {
        for entry in std::fs::read_dir(dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                out.push(path);
            }
        }
        out.to_owned()
    }
}
