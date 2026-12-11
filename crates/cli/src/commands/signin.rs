//! Opening a session: dial the registered backend and make sure this
//! client holds a usable one.
//!
//! Two states need more than a dial: the credential is gone (a sign-out
//! removed it) or the host refused it (it expired or was revoked). Neither
//! means "go local" - the registration is the owner's stated intent - so
//! both end in one place: with a terminal attached, ask for the password
//! once, sign in with the stored identity, and hand back a live client;
//! without a terminal, the host's own sentence tells the operator to run
//! `openbutler login`.

use std::path::Path;

use openbutler_client::remote::{self, REGISTERED_SIGNED_OUT};
use openbutler_client::{Client, ClientError, format_address};
use openbutler_protocol::SESSION_REFUSED;

use crate::CliError;
use crate::commands::connect::SecretPrompt;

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
    open_with(data_dir, &mut crate::commands::connect::TerminalPrompt).await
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
    remote::save_session(
        data_dir,
        &remote::StoredSession {
            session_id: issued.device_id,
            token: issued.token,
            expires_at: issued.expires_at,
        },
    )
    .map_err(CliError::Backend)?;
    remote::save_account(
        data_dir,
        &openbutler_protocol::AccountFile::new(
            &account.username,
            crate::commands::connect::stamp(),
        ),
    )
    .map_err(CliError::Backend)?;
    Ok(client)
}

#[cfg(test)]
mod tests {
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
