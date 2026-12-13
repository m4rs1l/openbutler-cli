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

use crate::{CliError, ui};
use openbutler_client::Client;
use openbutler_client::remote::{self, REGISTERED_SIGNED_OUT};

/// Runs `logout` against the registered backend.
///
/// `forget` extends the sign-out from "drop the credential" to a full
/// forget: the registration and the stored account go too, so the next
/// command starts from no host at all. The server-side revocation is
/// unchanged either way - only this machine's files differ.
pub async fn run(data_dir: &Path, forget: bool) -> Result<String, CliError> {
    let target = remote::load_target(data_dir).map_err(CliError::Backend)?;
    let Some(session) = remote::load_session(data_dir).map_err(CliError::Backend)? else {
        return Ok(ui::info(
            "This client has no session; nothing to sign out of.",
        ));
    };

    // The door: the registered host when there is one, this machine's
    // own pipe otherwise - a local sign-in revokes over the pipe it
    // was issued on, the same exchange either way.
    let mut client = match target.as_ref() {
        Some(target) => {
            let address = openbutler_client::format_address(&target.host, target.port);
            match Client::dial_remote(&address, data_dir).await {
                Ok(client) => client,
                Err(error) => return unreachable_note(data_dir, forget, &CliError::Client(error)),
            }
        }
        None => match Client::connect_local(data_dir).await {
            Ok(client) => client,
            Err(error) => return unreachable_note(data_dir, forget, &CliError::Client(error)),
        },
    };
    if let Err(error) = client.authenticate(&session.token).await {
        let already_gone = matches!(&error, ClientError::Refused(message)
            if message == openbutler_protocol::SESSION_REFUSED)
            || matches!(&error, ClientError::Backend(message)
                if message == REGISTERED_SIGNED_OUT);
        if already_gone {
            // Dead on the host already: clearing locally is the whole job.
            drop_local(data_dir, forget)?;
            return Ok(ui::info(
                "The session was already gone; this client has no local copy.",
            ));
        }
        return unreachable_note(data_dir, forget, &CliError::Client(error));
    }

    let request = openbutler_protocol::DaemonRequest::new("logout", "auth.logout");
    match super::call_request(&mut client, request).await {
        Ok(result) => {
            drop_local(data_dir, forget)?;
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
            text.push_str(&ui::info(match (target.is_some(), forget) {
                (true, false) => {
                    "This client keeps the registration; sign in again with: openbutler login."
                }
                (true, true) => {
                    "This client dropped its registration and account; connect again to use a host."
                }
                (false, _) => "Sign in again with: openbutler login.",
            }));
            Ok(text)
        }
        // The host went away mid-exchange, or refused the sign-in it was
        // built on: report the local removal and what this client saw -
        // never a claim about the host's side.
        Err(error @ CliError::Client(ClientError::Unreachable { .. }))
        | Err(error @ CliError::Client(ClientError::Io(_)))
        | Err(error @ CliError::Client(ClientError::Frame(_))) => {
            unreachable_note(data_dir, forget, &error)
        }
        Err(CliError::Client(ClientError::Refused(message)))
            if message == openbutler_protocol::SESSION_REFUSED =>
        {
            drop_local(data_dir, forget)?;
            Ok(ui::info(
                "The session was already gone; this client has no local copy.",
            ))
        }
        // Anything else: report it and keep the session - nothing pretends
        // a sign-out that did not happen.
        Err(error) => Err(error),
    }
}

/// What a sign-out removes from this machine: always the credential, and
/// under `--forget` the registration and account as well.
fn drop_local(data_dir: &Path, forget: bool) -> Result<(), CliError> {
    remote::clear_session(data_dir).map_err(CliError::Backend)?;
    if forget {
        remote::clear(data_dir).map_err(CliError::Backend)?;
    }
    Ok(())
}

/// The local half of a sign-out that could not reach the host: drop the
/// credential and state only what this client knows - the removal and the
/// endpoint that did not answer.
fn unreachable_note(data_dir: &Path, forget: bool, error: &CliError) -> Result<String, CliError> {
    drop_local(data_dir, forget)?;
    let what = match error {
        CliError::Client(ClientError::Unreachable { endpoint, .. }) => endpoint.clone(),
        other => other.to_string(),
    };
    Ok(ui::info(&format!(
        "This client has no local session copy; {what} did not answer."
    )))
}
