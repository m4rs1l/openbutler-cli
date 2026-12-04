//! One place decides where a verb goes.
//!
//! Every command used to answer "can I run this, and where?" with its own
//! `if registered { ... } else { start ... }` - and every copy invented its
//! own truth (one of them started a local host when the registered remote
//! one was merely down). The rule now exists once, and the protocol's own
//! exposure table is what a verb reads: a remote action dials the
//! registered backend, a local action belongs to this machine, and a host
//! that is registered but not answering is reported for what it is - the
//! client never starts anything to cover for it.

use std::path::Path;

use openbutler_client::{Client, ClientError};
use openbutler_protocol::Exposure;

use crate::CliError;

/// Whether this data directory points at a registered backend.
fn registered(data_dir: &Path) -> bool {
    openbutler_client::remote::load(data_dir).is_ok_and(|stored| stored.is_some())
}

/// The registration refusal, owned in one place: a verb that can only run
/// against this machine says where the host actually lives.
pub(crate) fn registration_refusal() -> CliError {
    CliError::Answer(
        "This client has a host registered; that host is started on its own machine. \
         Drop the registration with `openbutler connect --forget` to run a host here."
            .to_owned(),
    )
}

/// The connection one action asks for, decided by the protocol's own
/// exposure for that action.
///
/// - Anything reachable: dial (the client prefers the registered backend
///   and falls back to this machine's own endpoint).
/// - Registered but not answering: one truthful sentence, and nothing is
///   started anywhere - the host lives on its own machine.
/// - Nothing registered: the host-shaped verbs bring up this machine's
///   host first (the behaviour the source always had), while a local-only
///   verb keeps its own on-this-machine refusal.
pub async fn connect_for(data_dir: &Path, action: &str) -> Result<Client, CliError> {
    let entry = openbutler_protocol::find(action)
        .ok_or_else(|| CliError::Answer(format!("Unknown action: {action}.")))?;
    match Client::connect(data_dir).await {
        Ok(client) => Ok(client),
        Err(ClientError::Unreachable { endpoint, .. }) if registered(data_dir) => {
            if entry.exposure == Exposure::Local {
                // The verb belongs to this machine, but this client is
                // signed into a remote host - the registration wins and
                // says where the host is.
                return Err(registration_refusal());
            }
            Err(CliError::Answer(format!(
                "The registered host at {endpoint} is not answering. \
                 Bring it back with `openbutler restart`."
            )))
        }
        Err(ClientError::Unreachable { .. }) => {
            // No registration: bring this machine's host up, exactly as
            // these verbs always did, then reconnect through the same rule.
            crate::commands::daemon::start(data_dir, None, false).await?;
            Client::connect(data_dir).await.map_err(CliError::Client)
        }
        Err(error) => Err(CliError::Client(error)),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// The exposure table is the rule: these verbs must read remote from
    /// the protocol, not from an if-else of their own.
    #[test]
    fn the_protocols_exposure_decides_the_verb() {
        for action in [
            "user.add",
            "user.list",
            "audit.query",
            "logs.query",
            "notifications.list",
            "admin.backup",
        ] {
            let entry = openbutler_protocol::find(action)
                .unwrap_or_else(|| panic!("{action} must be declared"));
            assert_eq!(
                entry.exposure,
                Exposure::Remote,
                "{action} belongs to the backend"
            );
        }
        for action in ["daemon.install", "admin.create"] {
            let entry = openbutler_protocol::find(action).expect("declared");
            assert_eq!(
                entry.exposure,
                Exposure::Local,
                "{action} belongs to this machine"
            );
        }
    }

    /// An undeclared name is refused here, before any dial.
    #[tokio::test]
    async fn an_unknown_action_is_refused_without_a_connection() {
        let error = match connect_for(Path::new("/nonexistent-data-dir"), "not.an.action").await {
            Ok(_) => panic!("an undeclared action must not dial"),
            Err(error) => error,
        };
        assert!(
            matches!(&error, CliError::Answer(message) if message == "Unknown action: not.an.action."),
            "{error:?}"
        );
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ob-target-{}-{}-{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The bug this module exists for: a registered host that does not
    /// answer gets the truthful sentence, and nothing is started to cover
    /// for it - the local spawn path never runs.
    #[tokio::test]
    async fn a_registered_host_that_is_down_is_reported_not_started() {
        let dir = temp_dir("down");
        let target = openbutler_protocol::BackendTarget::new(
            "127.0.0.1".to_owned(),
            1,
            "owner".to_owned(),
            "test-device".to_owned(),
            "2026-12-04T00:00:00.000Z".to_owned(),
        );
        let session = openbutler_client::remote::StoredSession {
            session_id: "ses-test".to_owned(),
            token: "obt_test_token".to_owned(),
            expires_at: "2099-01-01T00:00:00.000Z".to_owned(),
        };
        openbutler_client::remote::save(&dir, &target, &session).expect("store the backend");

        let error = match connect_for(&dir, "user.add").await {
            Ok(_) => panic!("the registered host is down"),
            Err(error) => error,
        };
        match &error {
            CliError::Answer(message) => {
                assert!(
                    message.contains("is not answering"),
                    "the truth about the host: {message}"
                );
                assert!(
                    !message.contains("Drop the registration"),
                    "no local-host story: {message}"
                );
            }
            other => panic!("expected the answering refusal, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A local-only verb keeps its on-this-machine story when this client
    /// is registered elsewhere: the registration wins.
    #[tokio::test]
    async fn a_local_verbs_refusal_stays_on_this_machine() {
        let dir = temp_dir("local");
        let target = openbutler_protocol::BackendTarget::new(
            "127.0.0.1".to_owned(),
            1,
            "owner".to_owned(),
            "test-device".to_owned(),
            "2026-12-04T00:00:00.000Z".to_owned(),
        );
        let session = openbutler_client::remote::StoredSession {
            session_id: "ses-test".to_owned(),
            token: "obt_test_token".to_owned(),
            expires_at: "2099-01-01T00:00:00.000Z".to_owned(),
        };
        openbutler_client::remote::save(&dir, &target, &session).expect("store the backend");

        let error = match connect_for(&dir, "daemon.install").await {
            Ok(_) => panic!("a local verb cannot run against a registered host"),
            Err(error) => error,
        };
        match &error {
            CliError::Answer(message) => assert!(
                message.contains("Drop the registration"),
                "the registration refusal: {message}"
            ),
            other => panic!("expected the registration refusal, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
