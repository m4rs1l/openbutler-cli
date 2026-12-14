use super::*;

#[tokio::test]
async fn keys_list_renders_the_table() {
    let dir = unique_dir("keys-list");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "keys.list");
        success(
            request,
            json!({
                "lines": [
                    { "tone": "plain", "text": "  PROVIDER  STATE  KEYS  ENDING" },
                    { "tone": "plain", "text": "  mock      on     2     aaa1 bbb2" }
                ],
                "providers": [
                    { "id": "mock", "enabled": true, "keyCount": 2, "tails": ["…ne", "…wo"] },
                    { "id": "off", "enabled": false, "keyCount": 0, "tails": [] }
                ]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Keys { command: None }, &dir)
        .await
        .unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("  PROVIDER"), "{:?}", lines[0]);
    assert!(lines[0].contains("ENDING"));
    // The host sent two lines; this module prints them and nothing else.
    assert_eq!(lines.len(), 2, "header and one row: {text:?}");
    assert_eq!(lines[1], "  mock      on     2     aaa1 bbb2");
}

#[tokio::test]
async fn keys_list_without_providers_says_so() {
    let dir = unique_dir("keys-empty");
    let responder: Responder = Arc::new(|request| {
        success(
            request,
            json!({
                "providers": [],
                "lines": [
                    { "tone": "info", "text": "No provider is configured." },
                    { "tone": "info", "text": "Add one with: openbutler keys add <provider>" }
                ]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Keys { command: None }, &dir)
        .await
        .unwrap();
    assert_eq!(
        text,
        "\u{b7} No provider is configured.\n\
         \u{b7} Add one with: openbutler keys add <provider>"
    );
}

#[tokio::test]
async fn keys_add_collects_masked_keys_and_names_the_save() {
    let dir = unique_dir("keys-add");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "keys.add");
        assert_eq!(request.payload["provider"], "mock");
        assert_eq!(request.payload["keys"], json!(["sk-one"]));
        success(
            request,
            json!({
                "provider": "mock",
                "added": 1,
                "lines": [{ "tone": "success", "text": "mock: 1 key saved to the secret store." }]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let mut term = ScriptTerm::new(vec![Some("sk-one"), Some("n")]);
    let text = openbutler_cli::commands::keys::run_with(
        &mut term,
        &dir,
        openbutler_cli::commands::keys::KeysRequest::Add {
            provider: "mock".to_owned(),
        },
        &openbutler_cli::commands::session::NoopEnsure,
    )
    .await
    .unwrap();
    assert_eq!(text, "\u{2714} mock: 1 key saved to the secret store.");
    assert!(
        term.transcript
            .iter()
            .any(|line| line.contains("Paste the API key for mock")),
        "{:?}",
        term.transcript
    );
    // Only the tail ever appears in the transcript.
    assert!(
        term.transcript.iter().any(|line| line.contains("…-one")),
        "{:?}",
        term.transcript
    );
    assert!(
        !term.transcript.iter().any(|line| line.contains("sk-one")),
        "{:?}",
        term.transcript
    );
}

#[tokio::test]
async fn keys_add_with_nothing_typed_says_nothing_added() {
    let dir = unique_dir("keys-add-empty");
    // No daemon: nothing is typed, so nothing is sent.
    let mut term = ScriptTerm::new(vec![Some(""), None]);
    let text = openbutler_cli::commands::keys::run_with(
        &mut term,
        &dir,
        openbutler_cli::commands::keys::KeysRequest::Add {
            provider: "mock".to_owned(),
        },
        &openbutler_cli::commands::session::NoopEnsure,
    )
    .await
    .unwrap();
    assert_eq!(text, "\u{b7} Nothing added.");
    assert!(
        term.transcript
            .iter()
            .any(|line| line.contains("mock needs at least one API key.")),
        "{:?}",
        term.transcript
    );
}

#[tokio::test]
async fn keys_remove_confirms_then_removes() {
    let dir = unique_dir("keys-remove");
    let responder: Responder = Arc::new(|request| match request.action.as_str() {
        "keys.list" => success(
            request,
            json!({
                "providers": [{ "id": "mock", "enabled": true, "keyCount": 2, "tails": [] }],
                "lines": []
            }),
        ),
        "keys.remove" => {
            assert_eq!(request.payload["provider"], "mock");
            success(
                request,
                json!({
                    "provider": "mock",
                    "removed": 2,
                    "lines": [{ "tone": "success", "text": "mock: keys removed. The provider entry itself stays." }]
                }),
            )
        }
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);

    let mut term = ScriptTerm::new(vec![Some("y")]);
    let text = openbutler_cli::commands::keys::run_with(
        &mut term,
        &dir,
        openbutler_cli::commands::keys::KeysRequest::Remove {
            provider: "mock".to_owned(),
        },
        &openbutler_cli::commands::session::NoopEnsure,
    )
    .await
    .unwrap();
    assert_eq!(
        text,
        "\u{2714} mock: keys removed. The provider entry itself stays."
    );
    assert!(
        term.transcript
            .iter()
            .any(|line| line.contains("Remove 2 keys for mock?")),
        "{:?}",
        term.transcript
    );
}

#[tokio::test]
async fn keys_remove_declined_writes_nothing() {
    let dir = unique_dir("keys-remove-no");
    let remove_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = remove_called.clone();
    let responder: Responder = Arc::new(move |request| match request.action.as_str() {
        "keys.list" => success(
            request,
            json!({
                "providers": [{ "id": "mock", "enabled": true, "keyCount": 1, "tails": [] }],
                "lines": []
            }),
        ),
        other => {
            flag.store(true, Ordering::SeqCst);
            panic!("unexpected action {other}");
        }
    });
    let _server = serve(&dir, responder);

    let mut term = ScriptTerm::new(vec![Some("n")]);
    let text = openbutler_cli::commands::keys::run_with(
        &mut term,
        &dir,
        openbutler_cli::commands::keys::KeysRequest::Remove {
            provider: "mock".to_owned(),
        },
        &openbutler_cli::commands::session::NoopEnsure,
    )
    .await
    .unwrap();
    assert_eq!(text, "\u{b7} Cancelled. Nothing was written.");
    assert!(!remove_called.load(Ordering::SeqCst));
}

#[tokio::test]
async fn keys_remove_unknown_provider_surfaces_the_daemon_sentence() {
    let dir = unique_dir("keys-remove-unknown");
    let responder: Responder = Arc::new(|request| match request.action.as_str() {
        "keys.list" => success(request, json!({ "providers": [], "lines": [] })),
        "keys.remove" => DaemonResponse::Failure {
            version: DAEMON_PROTOCOL_VERSION,
            id: request.id.clone(),
            ok: false,
            error: "Unknown provider \"nope\". Add it first with: openbutler providers add nope."
                .to_owned(),
        },
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);

    let mut term = ScriptTerm::new(vec![]);
    let error = openbutler_cli::commands::keys::run_with(
        &mut term,
        &dir,
        openbutler_cli::commands::keys::KeysRequest::Remove {
            provider: "nope".to_owned(),
        },
        &openbutler_cli::commands::session::NoopEnsure,
    )
    .await
    .expect_err("a refusal is an error");
    let CliError::Answer(sentence) = error else {
        panic!("expected the daemon's own sentence");
    };
    assert!(sentence.starts_with("Unknown provider \"nope\"."));
}

#[test]
fn keys_add_refuses_without_a_terminal() {
    let dir = unique_dir("keys-guard");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_openbutler"))
        .args(["keys", "add", "mock"])
        .env("OPENBUTLER_DATA_DIR", &dir)
        .stdin(std::process::Stdio::piped())
        .output()
        .expect("spawn the binary");
    assert_eq!(output.status.code(), Some(1), "a refusal is exit class 1");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("openbutler keys add needs an interactive terminal."),
        "{stderr}"
    );
}

#[tokio::test]
async fn mcp_list_prints_the_hosts_screen() {
    let dir = unique_dir("mcp-list");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "mcp.manage");
        assert_eq!(
            request
                .payload
                .get("command")
                .and_then(serde_json::Value::as_str),
            Some("list")
        );
        assert_eq!(
            request
                .payload
                .get("account")
                .and_then(serde_json::Value::as_str),
            Some("alice"),
            "the named account rides the call"
        );
        success(
            request,
            json!({
                "servers": [],
                "lines": [
                    { "tone": "plain", "text": "\u{2500}\u{2500} MCP servers \u{2500}\u{2500}" },
                    { "tone": "info", "text": "No MCP servers configured." }
                ]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Daemon {
            command: Some(DaemonCommand::Mcp {
                command: McpCommand::List {
                    account: Some("alice".to_owned()),
                },
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text:?}");
    assert_eq!(lines[0], "\u{2500}\u{2500} MCP servers \u{2500}\u{2500}");
    // An info line carries the palette's middle dot; the host's text follows.
    assert_eq!(lines[1], "\u{b7} No MCP servers configured.");
}

#[tokio::test]
async fn mcp_add_posts_the_stdio_shape_and_prints_the_host_line() {
    let dir = unique_dir("mcp-add-stdio");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "mcp.manage");
        assert_eq!(request.payload["command"], "add");
        assert_eq!(request.payload["account"], "alice");
        assert_eq!(request.payload["serverId"], "acme");
        assert_eq!(
            request.payload["server"],
            json!({
                "transport": "stdio",
                "command": "npx",
                "args": ["-y", "server"],
                "env": { "TOKEN": "HOST_TOKEN" },
                "cwd": "/tmp/work"
            })
        );
        success(
            request,
            json!({
                "id": "acme",
                "lines": [{ "tone": "success", "text": "Saved MCP server acme. OpenButler will ask before connecting at session start." }]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Daemon {
            command: Some(DaemonCommand::Mcp {
                command: McpCommand::Add {
                    id: "acme".to_owned(),
                    account: Some("alice".to_owned()),
                    command: Some("npx".to_owned()),
                    args: vec!["-y".to_owned(), "server".to_owned()],
                    env: vec!["TOKEN=HOST_TOKEN".to_owned()],
                    cwd: Some("/tmp/work".to_owned()),
                    url: None,
                    transport: None,
                    headers: Vec::new(),
                    oauth: false,
                    oauth_scopes: Vec::new(),
                    oauth_client_id_env: None,
                    oauth_client_secret_env: None,
                },
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(
        text,
        "\u{2714} Saved MCP server acme. OpenButler will ask before connecting at session start."
    );
}

#[tokio::test]
async fn mcp_add_posts_the_http_shape() {
    let dir = unique_dir("mcp-add-http");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "mcp.manage");
        assert_eq!(request.payload["command"], "add");
        assert_eq!(
            request.payload["server"],
            json!({
                "transport": "sse",
                "url": "https://h/mcp",
                "headers": { "Authorization": "HOST_AUTH" },
                "oauth": { "scopes": ["read"] }
            })
        );
        success(
            request,
            json!({
                "id": "remote1",
                "lines": [{ "tone": "success", "text": "Saved MCP server remote1. OpenButler will ask before connecting at session start." }]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Daemon {
            command: Some(DaemonCommand::Mcp {
                command: McpCommand::Add {
                    id: "remote1".to_owned(),
                    account: None,
                    command: None,
                    args: Vec::new(),
                    env: Vec::new(),
                    cwd: None,
                    url: Some("https://h/mcp".to_owned()),
                    transport: Some("sse".to_owned()),
                    headers: vec!["Authorization=HOST_AUTH".to_owned()],
                    oauth: true,
                    oauth_scopes: vec!["read".to_owned()],
                    oauth_client_id_env: None,
                    oauth_client_secret_env: None,
                },
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert!(text.contains("Saved MCP server remote1."), "{text:?}");
}

#[tokio::test]
async fn mcp_remove_posts_id_and_account() {
    let dir = unique_dir("mcp-remove");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "mcp.manage");
        assert_eq!(request.payload["command"], "remove");
        assert_eq!(request.payload["serverId"], "acme");
        assert_eq!(request.payload["account"], "alice");
        success(
            request,
            json!({
                "id": "acme",
                "removed": true,
                "lines": [{ "tone": "success", "text": "Removed MCP server acme." }]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Daemon {
            command: Some(DaemonCommand::Mcp {
                command: McpCommand::Remove {
                    id: "acme".to_owned(),
                    account: Some("alice".to_owned()),
                },
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "\u{2714} Removed MCP server acme.");
}

#[tokio::test]
async fn mcp_auth_begin_prints_the_daemons_url_and_the_finish_command() {
    let dir = unique_dir("mcp-auth-begin");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "oauth.begin");
        assert_eq!(request.payload["serverId"], "github");
        assert_eq!(request.payload["account"], "alice");
        success(
            request,
            json!({ "authorizationUrl": "https://auth.example/authorize?x=1" }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Daemon {
            command: Some(DaemonCommand::Mcp {
                command: McpCommand::Auth {
                    id: "github".to_owned(),
                    account: Some("alice".to_owned()),
                    callback_url: None,
                },
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert!(
        text.contains("https://auth.example/authorize?x=1"),
        "{text:?}"
    );
    assert!(
        text.contains("openbutler daemon mcp auth github --callback-url <url> --account alice"),
        "{text:?}"
    );
}

#[tokio::test]
async fn mcp_auth_complete_posts_the_callback_and_prints_the_sentence() {
    let dir = unique_dir("mcp-auth-complete");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "oauth.complete");
        assert_eq!(request.payload["serverId"], "github");
        assert_eq!(
            request.payload["callbackUrl"],
            "http://127.0.0.1:8319/oauth/callback?code=abc&state=s1"
        );
        success(
            request,
            json!({ "sentence": "Connected github for alice." }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Daemon {
            command: Some(DaemonCommand::Mcp {
                command: McpCommand::Auth {
                    id: "github".to_owned(),
                    account: None,
                    callback_url: Some(
                        "http://127.0.0.1:8319/oauth/callback?code=abc&state=s1".to_owned(),
                    ),
                },
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "Connected github for alice.");
}

// --- user add ---------------------------------------------------------------

#[tokio::test]
async fn user_add_sends_the_payload_and_prints_only_the_host_line() {
    let dir = unique_dir("user-add");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "user.add");
        assert_eq!(
            request.get("username").and_then(Value::as_str),
            Some("owner")
        );
        assert_eq!(
            request.get("password").and_then(Value::as_str),
            Some("correct horse battery"),
            "the password reaches the host as the terminal typed it"
        );
        assert_eq!(request.get("role").and_then(Value::as_str), Some("member"));
        DaemonResponse::Success {
            version: DAEMON_PROTOCOL_VERSION,
            id: request.id.clone(),
            ok: true,
            result: json!({
                "username": "owner",
                "role": "member",
                "lines": [{ "tone": "success", "text": "Account owner added with the member role." }]
            }),
        }
    });
    let _server = serve(&dir, responder);
    let mut prompt = ScriptedPrompt(vec![
        "correct horse battery".to_owned(),
        "correct horse battery".to_owned(),
    ]);
    let text = openbutler_cli::commands::user::add(
        &dir,
        "owner",
        "member",
        &mut prompt,
        &openbutler_cli::commands::session::NoopEnsure,
    )
    .await
    .expect("add succeeds");
    assert_eq!(
        text, "Account owner added with the member role.\n",
        "the client prints the host's sentence and adds nothing"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn user_add_refuses_a_mismatch_before_anything_is_sent() {
    let dir = unique_dir("user-add-mismatch");
    // The host answers first; the mismatch must still stop the ask before
    // it leaves - a responder that panics proves nothing was sent.
    let responder: Responder = Arc::new(|_request| panic!("nothing must be sent"));
    let _server = serve(&dir, responder);
    let mut prompt = ScriptedPrompt(vec![
        "correct horse battery".to_owned(),
        "something else".to_owned(),
    ]);
    let error = openbutler_cli::commands::user::add(
        &dir,
        "owner",
        "member",
        &mut prompt,
        &openbutler_cli::commands::session::NoopEnsure,
    )
    .await
    .expect_err("the two prompts must agree");
    assert_eq!(
        error.to_string(),
        openbutler_cli::commands::user::MISMATCH,
        "the confirmation never leaves the terminal"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn user_add_reads_one_line_from_stdin_and_keeps_inner_spaces() {
    let dir = unique_dir("user-add-stdin");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "user.add");
        assert_eq!(
            request.get("username").and_then(Value::as_str),
            Some("owner")
        );
        assert_eq!(
            request.get("password").and_then(Value::as_str),
            Some("  correct horse battery  "),
            "only the line ending is trimmed, so a password may keep its spaces"
        );
        assert_eq!(request.get("role").and_then(Value::as_str), Some("member"));
        DaemonResponse::Success {
            version: DAEMON_PROTOCOL_VERSION,
            id: request.id.clone(),
            ok: true,
            result: json!({
                "username": "owner",
                "role": "member",
                "lines": [{ "tone": "success", "text": "Account owner added with the member role." }]
            }),
        }
    });
    let _server = serve(&dir, responder);
    let mut source = std::io::Cursor::new("  correct horse battery  \r\n");
    let text = openbutler_cli::commands::user::add_from_stdin(
        &dir,
        "owner",
        "member",
        &mut source,
        &openbutler_cli::commands::session::NoopEnsure,
    )
    .await
    .expect("add succeeds");
    assert_eq!(
        text, "Account owner added with the member role.\n",
        "the client prints the host's sentence and adds nothing"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn user_add_refuses_empty_stdin_before_anything_is_sent() {
    let dir = unique_dir("user-add-stdin-empty");
    // The host answers first; the empty line must still stop the ask
    // before it leaves - a responder that panics proves nothing was sent.
    let responder: Responder = Arc::new(|_request| panic!("nothing must be sent"));
    let _server = serve(&dir, responder);
    let mut source = std::io::Cursor::new("\r\n");
    let error = openbutler_cli::commands::user::add_from_stdin(
        &dir,
        "owner",
        "member",
        &mut source,
        &openbutler_cli::commands::session::NoopEnsure,
    )
    .await
    .expect_err("an empty line is not a password");
    assert_eq!(
        error.to_string(),
        openbutler_cli::commands::user::NO_STDIN_PASSWORD
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// -------------------------------------------------------- approve (C)

#[tokio::test]
async fn user_list_prints_the_hosts_screen_by_default_and_json_on_request() {
    let dir = unique_dir("user-list");
    let (responder, seen) = user_responder();
    let server = serve(&dir, responder);

    // Default: the host's screen, printed line by line - the client
    // never encodes the JSON itself.
    let text = execute(
        Command::User {
            action: UserCommand::List { json: false },
        },
        &dir,
    )
    .await
    .unwrap();
    server.await.expect("the first door closes with its client");
    assert!(
        text.contains("accounts:  2") && text.contains("guest"),
        "the host's screen is what prints: {text}"
    );
    {
        let requests = seen.lock().unwrap();
        assert_eq!(requests[0]["action"], "user.list");
    }

    // --json: the raw answer for callers that read data rather than lines.
    let (responder2, seen2) = user_responder();
    let server2 = serve(&dir, responder2);
    let raw = execute(
        Command::User {
            action: UserCommand::List { json: true },
        },
        &dir,
    )
    .await
    .unwrap();
    server2
        .await
        .expect("the second door closes with its client");
    let answer: Value = serde_json::from_str(&raw).expect("the directory answer is JSON");
    let users = answer["users"].as_array().expect("rows");
    assert_eq!(users.len(), 2);
    assert_eq!(users[0]["username"], "owner");
    assert_eq!(users[1]["enabled"], false);
    assert!(
        users[0].get("passwordHash").is_none() && users[0].get("password_hash").is_none(),
        "no verifier field ever leaves the host: {answer}"
    );
    let requests2 = seen2.lock().unwrap();
    assert_eq!(requests2[0]["action"], "user.list");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn user_remove_prints_the_hosts_sentence_and_sends_the_username() {
    let dir = unique_dir("user-remove");
    let (responder, seen) = user_responder();
    let _server = serve(&dir, responder);

    let text = execute(
        Command::User {
            action: UserCommand::Remove {
                username: "alice".to_owned(),
            },
        },
        &dir,
    )
    .await
    .unwrap();

    assert_eq!(text.trim_end(), "Account alice removed with its sessions.");

    let requests = seen.lock().unwrap();
    assert_eq!(requests[0]["action"], "user.remove");
    assert_eq!(requests[0]["payload"]["username"], json!("alice"));

    let _ = std::fs::remove_dir_all(&dir);
}

// -------------------------------------------------------- device (E)

#[tokio::test]
async fn device_list_prints_the_hosts_screen() {
    let dir = unique_dir("device-list");
    let seen: Arc<std::sync::Mutex<Option<Value>>> = Arc::new(std::sync::Mutex::new(None));
    let captured = seen.clone();
    let responder: Responder = Arc::new(move |request: &DaemonRequest| {
        match request.action.as_str() {
            "device.list" => {
                *captured.lock().unwrap() = Some(Value::Object(request.payload.clone()));
                success(
                    request,
                    json!({ "lines": [
                    { "tone": "plain", "text": "\u{2500}\u{2500} This device's sessions \u{2500}\u{2500}" },
                    { "tone": "info", "text": "dev-ABC12345 (laptop) - since 2026-12-06T00:00:00Z" }
                ] }),
                )
            }
            other => panic!("unexpected action {other}"),
        }
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Device {
            command: DeviceCommand::List,
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(
        text,
        "\u{2500}\u{2500} This device's sessions \u{2500}\u{2500}\n\u{b7} dev-ABC12345 (laptop) - since 2026-12-06T00:00:00Z"
    );
    assert_eq!(seen.lock().unwrap().clone(), Some(with_identity(json!({}))));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn device_revoke_sends_the_session_id() {
    let dir = unique_dir("device-revoke");
    let seen: Arc<std::sync::Mutex<Option<Value>>> = Arc::new(std::sync::Mutex::new(None));
    let captured = seen.clone();
    let responder: Responder =
        Arc::new(
            move |request: &DaemonRequest| match request.action.as_str() {
                "device.revoke" => {
                    *captured.lock().unwrap() = Some(Value::Object(request.payload.clone()));
                    success(
                        request,
                        json!({ "lines": [
                    { "tone": "info", "text": "dev-ABC12345 revoked." }
                ] }),
                    )
                }
                other => panic!("unexpected action {other}"),
            },
        );
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Device {
            command: DeviceCommand::Revoke {
                id: "dev-ABC12345".to_owned(),
            },
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "\u{b7} dev-ABC12345 revoked.");
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({ "sessionId": "dev-ABC12345" })))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------------------- whoami (F)

#[tokio::test]
async fn whoami_prints_the_hosts_line_and_full_adds_the_own_facts() {
    let dir = unique_dir("whoami");
    let seen: Arc<std::sync::Mutex<Option<Value>>> = Arc::new(std::sync::Mutex::new(None));
    let captured = seen.clone();
    let responder: Responder =
        Arc::new(
            move |request: &DaemonRequest| match request.action.as_str() {
                "whoami" => {
                    *captured.lock().unwrap() = Some(Value::Object(request.payload.clone()));
                    success(
                        request,
                        json!({
                            "line": "deneme (laptop) \u{2014} admin \u{2014} via tcp",
                            "user": "deneme",
                            "role": "admin",
                            "door": "tcp",
                            "keys": ["host.manage", "self", "status.read"],
                        }),
                    )
                }
                other => panic!("unexpected action {other}"),
            },
        );
    let server1 = serve(&dir, responder.clone());

    // The bare command is the host's line, verbatim.
    let text = execute(Command::Whoami { full: false }, &dir)
        .await
        .expect("whoami answers");
    assert_eq!(text, "deneme (laptop) \u{2014} admin \u{2014} via tcp");
    assert_eq!(seen.lock().unwrap().clone(), Some(with_identity(json!({}))));
    // Wait out the first connection: the mock closes its pipe with the
    // task, and the second listener must not race the first instance.
    let _ = server1.await;

    // `--full` adds the keys and this client's own registration; the
    // session line waits for an actual credential (none stored here).
    // The registration points at this machine, so the sessionless door
    // stays the pipe the mock serves on.
    std::fs::write(
        dir.join("backend.json"),
        serde_json::to_vec(&openbutler_protocol::BackendTarget::new(
            "127.0.0.1".to_owned(),
            8317,
            "laptop".to_owned(),
            "2026-12-06T00:00:00.000Z".to_owned(),
        ))
        .unwrap(),
    )
    .unwrap();
    // The mock serves one connection; the first call hung up, so a
    // fresh listener takes the second.
    let _server2 = serve(&dir, responder);
    let text = execute(Command::Whoami { full: true }, &dir)
        .await
        .expect("whoami --full answers");
    assert!(
        text.starts_with("deneme (laptop) \u{2014} admin \u{2014} via tcp"),
        "{text}"
    );
    assert!(
        text.contains("keys:      host.manage, self, status.read"),
        "{text}"
    );
    assert!(text.contains("target:    127.0.0.1:8317"), "{text}");
    assert!(
        !text.contains("session:"),
        "no credential, no session line: {text}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ------------------------------------------- restart, both doors dead
