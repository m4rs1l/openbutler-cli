//! `logout`: end this client's session with the host.
//!
//! The answer is the host's: the sign-out arm composes the sentence and
//! states whether the session was revoked, and this command renders that
//! verbatim. The only facts the client adds are its own files - the
//! credential is gone from this machine. When the host cannot be reached
//! nothing is claimed about it: the local removal and the unreachable
//! endpoint are both things this client knows.

use std::path::Path;

use openbutler_client::ClientError;
use openbutler_protocol::ScreenLine;

use crate::client::Client;
use crate::remote::{self, REGISTERED_SIGNED_OUT};
use crate::{CliError, ui};

/// Runs `logout` against the registered backend.
pub async fn run(data_dir: &Path) -> Result<String, CliError> {
    let Some(target) = remote::load_target(data_dir).map_err(CliError::Backend)? else {
        return Err(CliError::Answer(
            "This client has no host. Nothing to sign out of.".to_owned(),
        ));
    };
    let Some(session) = remote::load_session(data_dir).map_err(CliError::Backend)? else {
        return Ok(ui::info(
            "This client has no session; nothing to sign out of.",
        ));
    };
    let address = format!("{}:{}", target.host, target.port);

    let mut client = match Client::dial_remote(&address, data_dir).await {
        Ok(client) => client,
        Err(error) => return unreachable_note(data_dir, &CliError::Client(error)),
    };
    if let Err(error) = client.authenticate(&session.token).await {
        let already_gone = matches!(&error, ClientError::Refused(message)
            if message == openbutler_protocol::SESSION_REFUSED)
            || matches!(&error, ClientError::Backend(message)
                if message == REGISTERED_SIGNED_OUT);
        if already_gone {
            // Dead on the host already: clearing locally is the whole job.
            remote::clear_session(data_dir).map_err(CliError::Backend)?;
            return Ok(ui::info(
                "The session was already gone; this client has no local copy.",
            ));
        }
        return unreachable_note(data_dir, &CliError::Client(error));
    }

    let request = openbutler_protocol::DaemonRequest::new("logout", "auth.logout");
    match super::call_request(&mut client, request).await {
        Ok(result) => {
            remote::clear_session(data_dir).map_err(CliError::Backend)?;
            // The host's own answer: its sentence, its verdict on the
            // revocation - rendered, never recomposed here.
            let lines = result
                .get("lines")
                .cloned()
                .map(serde_json::from_value::<Vec<ScreenLine>>)
                .transpose()
                .map_err(|source| CliError::Decode {
                    action: "auth.logout",
                    source,
                })?
                .unwrap_or_default();
            let mut text = ui::screen(&lines);
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&ui::info(
                "This client keeps the registration; sign in again with: openbutler login.",
            ));
            Ok(text)
        }
        // The host went away mid-exchange, or refused the sign-in it was
        // built on: report the local removal and what this client saw -
        // never a claim about the host's side.
        Err(error @ CliError::Client(ClientError::Unreachable { .. }))
        | Err(error @ CliError::Client(ClientError::Io(_)))
        | Err(error @ CliError::Client(ClientError::Frame(_))) => {
            unreachable_note(data_dir, &error)
        }
        Err(CliError::Client(ClientError::Refused(message)))
            if message == openbutler_protocol::SESSION_REFUSED =>
        {
            remote::clear_session(data_dir).map_err(CliError::Backend)?;
            Ok(ui::info(
                "The session was already gone; this client has no local copy.",
            ))
        }
        // Anything else: report it and keep the session - nothing pretends
        // a sign-out that did not happen.
        Err(error) => Err(error),
    }
}

/// The local half of a sign-out that could not reach the host: drop the
/// credential and state only what this client knows - the removal and the
/// endpoint that did not answer.
fn unreachable_note(data_dir: &Path, error: &CliError) -> Result<String, CliError> {
    remote::clear_session(data_dir).map_err(CliError::Backend)?;
    let what = match error {
        CliError::Client(ClientError::Unreachable { endpoint, .. }) => endpoint.clone(),
        other => other.to_string(),
    };
    Ok(ui::info(&format!(
        "This client has no local session copy; {what} did not answer."
    )))
}
