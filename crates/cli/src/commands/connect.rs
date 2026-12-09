//! `connect`: register a host with this client, and forget it again.
//!
//! Registration and sign-in are two acts. `connect <host:port>` says where
//! this client points: the host must answer (the WebSocket upgrade is the
//! proof) and the target is stored - no credential is involved. With a
//! username it also signs in immediately, the one-shot first-run flow.
//! `login` owns the sign-in on its own; `logout` ends the session.
//!
//! The password is never an argument - argv is visible in the process list
//! and lands in shell history. It is prompted on the terminal, masked,
//! exactly like `keys add` prompts for API keys. Production passes
//! [`TerminalPrompt`]; tests pass a scripted one.
//!
//! What the client stores is its own: the target and the account (no
//! secret) and the session (private). The sentences this command composes
//! are about those files, never about the host: everything else printed
//! here is the host's own screen.

use std::io::IsTerminal;
use std::path::Path;

use openbutler_client::ClientError;
use openbutler_protocol::auth::LoginSuccess;
use openbutler_protocol::{AccountFile, BackendTarget, ScreenLine};

use crate::client::{Client, parse_address};
use crate::remote::{self, StoredSession};
use crate::{CliError, ui};

/// Refusal when there is no terminal to prompt on and no line was piped.
pub const TTY_REFUSAL: &str = "connect needs an interactive terminal: the password is prompted, never passed as an argument. Pipe it with --password-stdin instead.";

/// Where the password comes from, and whether a terminal is there at all.
/// Production passes [`TerminalPrompt`]; tests pass a scripted one, so the
/// guard and the prompts stay exercised without a real tty.
pub trait SecretPrompt {
    /// Whether a human terminal is attached (the guard runs before any dial).
    fn is_interactive(&self) -> bool;
    /// Asks for one secret, masking what is typed.
    fn ask(&mut self, label: &str) -> Result<String, CliError>;
}

/// The real terminal: masked, no echo.
pub struct TerminalPrompt;

impl SecretPrompt for TerminalPrompt {
    fn is_interactive(&self) -> bool {
        std::io::stdin().is_terminal()
    }

    fn ask(&mut self, label: &str) -> Result<String, CliError> {
        rpassword::prompt_password(label)
            .map_err(|error| CliError::Answer(format!("cannot read the password: {error}")))
    }
}

/// Runs `connect`: register the host, optionally sign in, and print the
/// host's own status screen - plus one line about the files this client
/// just wrote.
pub async fn run(
    data_dir: &Path,
    target: Option<String>,
    username: Option<String>,
    forget: bool,
    password_stdin: bool,
    prompt: &mut dyn SecretPrompt,
) -> Result<String, CliError> {
    let stdin = std::io::stdin();
    let mut source = stdin.lock();
    run_with_source(
        data_dir,
        target,
        username,
        forget,
        password_stdin,
        &mut source,
        prompt,
    )
    .await
}

/// [`run`] with the piped-password source handed in, so a test drives both
/// password paths without the process stdin (the product passes the real
/// stdin; `user add` follows the same split).
pub async fn run_with_source(
    data_dir: &Path,
    target: Option<String>,
    username: Option<String>,
    forget: bool,
    password_stdin: bool,
    source: &mut dyn std::io::BufRead,
    prompt: &mut dyn SecretPrompt,
) -> Result<String, CliError> {
    if forget {
        let removed = remote::clear(data_dir).map_err(CliError::Backend)?;
        let text = if removed {
            "This client no longer has a stored backend, account or session; commands use the local daemon."
        } else {
            "This client had no stored backend."
        };
        return Ok(ui::info(text));
    }

    let Some(target) = target else {
        return Err(CliError::Answer(format!(
            "connect points this client at a host on another machine: openbutler connect <host>:<port> <username> (e.g. 100.64.0.5:{}). On this machine no connect is needed: local commands reach the daemon over its pipe.",
            openbutler_protocol::DEFAULT_LISTEN_PORT
        )));
    };
    let (host, port) = parse_address(&target)?;
    let address = format!("{host}:{port}");
    let device = device_label();

    // The password guard runs before anything is written or dialed: a
    // sign-in that cannot be prompted must not half-register either.
    if username.is_some() && !prompt.is_interactive() && !password_stdin {
        return Err(CliError::Answer(TTY_REFUSAL.to_owned()));
    }

    // Registration: the upgrade is the liveness proof - a host that does
    // not answer never gets written down. The stored session survives an
    // unchanged address and is dropped when the target moves (that token
    // belongs to the old host).
    let previous = remote::load_target(data_dir).map_err(CliError::Backend)?;
    let connection = match Client::dial_remote(&address, data_dir).await {
        Ok(connection) => connection,
        // Nothing is registered yet at this point, so the connection
        // rule's "registered host" sentence would be a lie: say what the
        // address did instead.
        Err(ClientError::Unreachable { endpoint, .. }) => {
            return Err(CliError::Answer(format!(
                "The host at {endpoint} did not answer. Check the address and that the host \
                 is running, then try again."
            )));
        }
        Err(error) => return Err(CliError::Client(error)),
    };
    drop(connection);
    let saved = BackendTarget::new(host, port, device.clone(), stamp());
    let moved = previous
        .as_ref()
        .is_some_and(|old| old.host != saved.host || old.port != saved.port);
    remote::save_target(data_dir, &saved).map_err(CliError::Backend)?;
    if moved {
        remote::clear_session(data_dir).map_err(CliError::Backend)?;
    }

    let Some(username) = username else {
        // Registration only: one line about this client's files, and the
        // way in when there is no session to use.
        let signed_in = remote::load_session(data_dir)
            .map_err(CliError::Backend)?
            .is_some();
        let mut text = ui::info(&format!("This client now points at {address}."));
        if !signed_in {
            text.push('\n');
            text.push_str(&ui::info(
                "No session is stored; sign in with: openbutler login <username>",
            ));
        }
        return Ok(text);
    };

    // The one-shot first run: registration plus sign-in in one command.
    let password = if password_stdin {
        crate::commands::user::read_password_line(source)?
    } else {
        prompt.ask("Password: ")?
    };

    let mut client = Client::dial_remote(&address, data_dir).await?;
    let issued: LoginSuccess = client.login(&username, &password, &device).await?;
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

    // The host's own screen proves the connection with nothing composed here.
    let request = super::status_request("status-after-connect");
    let result = super::call_request(&mut client, request).await?;
    let lines = result
        .get("lines")
        .cloned()
        .map(serde_json::from_value::<Vec<ScreenLine>>)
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
        "This client now holds a session for {address} as {username} (undo: openbutler connect --forget)."
    )));
    Ok(text)
}

/// The client's own name for itself, sent as the `device` label. It is a
/// display name for `device list`, never a credential.
pub(crate) fn device_label() -> String {
    for name in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(value) = std::env::var(name) {
            let trimmed = value.trim();
            if !trimmed.is_empty() && trimmed.chars().count() <= 64 {
                return trimmed.to_owned();
            }
        }
    }
    "unknown".to_owned()
}

/// The client's own stamp for `savedAt` (informational, never trusted by the
/// host).
pub(crate) fn stamp() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}
