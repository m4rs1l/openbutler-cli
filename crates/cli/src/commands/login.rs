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

use crate::CliError;
use crate::client::Client;
use crate::commands::prompt::CONNECT_TTY_REFUSAL as TTY_REFUSAL;
use crate::commands::prompt::{SecretPrompt, TerminalPrompt, read_password_line, stamp};
use crate::remote::{self, StoredSession};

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
/// passes the real stdin; `connect` follows the same split). On a
/// successful sign-in the executor ensure appends its own sentence:
/// starting the serve is best-effort and never fails the login.
pub async fn run_with_source(
    data_dir: &Path,
    username: Option<String>,
    password_stdin: bool,
    source: &mut dyn std::io::BufRead,
    prompt: &mut dyn SecretPrompt,
) -> Result<String, CliError> {
    let line = run_signed_in(data_dir, username, password_stdin, source, prompt).await?;
    Ok(format!(
        "{line}\n{}",
        ensure_executor_started(data_dir).await
    ))
}

/// Best-effort executor start after sign-in, as one reported sentence:
/// a missing binary or a down door is stated, never fatal. An
/// already-running serve is a success sentence, not a failure.
pub(crate) async fn ensure_executor_started(data_dir: &Path) -> String {
    ensure_executor_started_with(data_dir, None).await
}

async fn ensure_executor_started_with(data_dir: &Path, exe: Option<&Path>) -> String {
    match super::executor::start_with(data_dir, exe).await {
        Ok(sentence) => sentence,
        Err(error) => {
            let text = error.to_string();
            if text.contains("Background executor running") {
                text
            } else {
                format!("Executor not started: {text}")
            }
        }
    }
}

async fn run_signed_in(
    data_dir: &Path,
    username: Option<String>,
    password_stdin: bool,
    source: &mut dyn std::io::BufRead,
    prompt: &mut dyn SecretPrompt,
) -> Result<String, CliError> {
    // A stored credential refuses the repeat sign-in only while it is
    // ALIVE. When the host refuses it (revoked, expired, signed out
    // elsewhere, or killed by a password change), the dead copy is
    // dropped on the spot and this login proceeds to replace it —
    // stranding the client behind a sign-out dance was the old
    // behaviour. A host that cannot be reached proves nothing either
    // way: the login attempt below dials anyway and surfaces that
    // error itself.
    if let Ok(Some(session)) = remote::load_session(data_dir) {
        match verify_stored_session(data_dir, &session.token).await {
            Ok(true) => {
                return Err(CliError::Answer(
                    "Already signed in on that device; sign out first (openbutler logout)."
                        .to_owned(),
                ));
            }
            Ok(false) => {
                let _ = remote::clear_session(data_dir);
            }
            Err(_) => {}
        }
    }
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
        read_password_line(source)?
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
            let address = crate::client::format_address(&target.host, target.port);
            Client::dial_remote(&address, data_dir).await?
        }
        None => Client::connect_local(data_dir).await?,
    };
    let issued: LoginSuccess = client.login(&username, &password, &device).await?;

    if target.is_some() {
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

        // The host's own identity line: this connection just became the
        // account, so whoami states it - composed by the host, printed
        // here, never recomposed.
        return super::whoami_line(&mut client).await;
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

    // The host's own identity line: this connection just became the
    // account, so whoami states it - composed by the host, printed
    // here, never recomposed.
    super::whoami_line(&mut client).await
}

/// Whether a stored credential still authenticates on the door this
/// login would use (the registered remote host, else the local pipe).
/// `Ok(false)` is the daemon's own session refusal — the one sentence
/// a dead credential earns; any other failure is `Err` (unverifiable
/// here, and the login attempt below surfaces it itself).
async fn verify_stored_session(data_dir: &Path, token: &str) -> Result<bool, CliError> {
    let target = remote::load_target(data_dir).map_err(CliError::Backend)?;
    let mut client = match &target {
        Some(target) => {
            let address = crate::client::format_address(&target.host, target.port);
            Client::dial_remote(&address, data_dir).await?
        }
        None => Client::connect_local(data_dir).await?,
    };
    match client.authenticate(token).await {
        Ok(()) => Ok(true),
        Err(crate::client::ClientError::Refused(message))
            if message == openbutler_protocol::SESSION_REFUSED =>
        {
            Ok(false)
        }
        Err(error) => Err(CliError::Client(error)),
    }
}
