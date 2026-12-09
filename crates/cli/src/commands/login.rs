//! `login`: sign this client in - wherever the host answers.
//!
//! Registration (`connect`) says where a *remote* host is; this says who.
//! The connection follows the same discovery every other command uses:
//! a registered remote host when there is one, this machine's own pipe
//! otherwise - so a local daemon never needs a registration just to be
//! signed in. The password is prompted, never an argument (argv is
//! visible in the process list and lands in shell history). With no
//! username argument the stored account is asked for, so the common
//! case after an expiry is one word: `login`.

use std::path::Path;

use openbutler_protocol::AccountFile;
use openbutler_protocol::auth::LoginSuccess;

use crate::client::Client;
use crate::commands::connect::{SecretPrompt, TTY_REFUSAL, TerminalPrompt, stamp};
use crate::remote::{self, StoredSession};
use crate::{CliError, ui};

/// Runs `login`: dial the host (registered remote or the local pipe),
/// authenticate, store the session and the account, and print one line
/// about it.
pub async fn run(
    data_dir: &Path,
    username: Option<String>,
    password_stdin: bool,
) -> Result<String, CliError> {
    let stdin = std::io::stdin();
    let mut source = stdin.lock();
    run_with_source(
        data_dir,
        username,
        password_stdin,
        &mut source,
        &mut TerminalPrompt,
    )
    .await
}

/// [`run`] with the piped-password source and the prompt handed in, so a
/// test drives both password paths without the process stdin (the product
/// passes the real stdin; `connect` follows the same split).
pub async fn run_with_source(
    data_dir: &Path,
    username: Option<String>,
    password_stdin: bool,
    source: &mut dyn std::io::BufRead,
    prompt: &mut dyn SecretPrompt,
) -> Result<String, CliError> {
    let Some(username) = username.or_else(|| {
        remote::load_account(data_dir)
            .ok()
            .flatten()
            .map(|account| account.username)
    }) else {
        return Err(CliError::Answer(
            "login needs the account username: openbutler login <username>".to_owned(),
        ));
    };
    if !prompt.is_interactive() && !password_stdin {
        return Err(CliError::Answer(TTY_REFUSAL.to_owned()));
    }
    let password = if password_stdin {
        crate::commands::user::read_password_line(source)?
    } else {
        prompt.ask("Password: ")?
    };

    // The same doors as `info`: the registered host when there is
    // one, this machine's own pipe otherwise - but login never
    // pre-authenticates, it is what establishes the session, so the
    // registered route dials bare. The device label travels with a
    // registration; a local door answers with the machine's own label.
    let target = remote::load_target(data_dir).map_err(CliError::Backend)?;
    let device = target
        .as_ref()
        .map(|target| target.device.clone())
        .unwrap_or_else(|| "local".to_owned());
    let mut client = match target.as_ref() {
        Some(target) => {
            let address = format!("{}:{}", target.host, target.port);
            Client::dial_remote(&address, data_dir).await?
        }
        None => Client::connect_local(data_dir).await?,
    };
    let issued: LoginSuccess = client.login(&username, &password, &device).await?;

    if let Some(target) = target.as_ref() {
        let address = format!("{}:{}", target.host, target.port);
        remote::save_session(
            data_dir,
            &StoredSession {
                session_id: issued.device_id,
                token: issued.token,
                expires_at: issued.expires_at,
            },
        )
        .map_err(CliError::Backend)?;
        remote::save_account(data_dir, &AccountFile::new(&username, stamp()))
            .map_err(CliError::Backend)?;

        // The host's own screen proves the sign-in (composed by the
        // host, rendered here), plus one line about this client's own file.
        let request = super::status_request("status-after-login");
        let result = super::call_request(&mut client, request).await?;
        let lines = result
            .get("lines")
            .cloned()
            .map(serde_json::from_value::<Vec<openbutler_protocol::ScreenLine>>)
            .transpose()
            .map_err(|source| CliError::Decode {
                action: "status",
                source,
            })?
            .unwrap_or_default();
        let mut text = ui::screen(&lines);
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&ui::info(&format!(
            "This client now holds a session for {address} as {username} (undo: openbutler logout)."
        )));
        return Ok(text);
    }

    // Local door: the session is this machine's own, but it is still
    // a session - stored so the next command presents it (TTL and
    // all), the same loop a remote sign-in has.
    remote::save_session(
        data_dir,
        &StoredSession {
            session_id: issued.device_id,
            token: issued.token,
            expires_at: issued.expires_at,
        },
    )
    .map_err(CliError::Backend)?;
    remote::save_account(data_dir, &AccountFile::new(&username, stamp()))
        .map_err(CliError::Backend)?;

    // The host's own screen proves the sign-in (composed by the
    // host, rendered here), plus one line about this client's own file.
    let request = super::status_request("status-after-login");
    let result = super::call_request(&mut client, request).await?;
    let lines = result
        .get("lines")
        .cloned()
        .map(serde_json::from_value::<Vec<openbutler_protocol::ScreenLine>>)
        .transpose()
        .map_err(|source| CliError::Decode {
            action: "status",
            source,
        })?
        .unwrap_or_default();
    let mut text = ui::screen(&lines);
    if !text.is_empty() {
        text.push('\n');
    }
    text.push_str(&ui::info(&format!(
        "Signed in on this machine as {username} (undo: openbutler logout)."
    )));
    Ok(text)
}
