//! Password prompting: the sealed prompt seam, the piped-password
//! reader, the saved-at stamp, and the per-verb terminal refusals.
//! Interactive verbs ask through `SecretPrompt`; scripts and tests
//! drive the same seam with their own implementation.

use std::io::{BufRead, IsTerminal};

use crate::CliError;

/// Refusal when there is no terminal to prompt on and no line was piped.
pub const CONNECT_TTY_REFUSAL: &str = "connect needs an interactive terminal: the password is prompted, never passed as an argument. Pipe it with --password-stdin instead.";

/// Refusal when there is no terminal to prompt on and no password was piped.
pub const USER_TTY_REFUSAL: &str = "user add needs an interactive terminal: the password is prompted twice, never passed as an argument. Pipe it with --password-stdin instead.";

/// The two prompts did not agree. Composed here because only the terminal
/// saw the confirmation.
pub const MISMATCH: &str = "The two passwords are not the same.";

/// Nothing arrived on standard input.
pub const NO_STDIN_PASSWORD: &str = "No password arrived on standard input.";

/// The refusal when stdin is not a terminal (the source's guard).
pub const SETUP_TTY_REFUSAL: &str = "setup needs an interactive terminal. Run it from a real terminal, or edit settings.yaml directly.";

/// Where the password comes from, and whether a terminal is there at all.
/// Production passes [`TerminalPrompt`]; tests pass a scripted one, so the
/// guard and the prompts stay exercised without a real tty.
pub trait SecretPrompt: Send {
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

/// The two prompts on a terminal, compared before they leave it. Split out
/// so a test drives it through the trait.
pub fn collect_password(prompt: &mut dyn SecretPrompt, username: &str) -> Result<String, CliError> {
    if !prompt.is_interactive() {
        return Err(CliError::Answer(USER_TTY_REFUSAL.to_owned()));
    }
    let password = prompt.ask(&format!("Password for {username}: "))?;
    let repeated = prompt.ask(&format!("Repeat the password for {username}: "))?;
    if password != repeated {
        return Err(CliError::Answer(MISMATCH.to_owned()));
    }
    Ok(password)
}

/// The first line of `source`, so a caller without a terminal can
/// provision an account. Only the line ending is trimmed: a password may
/// contain spaces.
pub fn read_password_line(source: &mut dyn BufRead) -> Result<String, CliError> {
    let mut line = String::new();
    source
        .read_line(&mut line)
        .map_err(|error| CliError::Answer(format!("Reading the password failed: {error}")))?;
    let password = line.trim_end_matches(['\r', '\n']);
    if password.is_empty() {
        return Err(CliError::Answer(NO_STDIN_PASSWORD.to_owned()));
    }
    Ok(password.to_owned())
}

/// The client's own stamp for `savedAt` (informational, never trusted by the
/// host).
pub(crate) fn stamp() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}
