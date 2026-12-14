//! `openbutler mcp [list|add|remove]` — this machine's hosted
//! MCP servers, written through the executor binary.
//!
//! The daemon is never involved: definitions live in the
//! executor's own file on this machine, and the executor binary
//! is their only writer (its parser validates, atomically
//! rewrites, and answers with codes this client renders into
//! sentences). Daemon-scope definitions are
//! `openbutler daemon mcp` — a different store with a different
//! authority, never mixed into this one.

use std::path::Path;

use serde_json::Value;

use crate::CliError;
use crate::args::LocalMcpCommand;
use crate::ui;

/// Runs one local `mcp` invocation. Both shapes relay verbatim
/// to the executor binary's own verbs: the executor validates
/// the shape (stdio xor http) and owns every refusal sentence's
/// facts; this client only carries flags.
pub async fn run(data_dir: &Path, command: Option<LocalMcpCommand>) -> Result<String, CliError> {
    match command {
        None | Some(LocalMcpCommand::List) => {
            relay(data_dir, vec!["mcp".to_owned(), "list".to_owned()], None).await
        }
        Some(LocalMcpCommand::Add {
            id,
            command,
            args,
            env,
            cwd,
            url,
            headers,
        }) => {
            let argv = add_argv(&id, command, &args, &env, cwd.as_deref(), url, &headers);
            relay(data_dir, argv, Some(id)).await
        }
        Some(LocalMcpCommand::Remove { id }) => {
            relay(
                data_dir,
                vec!["mcp".to_owned(), "remove".to_owned(), id.clone()],
                Some(id),
            )
            .await
        }
    }
}

/// The executor-verb argv for one `mcp add`: every provided flag
/// travels, the executor refuses mismatched shapes itself.
fn add_argv(
    id: &str,
    command: Option<String>,
    args: &[String],
    env: &[String],
    cwd: Option<&str>,
    url: Option<String>,
    headers: &[String],
) -> Vec<String> {
    let mut argv = vec!["mcp".to_owned(), "add".to_owned(), id.to_owned()];
    if let Some(command) = command {
        argv.push("--command".to_owned());
        argv.push(command);
    }
    for arg in args {
        argv.push("--arg".to_owned());
        argv.push(arg.clone());
    }
    for pair in env {
        argv.push("--env".to_owned());
        argv.push(pair.clone());
    }
    if let Some(cwd) = cwd {
        argv.push("--cwd".to_owned());
        argv.push(cwd.to_owned());
    }
    if let Some(url) = url {
        argv.push("--url".to_owned());
        argv.push(url);
    }
    for pair in headers {
        argv.push("--header".to_owned());
        argv.push(pair.clone());
    }
    argv
}

/// One executor-binary round trip: resolve the standalone binary
/// (the legacy daemon binary has no `mcp` verbs and is refused by
/// name), run it, and render its structured answer. Error codes
/// map to this client's sentences here — the executor owns codes,
/// the CLI owns words.
async fn relay(
    data_dir: &Path,
    argv: Vec<String>,
    context_id: Option<String>,
) -> Result<String, CliError> {
    let exe = crate::commands::executor::resolve_executor_exe()?;
    if exe
        .file_stem()
        .map(|stem| stem == "openbutlerd")
        .unwrap_or(false)
    {
        return Err(CliError::Answer(
            "Local MCP definitions need the standalone executor binary; the legacy daemon binary cannot write them. Install the host package first (install.sh / install.ps1)."
                .to_owned(),
        ));
    }
    let data_dir = crate::data_dir::canonical_absolute(data_dir);
    let (code, stdout, stderr) =
        crate::commands::executor::relay_argv(&exe, &data_dir, &argv).await?;
    let text = stdout.trim();
    let answer: Value = serde_json::from_str(text).map_err(|_| {
        let detail = if stderr.trim().is_empty() {
            text.to_owned()
        } else {
            stderr.trim().to_owned()
        };
        CliError::Answer(format!(
            "the executor answered without structured output: {detail}"
        ))
    })?;
    if code == Some(0) && answer.get("ok").and_then(Value::as_bool) == Some(true) {
        return render_success(&answer, &argv, context_id.as_deref());
    }
    Err(CliError::Answer(render_error_code(
        &answer,
        context_id.as_deref(),
    )))
}

/// The success half of the executor's answer: a list renders as a
/// table here, writes answer with the executor's own sentence.
fn render_success(
    answer: &Value,
    argv: &[String],
    _context_id: Option<&str>,
) -> Result<String, CliError> {
    if argv.get(1).map(String::as_str) == Some("list") {
        let servers = answer
            .get("servers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if servers.is_empty() {
            return Ok(ui::info(
                "No hosted MCP servers configured on this machine.",
            ));
        }
        let rows: Vec<Vec<String>> = servers
            .iter()
            .map(|server| {
                let command = if server["transport"].as_str() == Some("http") {
                    server["url"].as_str().unwrap_or("").to_owned()
                } else {
                    let mut command = server["command"].as_str().unwrap_or("").to_owned();
                    if let Some(args) = server["args"].as_array() {
                        for arg in args {
                            if let Some(arg) = arg.as_str() {
                                command.push(' ');
                                command.push_str(arg);
                            }
                        }
                    }
                    command
                };
                vec![
                    server["id"].as_str().unwrap_or("").to_owned(),
                    command,
                    server["cwd"].as_str().unwrap_or("-").to_owned(),
                ]
            })
            .collect();
        return Ok(ui::table(&["SERVER", "COMMAND", "CWD"], &rows).join("\n"));
    }
    answer
        .get("sentence")
        .and_then(Value::as_str)
        .filter(|sentence| !sentence.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| CliError::Answer("the executor answered without a sentence".to_owned()))
}

/// The refusal half: the executor's code becomes this client's
/// sentence where the client owns words; every other code falls
/// back to the executor's factual message.
fn render_error_code(answer: &Value, context_id: Option<&str>) -> String {
    let code = answer.get("code").and_then(Value::as_str).unwrap_or("");
    let message = answer
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("the executor refused");
    match code {
        "already_exists" => match context_id {
            Some(id) => format!("Hosted MCP server \"{id}\" is already defined on this machine."),
            None => message.to_owned(),
        },
        "not_found" => match context_id {
            Some(id) => format!("Hosted MCP server \"{id}\" is not defined on this machine."),
            None => message.to_owned(),
        },
        "limit_reached" => "This machine hosts at most 16 MCP servers.".to_owned(),
        _ => message.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn an_http_add_argv_carries_url_and_headers() {
        let argv = add_argv(
            "lan",
            None,
            &[],
            &[],
            None,
            Some("http://192.168.1.50:3000/mcp".to_owned()),
            &["Authorization=LAN_TOKEN".to_owned()],
        );
        assert_eq!(
            argv,
            vec![
                "mcp",
                "add",
                "lan",
                "--url",
                "http://192.168.1.50:3000/mcp",
                "--header",
                "Authorization=LAN_TOKEN"
            ]
        );
    }

    #[test]
    fn a_stdio_add_argv_carries_command_args_env_cwd() {
        let argv = add_argv(
            "echo",
            Some("node".to_owned()),
            &["server.mjs".to_owned()],
            &["TOKEN=HOST_TOKEN".to_owned()],
            Some("/tmp/work"),
            None,
            &[],
        );
        assert_eq!(
            argv,
            vec![
                "mcp",
                "add",
                "echo",
                "--command",
                "node",
                "--arg",
                "server.mjs",
                "--env",
                "TOKEN=HOST_TOKEN",
                "--cwd",
                "/tmp/work"
            ]
        );
    }

    #[test]
    fn error_codes_render_the_clients_sentences() {
        let invalid = serde_json::json!({ "ok": false, "code": "invalid_definition", "message": "only http:// urls host locally" });
        assert_eq!(
            render_error_code(&invalid, None),
            "only http:// urls host locally",
            "unknown codes fall back to the executor's factual message"
        );
        let limit = serde_json::json!({ "ok": false, "code": "limit_reached", "message": "x" });
        assert!(render_error_code(&limit, None).contains("16"), "cap named");
        let missing = serde_json::json!({ "ok": false, "code": "not_found", "message": "x" });
        assert!(
            render_error_code(&missing, Some("ghost")).contains("\"ghost\""),
            "the id rides the sentence"
        );
    }
}
