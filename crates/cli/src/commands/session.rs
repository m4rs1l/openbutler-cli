//! The connection gate: where a verb goes, and which session it
//! opens there.
//!
//! One place decides from the protocol's exposure table: a remote
//! action dials the registered backend, a local action belongs to
//! this machine, a registered host that is down is reported (never
//! covered for by starting anything), and with nothing registered
//! the host-shaped verbs bring this machine's host up through the
//! [`EnsureDaemon`] port the composition root wires to the daemon
//! lifecycle. Opening the session itself (the stored credential, or
//! a transparent re-sign-in when a terminal is attached) lives here
//! too, so `rpc::ask` and every verb share one door.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use openbutler_client::remote::{self, REGISTERED_SIGNED_OUT};
use openbutler_client::{Client, ClientError, format_address};
use openbutler_protocol::auth::LoginSuccess;
use openbutler_protocol::{Exposure, SESSION_REFUSED};

use crate::CliError;
use crate::commands::prompt::{SecretPrompt, TerminalPrompt, stamp};

/// Bringing this machine's host up, for the verbs that may start it.
/// The composition root wires the daemon lifecycle implementation;
/// tests pass [`NoopEnsure`].
pub trait EnsureDaemon {
    fn ensure<'a>(
        &'a self,
        data_dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<(), CliError>> + Send + 'a>>;
}

/// Never starts anything: the reconnect after it reports the host's
/// own unreachable error. For tests and any caller that must not spawn.
pub struct NoopEnsure;

impl EnsureDaemon for NoopEnsure {
    fn ensure<'a>(
        &'a self,
        _data_dir: &'a Path,
    ) -> Pin<Box<dyn Future<Output = Result<(), CliError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

/// Whether this data directory points at a registered backend.
fn registered(data_dir: &Path) -> bool {
    openbutler_client::remote::load_target(data_dir).is_ok_and(|target| target.is_some())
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
pub async fn connect_for(
    data_dir: &Path,
    action: &str,
    ensure: &dyn EnsureDaemon,
) -> Result<Client, CliError> {
    connect_for_sub(data_dir, action, None, ensure).await
}

/// The connection one *subcommand* asks for: the catalog's per-command
/// exposure decides when the action declares one (`mcp add` is local
/// while `mcp list` is remote), the action's own exposure otherwise -
/// one rule either way, read from the protocol, never re-invented here.
pub async fn connect_for_sub(
    data_dir: &Path,
    action: &str,
    command: Option<&str>,
    ensure: &dyn EnsureDaemon,
) -> Result<Client, CliError> {
    let entry = openbutler_protocol::find(action)
        .ok_or_else(|| CliError::Answer(format!("Unknown action: {action}.")))?;
    let exposure = match (command, entry.commands) {
        (Some(name), Some(steps)) => steps
            .iter()
            .find(|step| step.name == name)
            .map(|step| step.exposure)
            .unwrap_or(entry.exposure),
        _ => entry.exposure,
    };
    // A local verb never dials away to be refused somewhere else: the
    // registration wins first, whether or not that host answers.
    if exposure == Exposure::Local && registered(data_dir) {
        return Err(registration_refusal());
    }
    match open(data_dir).await {
        Ok(client) => Ok(client),
        Err(CliError::Client(ClientError::Unreachable { endpoint, .. }))
            if registered(data_dir) =>
        {
            Err(CliError::Answer(openbutler_client::unreachable_sentence(
                &endpoint,
            )))
        }
        Err(CliError::Client(ClientError::Unreachable { .. })) => {
            // No registration: bring this machine's host up, exactly as
            // these verbs always did, then reconnect through the same rule.
            ensure.ensure(data_dir).await?;
            open(data_dir).await
        }
        Err(error) => Err(error),
    }
}

/// Whether an error means "this client should sign in again" rather than
/// "something is broken": the session is refused, or there is no session
/// file next to a registration.
pub fn is_reauthable(error: &ClientError) -> bool {
    match error {
        ClientError::Refused(message) => message == SESSION_REFUSED,
        ClientError::Backend(message) => message == REGISTERED_SIGNED_OUT,
        _ => false,
    }
}

/// The connection every remote verb opens: the stored session when there
/// is one, a transparent sign-in when a terminal is attached, otherwise
/// the host's own refusal.
pub async fn open(data_dir: &Path) -> Result<Client, CliError> {
    open_with(data_dir, &mut TerminalPrompt).await
}

/// [`open`] with the prompt handed in, so a test drives the sign-in path
/// without a real terminal (the product passes the terminal prompt).
pub async fn open_with(data_dir: &Path, prompt: &mut dyn SecretPrompt) -> Result<Client, CliError> {
    match Client::connect(data_dir).await {
        Ok(client) => Ok(client),
        Err(error) if is_reauthable(&error) && prompt.is_interactive() => {
            reauth(data_dir, prompt).await
        }
        Err(error) => Err(CliError::Client(error)),
    }
}

/// Stores a fresh sign-in: its session token and the account it
/// named, so the next command presents them. One place, because
/// `login`, `connect` and the transparent re-sign-in all end here.
pub(crate) fn store_issued(
    data_dir: &Path,
    username: &str,
    issued: &LoginSuccess,
) -> Result<(), CliError> {
    remote::save_session(
        data_dir,
        &remote::StoredSession {
            session_id: issued.device_id.clone(),
            token: issued.token.clone(),
            expires_at: issued.expires_at.clone(),
        },
    )
    .map_err(CliError::Backend)?;
    remote::save_account(
        data_dir,
        &openbutler_protocol::AccountFile::new(username, stamp()),
    )
    .map_err(CliError::Backend)
}

/// Signs in with the stored identity: the account names who, the
/// target (or this machine's own pipe, when no remote host is
/// registered) says where, the prompt asks for the password once.
/// The login connection itself is already admitted, so it is the
/// client the caller wanted.
async fn reauth(data_dir: &Path, prompt: &mut dyn SecretPrompt) -> Result<Client, CliError> {
    let account = remote::load_account(data_dir)
        .map_err(CliError::Backend)?
        .ok_or_else(|| {
            CliError::Answer(
                "This client has no stored account. Run: openbutler login <username>.".to_owned(),
            )
        })?;
    let password = prompt.ask(&format!("Password for {}: ", account.username))?;
    let target = remote::load_target(data_dir).map_err(CliError::Backend)?;
    let (device, mut client) = match &target {
        Some(target) => {
            let address = format_address(&target.host, target.port);
            (
                target.device.clone(),
                Client::dial_remote(&address, data_dir).await?,
            )
        }
        // No registered host: this profile lives on the local door —
        // the same pipe `login` itself signs in through. Reaching it
        // needs no registration; demanding one here dead-ended every
        // command after a local session was revoked or expired.
        None => ("local".to_owned(), Client::connect_local(data_dir).await?),
    };
    let issued = client.login(&account.username, &password, &device).await?;
    store_issued(data_dir, &account.username, &issued)?;
    Ok(client)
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
            "settings.set-backup-schedule",
        ] {
            let entry = openbutler_protocol::find(action)
                .unwrap_or_else(|| panic!("{action} must be declared"));
            assert_eq!(
                entry.exposure,
                Exposure::Remote,
                "{action} belongs to the backend"
            );
        }
        let entry = openbutler_protocol::find("daemon.enable").expect("declared");
        assert_eq!(
            entry.exposure,
            Exposure::Local,
            "daemon.enable belongs to this machine"
        );
    }

    /// An undeclared name is refused here, before any dial.
    #[tokio::test]
    async fn an_unknown_action_is_refused_without_a_connection() {
        let error = match connect_for(
            Path::new("/nonexistent-data-dir"),
            "not.an.action",
            &NoopEnsure,
        )
        .await
        {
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
            "test-device".to_owned(),
            "2026-12-04T00:00:00.000Z".to_owned(),
        );
        let session = openbutler_client::remote::StoredSession {
            session_id: "ses-test".to_owned(),
            token: "obt_test_token".to_owned(),
            expires_at: "2099-01-01T00:00:00.000Z".to_owned(),
        };
        openbutler_client::remote::save(&dir, &target, &session).expect("store the backend");

        let error = match connect_for(&dir, "user.add", &NoopEnsure).await {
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
            "test-device".to_owned(),
            "2026-12-04T00:00:00.000Z".to_owned(),
        );
        let session = openbutler_client::remote::StoredSession {
            session_id: "ses-test".to_owned(),
            token: "obt_test_token".to_owned(),
            expires_at: "2099-01-01T00:00:00.000Z".to_owned(),
        };
        openbutler_client::remote::save(&dir, &target, &session).expect("store the backend");

        for action in ["daemon.enable", "sessions.prune"] {
            let error = match connect_for(&dir, action, &NoopEnsure).await {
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
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Records how often the bring-up port fired.
    struct RecordingEnsure(std::cell::Cell<usize>);

    impl EnsureDaemon for RecordingEnsure {
        fn ensure<'a>(
            &'a self,
            _data_dir: &'a Path,
        ) -> Pin<Box<dyn Future<Output = Result<(), CliError>> + Send + 'a>> {
            self.0.set(self.0.get() + 1);
            Box::pin(async { Ok(()) })
        }
    }

    /// With nothing registered and no host answering, the gate brings
    /// this machine's host up exactly once before the reconnect -
    /// the ensure port is the only start path.
    #[tokio::test]
    async fn an_unregistered_down_host_is_brought_up_once() {
        let dir = temp_dir("start");
        let ensure = RecordingEnsure(std::cell::Cell::new(0));
        let error = match connect_for(&dir, "usage.report", &ensure).await {
            Ok(_) => panic!("no host answers in this fixture"),
            Err(error) => error,
        };
        assert_eq!(ensure.0.get(), 1, "the bring-up is attempted exactly once");
        assert!(
            matches!(error, CliError::Client(_)),
            "the reconnect still reports the dead host: {error:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod signin_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// The two sign-in states are reauthable; a broken connection is not -
    /// retrying a password against an unreachable host would be a lie.
    #[test]
    fn only_the_sign_in_states_are_reauthable() {
        assert!(is_reauthable(&ClientError::Refused(
            SESSION_REFUSED.to_owned()
        )));
        assert!(is_reauthable(&ClientError::Backend(
            REGISTERED_SIGNED_OUT.to_owned()
        )));
        assert!(!is_reauthable(&ClientError::Refused(
            "Permission denied.".to_owned()
        )));
        assert!(!is_reauthable(&ClientError::Handshake));
    }
}
