//! `openbutler mcp [list|add|remove]` — per-account MCP server
//! management, one-shot.
//!
//! The daemon owns every definition (per-account files, the schema
//! parser's validation, the screen lines); this module only collects
//! flag values into the wire shapes and prints what came back. There
//! is no interactive mode: `add`/`remove` are trusted-local writes
//! (the catalog's Local exposure refuses a registered backend before
//! anything is sent), `list` reads the caller's own set by default.

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::CliError;
use crate::commands::rpc::call_fields;
use crate::commands::session::EnsureDaemon;
use crate::ui;
use openbutler_client::Client;

/// One `mcp` invocation, shared with the clap tree.
pub enum McpRequest {
    /// List one account's servers (the caller's own when unnamed).
    List {
        /// Account username, or the caller's own account when absent.
        account: Option<String>,
    },
    /// Add one server definition for an account.
    Add(AddArgs),
    /// Remove one server definition from an account.
    Remove {
        /// Account username, or the caller's own account when absent.
        account: Option<String>,
        /// The server id `list` printed.
        id: String,
    },
}

/// The `add` flags, collected whole before the host sees them, so a
/// half-configured server can never be saved. Exactly one transport
/// family is set (clap enforces the shape; `server_body` refuses a
/// programmatic miss in its own sentence).
pub struct AddArgs {
    /// Target account username (the caller's own when absent).
    pub account: Option<String>,
    /// Server id (letters, digits, underscores, dashes).
    pub id: String,
    /// Stdio transport: executable command.
    pub command: Option<String>,
    /// Arguments for the command.
    pub args: Vec<String>,
    /// Env references as `NAME=VAR` pairs (values never travel).
    pub env: Vec<String>,
    /// Working directory for a stdio server.
    pub cwd: Option<String>,
    /// HTTP-family transport: endpoint URL.
    pub url: Option<String>,
    /// HTTP-family transport kind (`http` when absent).
    pub transport: Option<String>,
    /// Header references as `NAME=VAR` pairs (values never travel).
    pub headers: Vec<String>,
}

/// Runs one-shot: every verb is one daemon round trip answered with
/// the host's own lines.
pub async fn run(
    data_dir: &Path,
    request: McpRequest,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    match request {
        McpRequest::List { account } => {
            let mut fields: Vec<(&str, Value)> = vec![("command", json!("list"))];
            push_account(&mut fields, &account);
            call(data_dir, "list", fields, ensure).await
        }
        McpRequest::Add(args) => {
            let server = server_body(&args)?;
            let mut fields: Vec<(&str, Value)> = vec![
                ("command", json!("add")),
                ("serverId", json!(args.id)),
                ("server", server),
            ];
            push_account(&mut fields, &args.account);
            call(data_dir, "add", fields, ensure).await
        }
        McpRequest::Remove { account, id } => {
            let mut fields: Vec<(&str, Value)> =
                vec![("command", json!("remove")), ("serverId", json!(id))];
            push_account(&mut fields, &account);
            call(data_dir, "remove", fields, ensure).await
        }
    }
}

/// The account field rides only when named: absent means the
/// caller's own account, which the daemon resolves.
fn push_account(fields: &mut Vec<(&str, Value)>, account: &Option<String>) {
    if let Some(account) = account {
        fields.push(("account", json!(account)));
    }
}

/// One `mcp.manage` round trip, answered with the host's lines.
async fn call(
    data_dir: &Path,
    command: &str,
    fields: Vec<(&str, Value)>,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let mut client = target_connect(data_dir, command, ensure).await?;
    let result = call_fields(&mut client, "mcp.manage", fields).await?;
    let lines = crate::commands::rpc::screen_lines("mcp manage", &result)?;
    Ok(ui::screen(&lines))
}

/// The connection `mcp.manage` asks for, decided by the subcommand's
/// own exposure in the protocol catalog — one rule, read from the
/// contract (a registered backend refuses the local writes before
/// any dial).
async fn target_connect(
    data_dir: &Path,
    command: &str,
    ensure: &dyn EnsureDaemon,
) -> Result<Client, CliError> {
    crate::commands::session::connect_for_sub(data_dir, "mcp.manage", Some(command), ensure).await
}

/// The wire body for one `add`: the stdio shape when a command is
/// named, the HTTP-family shape when a URL is. Collecting refs is
/// parsing, not a decision: the host still validates every field's
/// meaning through the schema parser.
fn server_body(args: &AddArgs) -> Result<Value, CliError> {
    if let Some(command) = &args.command {
        let env = references(&args.env, "--env")?;
        return Ok(stdio_server(
            command,
            json!(args.args),
            env,
            args.cwd.as_deref().unwrap_or(""),
        ));
    }
    let Some(url) = &args.url else {
        return Err(CliError::Answer(
            "mcp add needs --command or --url.".to_owned(),
        ));
    };
    let headers = references(&args.headers, "--header")?;
    Ok(http_server(
        args.transport.as_deref().unwrap_or("http"),
        url,
        headers,
    ))
}

/// `NAME=VAR` pairs into the references object the definition
/// carries: names map to host-variable references, never values.
fn references(pairs: &[String], flag: &str) -> Result<Value, CliError> {
    let mut map = Map::new();
    for pair in pairs {
        let Some((name, reference)) = pair.split_once('=') else {
            return Err(CliError::Answer(format!(
                "{flag} expects NAME=VAR, got \"{pair}\"."
            )));
        };
        if name.trim().is_empty() || reference.trim().is_empty() {
            return Err(CliError::Answer(format!(
                "{flag} expects NAME=VAR, got \"{pair}\"."
            )));
        }
        map.insert(name.trim().to_owned(), json!(reference.trim()));
    }
    Ok(Value::Object(map))
}

/// The stdio body: the command trimmed, the args and env references,
/// and `cwd` only when one was given (absent, not `""`).
fn stdio_server(command: &str, args: Value, env: Value, cwd: &str) -> Value {
    let mut server = json!({
        "transport": "stdio",
        "command": command.trim(),
        "args": args,
        "env": env,
    });
    if !cwd.trim().is_empty() {
        server["cwd"] = json!(cwd.trim());
    }
    server
}

/// The HTTP-family body: the named transport kind, exactly as the
/// enum spellings carry it.
fn http_server(transport: &str, url: &str, headers: Value) -> Value {
    json!({
        "transport": transport,
        "url": url.trim(),
        "headers": headers,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn add_args() -> AddArgs {
        AddArgs {
            account: None,
            id: "acme".to_owned(),
            command: None,
            args: Vec::new(),
            env: Vec::new(),
            cwd: None,
            url: None,
            transport: None,
            headers: Vec::new(),
        }
    }

    #[test]
    fn stdio_body_omits_a_blank_cwd() {
        let server = stdio_server("  npx ", json!(["-y"]), json!({"T": "HOST"}), "   ");
        assert_eq!(
            server,
            json!({"transport": "stdio", "command": "npx", "args": ["-y"], "env": {"T": "HOST"}})
        );
        let with_cwd = stdio_server("npx", json!([]), json!({}), " /tmp/work ");
        assert_eq!(with_cwd["cwd"], "/tmp/work");
    }

    #[test]
    fn references_split_pairs_and_refuse_malformed_ones() {
        let parsed = references(
            &["TOKEN=HOST_TOKEN".to_owned(), " A = B ".to_owned()],
            "--env",
        )
        .expect("pairs parse");
        assert_eq!(parsed, json!({"TOKEN": "HOST_TOKEN", "A": "B"}));
        for bad in ["NOEQUALS", "=VAR", "NAME="] {
            let error = references(&[bad.to_owned()], "--env").expect_err("malformed refuses");
            assert!(
                error.to_string().contains("--env expects NAME=VAR"),
                "{error}"
            );
        }
    }

    #[test]
    fn server_body_picks_the_named_transport_family() {
        let mut stdio = add_args();
        stdio.command = Some("npx".to_owned());
        stdio.args = vec!["-y".to_owned()];
        stdio.env = vec!["TOKEN=HOST_TOKEN".to_owned()];
        assert_eq!(
            server_body(&stdio).expect("stdio body"),
            json!({"transport": "stdio", "command": "npx", "args": ["-y"], "env": {"TOKEN": "HOST_TOKEN"}})
        );

        let mut http = add_args();
        http.url = Some(" https://h/mcp ".to_owned());
        http.headers = vec!["Authorization=HOST_AUTH".to_owned()];
        assert_eq!(
            server_body(&http).expect("http body"),
            json!({"transport": "http", "url": "https://h/mcp", "headers": {"Authorization": "HOST_AUTH"}})
        );

        let error = server_body(&add_args()).expect_err("neither family refuses");
        assert!(error.to_string().contains("--command or --url"), "{error}");
    }
}
