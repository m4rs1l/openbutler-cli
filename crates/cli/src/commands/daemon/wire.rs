//! The wire helpers every daemon-adjacent command shares: one
//! request with fields, the catalog gate, and status decoding.

use std::path::Path;

use crate::CliError;
use crate::commands::call_request;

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
