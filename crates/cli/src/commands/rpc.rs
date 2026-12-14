//! Shared RPC plumbing: stateless asks, shaped requests through
//! the catalog gate, and the wire helpers (`call_fields` and kin)
//! every command shares. One place stamps identity, gates the
//! action against the catalog, and splits the success/failure
//! union; one place dials for a stateless ask.

use std::path::Path;

use openbutler_protocol::{DaemonRequest, DaemonResponse, ScreenLine};
use serde_json::{Value, json};

use crate::CliError;

/// Builds one shaped request: a fresh correlation id plus the
/// payload fields, flattened into the envelope. Sending it is
/// `call_request`'s job (stamp + catalog gate).
pub(crate) fn shaped(action: &str, fields: Vec<(&str, Value)>) -> DaemonRequest {
    let mut request = DaemonRequest::new(uuid::Uuid::new_v4().to_string(), action);
    for (key, value) in fields {
        request.payload.insert(key.to_owned(), value);
    }
    request
}

/// [`shaped`] from a whole payload object: its fields become the
/// request payload, exactly as the hand-built requests did.
pub(crate) fn shaped_object(action: &str, payload: &Value) -> DaemonRequest {
    let fields: Vec<(&str, Value)> = payload
        .as_object()
        .map(|fields| {
            fields
                .iter()
                .map(|(key, value)| (key.as_str(), value.clone()))
                .collect()
        })
        .unwrap_or_default();
    shaped(action, fields)
}

/// The shared query-field shape for the ledger-shaped reads
/// (`logs.query`, `audit.query`): `limit` always, each set text
/// filter in the caller's order, then the oldest-first order only
/// when asked for.
pub(crate) fn query_fields(
    limit: impl Into<Value>,
    text_fields: &[(&'static str, &Option<String>)],
    oldest: bool,
) -> Vec<(&'static str, Value)> {
    let mut fields: Vec<(&'static str, Value)> = vec![("limit", limit.into())];
    for (name, value) in text_fields {
        if let Some(text) = value {
            fields.push((name, json!(text)));
        }
    }
    if oldest {
        fields.push(("order", json!("oldest")));
    }
    fields
}

/// One stateless action, opened through the session gate and
/// decoded into the caller's answer type in one place.
pub(crate) async fn ask_typed<T: serde::de::DeserializeOwned>(
    data_dir: &std::path::Path,
    action: &str,
    label: &'static str,
    fields: Vec<(&str, Value)>,
) -> Result<T, CliError> {
    let mut client = crate::commands::session::open(data_dir).await?;
    let result = call_request(&mut client, shaped(action, fields)).await?;
    serde_json::from_value(result).map_err(|source| CliError::Decode {
        action: label,
        source,
    })
}

/// The host's finished lines out of an answer, decoded in one place.
pub(crate) fn screen_lines(
    action: &'static str,
    result: &Value,
) -> Result<Vec<ScreenLine>, CliError> {
    serde_json::from_value(result["lines"].clone())
        .map_err(|source| CliError::Decode { action, source })
}

/// Sends one stateless action and returns the daemon's `result` payload.
///
/// Connection, correlation and envelope validation happen in the client;
/// here the success/failure union splits into `Ok(result)` or the daemon's
/// own refusal sentence.
pub async fn ask(data_dir: &Path, action: &str) -> Result<Value, CliError> {
    let mut client = crate::commands::session::open(data_dir).await?;
    let mut request = DaemonRequest::new(uuid::Uuid::new_v4().to_string(), action);
    stamp_identity(&mut request);
    match client.call(&request).await? {
        DaemonResponse::Success { result, .. } => Ok(result),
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
    let mut client = crate::commands::session::open(data_dir).await?;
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
    client: &mut openbutler_client::Client,
    mut request: DaemonRequest,
) -> Result<Value, CliError> {
    stamp_identity(&mut request);
    require_declared(&request.action)?;
    match client.call(&request).await? {
        DaemonResponse::Success { result, .. } => Ok(result),
        DaemonResponse::Failure { error, .. } => Err(CliError::Answer(error)),
    }
}

/// The host's identity line for this connection: one request, one
/// composed line. Identity transitions (sign-in, connect-and-sign-in)
/// print it instead of pasting the status screen - the host states
/// who this connection is, the client only renders it.
pub async fn whoami_line(client: &mut openbutler_client::Client) -> Result<String, CliError> {
    let request = DaemonRequest::new(uuid::Uuid::new_v4().to_string(), "whoami");
    let result = call_request(client, request).await?;
    Ok(result
        .get("line")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned())
}

/// One request on an open connection, answered as the daemon's payload.
pub(crate) async fn call_on(
    client: &mut openbutler_client::Client,
    action: &str,
    payload: Option<(&str, serde_json::Value)>,
) -> Result<serde_json::Value, CliError> {
    let fields: Vec<(&str, serde_json::Value)> = payload.into_iter().collect();
    call_fields(client, action, fields).await
}

/// One request with any number of payload fields (the envelope flattens
/// them), answered as the daemon's payload.
pub(crate) async fn call_fields(
    client: &mut openbutler_client::Client,
    action: &str,
    fields: Vec<(&str, serde_json::Value)>,
) -> Result<serde_json::Value, CliError> {
    let mut request =
        openbutler_protocol::DaemonRequest::new(uuid::Uuid::new_v4().to_string(), action);
    for (key, value) in fields {
        request.payload.insert(key.to_owned(), value);
    }
    // `call_request` carries the catalog gate: one place refuses a name
    // the contract does not declare.
    call_request(client, request).await
}

/// Refuses a name neither this build nor the host declares. The pin is
/// the offline first answer; a fresh host catalog beats it, so a stale
/// pin never refuses an action the host actually declares (the
/// `config update` incident: the daemon had it, the frozen catalog did
/// not). With no cache the pin decides - offline help keeps working.
pub(crate) fn require_declared(action: &str) -> Result<(), CliError> {
    require_declared_at(&crate::data_dir::data_dir(), action)
}

/// The same gate against an explicit data dir (the cache lives there).
pub(crate) fn require_declared_at(data_dir: &Path, action: &str) -> Result<(), CliError> {
    if openbutler_protocol::is_known(action) {
        return Ok(());
    }
    if crate::catalog::host_declares(data_dir, action) {
        return Ok(());
    }
    Err(CliError::Answer(format!("Unknown action: {action}.")))
}

pub(crate) fn decode_status(
    result: serde_json::Value,
) -> Result<openbutler_protocol::DaemonStatus, CliError> {
    serde_json::from_value(result).map_err(|source| CliError::Decode {
        action: "status",
        source,
    })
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
            if entry.ends_with("commands/rpc.rs") {
                continue; // the builder itself lives in rpc.rs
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

    /// Source scan: no command dials or sends around the session gate.
    /// Every verb reaches the host through `session::connect_for` (or
    /// `session::open` for the streaming run) and sends through this
    /// module's `call_request`/`call_fields`/`ask*` helpers, so the
    /// identity stamp and the catalog gate cannot be skipped. The
    /// allowlisted files are the gate itself (`session.rs`), the
    /// sign-in acts (`connect.rs`/`login.rs`/`logout.rs`, which dial
    /// to register or authenticate), the daemon lifecycle's own local
    /// probes, and the tui adapter (`backend.rs`), which owns its
    /// streaming wire shaping.
    #[test]
    fn no_command_dials_around_the_session_gate() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let src = manifest.join("src");
        let rules: &[(&str, &[&str])] = &[
            (
                "Client::connect(",
                &[
                    "commands/session.rs",
                    "commands/daemon/lifecycle.rs",
                    "backend.rs",
                ],
            ),
            (
                "Client::connect_local(",
                &[
                    "commands/session.rs",
                    "commands/login.rs",
                    "commands/logout.rs",
                    "commands/daemon/lifecycle.rs",
                    "commands/daemon/spawn.rs",
                ],
            ),
            (
                "connect_local_plane",
                &["commands/daemon/spawn.rs", "uninstall.rs"],
            ),
            ("connect_control_plane", &["commands/daemon/lifecycle.rs"]),
            (
                "dial_remote",
                &[
                    "commands/session.rs",
                    "commands/connect.rs",
                    "commands/login.rs",
                    "commands/logout.rs",
                ],
            ),
            (".call(", &[]),
            ("call_with_events", &["commands/run.rs", "backend.rs"]),
            (
                "DaemonRequest::new(",
                &[
                    "commands/logout.rs",
                    "backend.rs",
                    "commands/daemon/wire.rs",
                ],
            ),
        ];
        let mut violations = Vec::new();
        for entry in walk(&src, &mut Vec::new()) {
            if entry.ends_with("commands/rpc.rs") {
                continue; // the gate itself, and this scan's home
            }
            let text = std::fs::read_to_string(&entry).expect("read source");
            for (pattern, allowed) in rules {
                if text.contains(pattern) && !allowed.iter().any(|suffix| entry.ends_with(suffix)) {
                    violations.push(format!("{}: {pattern}", entry.display()));
                }
            }
        }
        assert!(
            violations.is_empty(),
            "dial and send through session/rpc (see DESIGN R1): {violations:?}"
        );
    }

    /// Source scan: stdio and environment reads stay at the edges.
    /// Handlers return text or write to injected writers; only the
    /// composition root (`lib.rs` printing, `terminal.rs` prompting),
    /// the interactive prompt paths, and the entry points that lock
    /// stdin or check for a terminal touch stdio directly. The data
    /// directory env is read only in `data_dir.rs` (the daemon exe
    /// override in spawn, the executor/install-dir overrides, the
    /// device label in connect, and uninstall's profile paths are
    /// the documented exceptions).
    #[test]
    fn no_command_touches_stdio_or_env_around_the_edges() {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let src = manifest.join("src");
        let rules: &[(&str, &[&str])] = &[
            ("println!(", &["app.rs", "main.rs", "commands/terminal.rs"]),
            (
                "print!(",
                &["app.rs", "commands/terminal.rs", "uninstall.rs"],
            ),
            (
                "stdin()",
                &[
                    "commands/terminal.rs",
                    "commands/prompt.rs",
                    "commands/run.rs",
                    "commands/connect.rs",
                    "commands/login.rs",
                    "commands/user.rs",
                    "commands/providers.rs",
                    "commands/keys.rs",
                    "commands/mcp.rs",
                    "uninstall.rs",
                ],
            ),
            (
                "env::var",
                &[
                    "data_dir.rs",
                    "commands/daemon/spawn.rs",
                    "commands/connect.rs",
                    "commands/executor.rs",
                    "uninstall.rs",
                ],
            ),
        ];
        let mut violations = Vec::new();
        for entry in walk(&src, &mut Vec::new()) {
            if entry.ends_with("commands/rpc.rs") {
                continue; // this scan's home carries the pattern literals
            }
            let text = std::fs::read_to_string(&entry).expect("read source");
            for (pattern, allowed) in rules {
                if text.contains(pattern) && !allowed.iter().any(|suffix| entry.ends_with(suffix)) {
                    violations.push(format!("{}: {pattern}", entry.display()));
                }
            }
        }
        assert!(
            violations.is_empty(),
            "stdio/env only at the documented edges: {violations:?}"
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod catalog_tests {
    use super::require_declared_at;

    #[test]
    fn a_declared_action_is_let_through() {
        require_declared_at(std::path::Path::new("."), "session.search")
            .expect("session.search is in the contract");
        require_declared_at(std::path::Path::new("."), "status")
            .expect("status is in the contract");
    }

    #[test]
    fn a_typo_is_refused_before_the_dial() {
        let error = require_declared_at(std::path::Path::new("."), "session.serach")
            .expect_err("a typo must not go out");
        assert!(
            error.to_string().contains("Unknown action: session.serach"),
            "the sentence names the unknown action plainly: {error}"
        );
    }

    /// The live catalog beats a stale pin: an action this build's frozen
    /// catalog does not know, but the host declares (cached from
    /// `about.report`), goes out. Without the cache the pin decides.
    #[test]
    fn the_host_catalog_beats_a_stale_pin() {
        let dir = std::env::temp_dir().join(format!("ob-catalog-gate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fetched_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        std::fs::write(
            dir.join("catalog.json"),
            format!(r#"{{"v":1,"fetchedAt":{fetched_at},"actions":["host.only.action"]}}"#),
        )
        .unwrap();

        assert!(
            require_declared_at(&dir, "host.only.action").is_ok(),
            "the host declares it: the pin's silence is not a refusal"
        );
        assert!(
            require_declared_at(&dir, "session.serach").is_err(),
            "neither side knows it"
        );
        assert!(
            require_declared_at(std::path::Path::new("."), "host.only.action").is_err(),
            "no cache: the pin decides"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
