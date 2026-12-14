//! `openbutler mcp [list|add|remove|auth]` — per-account MCP server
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
    Add(Box<AddArgs>),
    /// Start (or, with a callback URL, finish) the OAuth flow for
    /// one server of an account.
    Auth {
        /// Account username, or the caller's own account when absent.
        account: Option<String>,
        /// The server id whose definition carries an `oauth` block.
        id: String,
        /// The callback address pasted back after approval.
        callback_url: Option<String>,
    },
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
    /// The definition asks for OAuth 2.1 authorization.
    pub oauth: bool,
    /// OAuth scopes to request (empty means the server's set).
    pub oauth_scopes: Vec<String>,
    /// Pre-registered client id as a host variable name.
    pub oauth_client_id_env: Option<String>,
    /// Pre-registered client secret as a host variable name.
    pub oauth_client_secret_env: Option<String>,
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
        McpRequest::Auth {
            account,
            id,
            callback_url,
        } => auth(data_dir, &account, &id, callback_url, ensure).await,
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

/// `oauth.begin` when no callback rides, `oauth.complete` when
/// one does. Both are daemon-owned flows: begin answers the
/// authorization URL this client only prints (plus the command
/// that finishes it), complete answers the daemon's sentence.
async fn auth(
    data_dir: &Path,
    account: &Option<String>,
    id: &str,
    callback_url: Option<String>,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    let mut fields: Vec<(&str, Value)> = vec![("serverId", json!(id))];
    push_account(&mut fields, account);
    match callback_url {
        None => {
            let result = call_oauth(data_dir, "oauth.begin", fields, ensure).await?;
            let url = result
                .get("authorizationUrl")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
                .ok_or_else(|| {
                    CliError::Answer(
                        "the daemon answered oauth.begin without an authorizationUrl".to_owned(),
                    )
                })?;
            let account_suffix = account
                .as_deref()
                .map(|name| format!(" --account {name}"))
                .unwrap_or_default();
            Ok(format!(
                "Authorize this server in your browser:\n{url}\nThen paste the callback address back:\n  openbutler daemon mcp auth {id} --callback-url <url>{account_suffix}\n"
            ))
        }
        Some(callback_url) => {
            fields.push(("callbackUrl", json!(callback_url)));
            let result = call_oauth(data_dir, "oauth.complete", fields, ensure).await?;
            sentence(&result, "oauth.complete")
        }
    }
}

/// One OAuth round trip on the plain remote exposure (neither
/// action declares subcommands, so no per-subcommand dial rule
/// applies — `connect_for` reads the catalog itself).
async fn call_oauth(
    data_dir: &Path,
    action: &str,
    fields: Vec<(&str, Value)>,
    ensure: &dyn EnsureDaemon,
) -> Result<Value, CliError> {
    let mut client = crate::commands::session::connect_for(data_dir, action, ensure).await?;
    call_fields(&mut client, action, fields).await
}

/// The daemon's composed sentence out of an `oauth.complete`
/// answer, refused plainly when absent (the `providers` rule).
fn sentence(result: &Value, action: &str) -> Result<String, CliError> {
    result
        .get("sentence")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| CliError::Answer(format!("the daemon answered {action} without a sentence")))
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
    let oauth = args.oauth.then(|| oauth_block(args));
    Ok(http_server(
        args.transport.as_deref().unwrap_or("http"),
        url,
        headers,
        oauth,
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
/// enum spellings carry it, plus the `oauth` block when asked.
fn http_server(transport: &str, url: &str, headers: Value, oauth: Option<Value>) -> Value {
    let mut server = json!({
        "transport": transport,
        "url": url.trim(),
        "headers": headers,
    });
    if let Some(oauth) = oauth {
        server["oauth"] = oauth;
    }
    server
}

/// The `oauth` block as the daemon's schema reads it: scope names
/// and client-credential environment references — names only, the
/// same carry-nothing rule as `env`/`headers` above.
fn oauth_block(args: &AddArgs) -> Value {
    let mut block = json!({ "scopes": args.oauth_scopes });
    if let Some(reference) = &args.oauth_client_id_env {
        block["clientIdEnv"] = json!(reference.trim());
    }
    if let Some(reference) = &args.oauth_client_secret_env {
        block["clientSecretEnv"] = json!(reference.trim());
    }
    block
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
            oauth: false,
            oauth_scopes: Vec::new(),
            oauth_client_id_env: None,
            oauth_client_secret_env: None,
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

        let mut oauth_http = add_args();
        oauth_http.url = Some("https://h/mcp".to_owned());
        oauth_http.oauth = true;
        oauth_http.oauth_scopes = vec!["read".to_owned()];
        oauth_http.oauth_client_id_env = Some("GH_ID".to_owned());
        assert_eq!(
            server_body(&oauth_http).expect("oauth http body"),
            json!({
                "transport": "http",
                "url": "https://h/mcp",
                "headers": {},
                "oauth": { "scopes": ["read"], "clientIdEnv": "GH_ID" },
            })
        );

        let error = server_body(&add_args()).expect_err("neither family refuses");
        assert!(error.to_string().contains("--command or --url"), "{error}");
    }
}
