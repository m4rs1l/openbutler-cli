//! `openbutler user` — the host's account surface over the wire.
//!
//! Backend-owned end to end: the host decides every rule (taken usernames,
//! roles, the last admin, session revocation) and composes every sentence;
//! this client asks and prints what came back. The password never travels
//! as an argument: a terminal prompts twice and compares, `--password-stdin`
//! reads one line — collected before any dial, so a refusal costs no
//! connection.

use std::io::BufRead;
use std::path::Path;

use serde_json::{Value, json};

use crate::CliError;
use crate::commands::prompt::{SecretPrompt, TerminalPrompt};
use crate::commands::session::EnsureDaemon;

pub use super::prompt::USER_TTY_REFUSAL as TTY_REFUSAL;
pub use super::prompt::{MISMATCH, NO_STDIN_PASSWORD, collect_password, read_password_line};
use crate::commands::rpc::call_fields;

/// The parsed `openbutler user` arguments, handed over as one value.
pub struct Args {
    /// The sub-operation: every one of them a host action.
    pub action: Action,
    /// Read the password from the first line of stdin instead of prompting.
    pub password_stdin: bool,
}

/// The sub-operations.
pub enum Action {
    /// The account directory (no verifiers): the host's screen by
    /// default, the raw answer with `--json`.
    List { json: bool },
    /// Add an account under a role; the password is collected here.
    Add {
        /// The username to create.
        username: String,
        /// The role to grant.
        role: String,
    },
    /// Remove an account and everything that hangs from it.
    Remove {
        /// The username to remove.
        username: String,
    },
    /// Sign an account off; its sessions are revoked.
    Disable {
        /// The username to disable.
        username: String,
    },
    /// Sign a disabled account back in.
    Enable {
        /// The username to enable.
        username: String,
    },
    /// Change this account's own password (old proof, new stored).
    Passwd,
}

/// Runs one account action through the host.
pub async fn run(
    data_dir: &Path,
    args: Args,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    match args.action {
        Action::Add { username, role } => {
            if args.password_stdin {
                add_from_stdin(
                    data_dir,
                    &username,
                    &role,
                    &mut std::io::stdin().lock(),
                    ensure,
                )
                .await
            } else {
                add(data_dir, &username, &role, &mut TerminalPrompt, ensure).await
            }
        }
        Action::List { json } => {
            // One rule for the whole verb family: every `user.*` action
            // belongs to the backend (the protocol's exposure), so the
            // connection dials the registered host and never starts one.
            let mut client =
                crate::commands::session::connect_for(data_dir, "user.list", ensure).await?;
            let result = call_fields(&mut client, "user.list", vec![]).await?;
            if json {
                to_pretty(
                    &result,
                    "The account directory answer could not be encoded.",
                )
            } else {
                host_lines(&result)
            }
        }
        Action::Passwd => {
            // The host answers first: a dead host costs no prompts. Then
            // the old password proves the caller and the new one is typed
            // twice, before anything leaves this terminal.
            let mut client =
                crate::commands::session::connect_for(data_dir, "user.passwd", ensure).await?;
            let mut prompt = TerminalPrompt;
            if !prompt.is_interactive() {
                return Err(CliError::Answer(
                    "user passwd needs an interactive terminal: the old and new passwords are \
                     prompted, never passed as an argument."
                        .to_owned(),
                ));
            }
            let current = prompt.ask("Current password: ")?;
            let next = collect_password(&mut prompt, "the new password")?;
            let result = call_fields(
                &mut client,
                "user.passwd",
                vec![("current", json!(current)), ("next", json!(next))],
            )
            .await?;
            host_lines(&result)
        }
        Action::Remove { username } => {
            let mut client =
                crate::commands::session::connect_for(data_dir, "user.remove", ensure).await?;
            let result = call_fields(
                &mut client,
                "user.remove",
                vec![("username", json!(username))],
            )
            .await?;
            host_lines(&result)
        }
        Action::Disable { username } => {
            let mut client =
                crate::commands::session::connect_for(data_dir, "user.disable", ensure).await?;
            let result = call_fields(
                &mut client,
                "user.disable",
                vec![("username", json!(username))],
            )
            .await?;
            host_lines(&result)
        }
        Action::Enable { username } => {
            let mut client =
                crate::commands::session::connect_for(data_dir, "user.enable", ensure).await?;
            let result = call_fields(
                &mut client,
                "user.enable",
                vec![("username", json!(username))],
            )
            .await?;
            host_lines(&result)
        }
    }
}

/// Adds an account under a role through a terminal prompt: the host
/// answers first (a dead host costs no prompt at all), then the two
/// prompts agree before the ask is sent.
pub async fn add(
    data_dir: &Path,
    username: &str,
    role: &str,
    prompt: &mut dyn SecretPrompt,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let mut client = crate::commands::session::connect_for(data_dir, "user.add", ensure).await?;
    let password = collect_password(prompt, username)?;
    send_add(&mut client, username, &password, role).await
}

/// Adds an account under a role from the first line of `source`, so a
/// caller without a terminal can provision an account. The host answers
/// first, for the same reason: no password is read for a dead host.
pub async fn add_from_stdin(
    data_dir: &Path,
    username: &str,
    role: &str,
    source: &mut dyn BufRead,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let mut client = crate::commands::session::connect_for(data_dir, "user.add", ensure).await?;
    let password = read_password_line(source)?;
    send_add(&mut client, username, &password, role).await
}

/// One `user.add` ask once the password exists.
async fn send_add(
    client: &mut openbutler_client::Client,
    username: &str,
    password: &str,
    role: &str,
) -> Result<String, CliError> {
    let result = call_fields(
        client,
        "user.add",
        vec![
            ("username", json!(username)),
            ("password", json!(password)),
            ("role", json!(role)),
        ],
    )
    .await?;
    host_lines(&result)
}

/// The host's composed lines, verbatim — the client prints the sentences
/// the daemon wrote and lays nothing out itself.
fn host_lines(result: &Value) -> Result<String, CliError> {
    let lines = result
        .get("lines")
        .and_then(Value::as_array)
        .ok_or_else(|| CliError::Answer("The host's answer carried no lines.".to_owned()))?;
    let mut out = String::new();
    for line in lines {
        out.push_str(line.get("text").and_then(Value::as_str).unwrap_or_default());
        out.push('\n');
    }
    Ok(out)
}

/// The whole answer as JSON, for callers that read data rather than lines.
fn to_pretty(result: &Value, context: &str) -> Result<String, CliError> {
    serde_json::to_string_pretty(result)
        .map_err(|error| CliError::Answer(format!("{context}: {error}")))
}
