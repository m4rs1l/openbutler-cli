use super::*;

#[tokio::test]
async fn info_renders_the_host_report_and_types_the_client_line() {
    let dir = unique_dir("status");
    let responder: Responder = Arc::new(|request| match request.action.as_str() {
        "status" => {
            let status = DaemonStatus {
                capabilities: Vec::new(),
                pid: 4242,
                started_at: "2026-11-22T01:02:03Z".to_owned(),
                connected_clients: 1,
                schedules: Some(4),
                unresponsive: None,
                entry: Some("dist/index.js".to_owned()),
                build_id: Some(None),
                lines: vec![
                    openbutler_protocol::ScreenLine::plain("pid:           4242"),
                    openbutler_protocol::ScreenLine::plain("started:       2026-11-22T01:02:03Z"),
                    openbutler_protocol::ScreenLine::plain("clients:       1"),
                    openbutler_protocol::ScreenLine::plain("schedules:     4"),
                    openbutler_protocol::ScreenLine::plain("entry:         dist/index.js"),
                    openbutler_protocol::ScreenLine::plain("build:         source"),
                ],
            };
            success(request, serde_json::to_value(&status).unwrap())
        }
        // The status path refreshes the host catalog for the parity line.
        "about.report" => success(request, json!({ "actions": [] })),
        other => panic!("unexpected action: {other}"),
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Info { json: false }, &dir).await.unwrap();
    // The host's lines verbatim, then one blank line and this client's
    // own identity - the line the client types for itself.
    let expected = format!(
        "pid:           4242\n\
         started:       2026-11-22T01:02:03Z\n\
         clients:       1\n\
         schedules:     4\n\
         entry:         dist/index.js\n\
         build:         source\n\nclient: {}",
        openbutler_cli::identity()
    );
    assert_eq!(text, expected);
}

#[tokio::test]
async fn config_update_flips_the_switch_over_the_wire() {
    let dir = unique_dir("cfg-update");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "settings.set-update");
        assert_eq!(request.payload.get("enabled"), Some(&json!(true)));
        success(request, json!({ "enabled": true }))
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Config {
            command: Some(ConfigCommand::Update { state: OnOff::On }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "Update retrieval is on.");
}

#[tokio::test]
async fn a_daemon_failure_surfaces_its_sentence_verbatim() {
    let dir = unique_dir("failure");
    let responder: Responder = Arc::new(|request| DaemonResponse::Failure {
        version: DAEMON_PROTOCOL_VERSION,
        id: request.id.clone(),
        ok: false,
        error: "This subagent session is view-only.".to_owned(),
    });
    let _server = serve(&dir, responder);

    let error = execute(Command::Sessions { command: None }, &dir)
        .await
        .unwrap_err();
    assert!(matches!(error, CliError::Answer(_)));
    assert_eq!(error.to_string(), "This subagent session is view-only.");
}

#[tokio::test]
async fn a_response_for_another_request_is_refused() {
    let dir = unique_dir("correlation");
    let responder: Responder = Arc::new(|_request| DaemonResponse::Success {
        version: DAEMON_PROTOCOL_VERSION,
        id: "not-the-requested-id".to_owned(),
        ok: true,
        result: json!([]),
    });
    let _server = serve(&dir, responder);

    let error = execute(Command::Sessions { command: None }, &dir)
        .await
        .unwrap_err();
    assert!(matches!(error, CliError::Client(_)));
    assert!(error.to_string().contains("different request id"));
}

/// An unregistered client with no local host: the question "is it up"
/// gets a calm answer with exit 0, not an error. `--json` keeps the raw
/// contract and still propagates the dial failure.
#[tokio::test]
async fn an_absent_local_host_is_a_calm_state_line() {
    let dir = unique_dir("absent");

    let text = execute(Command::Info { json: false }, &dir).await.unwrap();
    assert!(
        text.starts_with("client: "),
        "the client still says who it is: {text:?}"
    );
    assert!(
        text.contains("state:     no host is running — start it with: openbutler daemon start"),
        "{text:?}"
    );

    let error = execute(Command::Info { json: true }, &dir)
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("cannot connect to the daemon"),
        "{message}"
    );
    assert!(message.contains("is it running?"), "{message}");
}

/// A registered host that does not answer: the endpoint is the stored
/// target, the state line is calm, and the answer is still exit 0.
#[tokio::test]
async fn a_registered_host_that_is_down_is_a_calm_state_line() {
    let dir = unique_dir("registered-dead");
    let target = openbutler_protocol::BackendTarget::new(
        "127.0.0.1".to_owned(),
        1,
        "test-device".to_owned(),
        "2026-11-27T09:00:00.000Z".to_owned(),
    );
    let session = openbutler_client::remote::StoredSession {
        session_id: "dev-1".to_owned(),
        token: "obt_test_session".to_owned(),
        expires_at: "2099-01-01T00:00:00.000Z".to_owned(),
    };
    openbutler_client::remote::save(&dir, &target, &session).unwrap();

    let text = execute(Command::Info { json: false }, &dir).await.unwrap();
    assert!(
        text.starts_with("client: "),
        "the client still says who it is: {text:?}"
    );
    assert!(
        text.contains(
            "state:     not answering at 127.0.0.1:1 — start it with: openbutler daemon start"
        ),
        "{text:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------- run (S2)

#[tokio::test]
async fn a_relative_data_dir_override_reaches_the_single_absolute_endpoint() {
    let root = unique_dir("relative-data-dir");
    let root = std::fs::canonicalize(&root).unwrap();
    let dir = root.join("data");
    std::fs::create_dir_all(&dir).unwrap();
    let dir = openbutler_cli::data_dir::canonical_absolute(&dir);
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "status");
        success(request, status_fixture(4242))
    });
    let _server = serve(&dir, responder);

    let child_root = root.clone();
    let output = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_openbutler"))
            .arg("status")
            .current_dir(&child_root)
            .env("OPENBUTLER_DATA_DIR", "data")
            .output()
            .expect("spawn the binary")
    })
    .await
    .unwrap();

    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("pid:           4242"), "{stdout}");
    let endpoint = openbutler_protocol::endpoint::endpoint_for;
    assert_eq!(
        endpoint(&dir).socket_name(),
        endpoint(&openbutler_cli::data_dir::canonical_absolute(
            &dir.join(".")
        ))
        .socket_name()
    );
    assert_ne!(
        endpoint(&dir).socket_name(),
        endpoint(&dir.join("data")).socket_name(),
        "the child must not resolve data/data"
    );

    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn usage_prints_the_host_report_line_by_line() {
    let dir = unique_dir("usage-report");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "usage.report");
        // The window and the scope are forwarded verbatim; nothing is
        // recomputed here.
        assert_eq!(request.payload["days"], 7);
        assert_eq!(request.payload["session"], "sess-alpha");
        assert_eq!(request.payload["model"], "mock/demo");
        success(
            request,
            usage_report(
                "last 7 days (session sess-alp, model mock/demo)",
                json!([]),
                json!({ "requests": 2 }),
                vec![
                    "Usage last 7 days (session sess-alp, model mock/demo)",
                    "  requests 2  input 2.6k  cache read 400  cache write 0  output 500  reasoning 50  cost $0.0579",
                    "  busiest 2026-11-20 (1 requests)  longest task 2s  streak 1d",
                    "  cost source: provider for every request",
                    "",
                    "day         reqs    input    cache   output       cost",
                    "2026-11-20     1      600      400      200    $0.0123",
                    "",
                    "token shape  ▄█",
                ],
            ),
        )
    });
    let _server = serve(&dir, responder);
    let text = execute(
        Command::Usage {
            days: 7,
            session: Some("sess-alpha".to_owned()),
            model: Some("mock/demo".to_owned()),
            json: false,
        },
        &dir,
    )
    .await
    .unwrap();
    // Line for line — the CLI adds nothing and drops nothing.
    assert_eq!(
        text,
        "Usage last 7 days (session sess-alp, model mock/demo)\n  \
         requests 2  input 2.6k  cache read 400  cache write 0  output 500  reasoning 50  cost $0.0579\n  \
         busiest 2026-11-20 (1 requests)  longest task 2s  streak 1d\n  \
         cost source: provider for every request\n\
         \n\
         day         reqs    input    cache   output       cost\n\
         2026-11-20     1      600      400      200    $0.0123\n\
         \n\
         token shape  ▄█"
    );
}

#[tokio::test]
async fn usage_without_rows_says_so() {
    let dir = unique_dir("usage-empty");
    let responder: Responder = Arc::new(|request| {
        // Absent filters stay absent on the wire (no empty strings).
        assert!(request.payload.get("session").is_none());
        assert!(request.payload.get("model").is_none());
        success(
            request,
            usage_report(
                "last 30 days",
                json!([]),
                json!({ "days": 0, "requests": 0, "streakDays": 0, "busiest": null }),
                vec!["No usage recorded last 30 days."],
            ),
        )
    });
    let _server = serve(&dir, responder);
    let text = execute(
        Command::Usage {
            days: 30,
            session: None,
            model: None,
            json: false,
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "No usage recorded last 30 days.");
}

#[tokio::test]
async fn usage_json_prints_the_host_envelope() {
    let dir = unique_dir("usage-json");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.payload["days"], 7);
        success(
            request,
            usage_report(
                "last 7 days",
                json!([]),
                json!({ "days": 0, "streakDays": 0, "busiest": null }),
                vec!["No usage recorded last 7 days."],
            ),
        )
    });
    let _server = serve(&dir, responder);
    let text = execute(
        Command::Usage {
            days: 7,
            session: None,
            model: None,
            json: true,
        },
        &dir,
    )
    .await
    .unwrap();
    let parsed: Value = serde_json::from_str(&text).expect("valid JSON");
    assert_eq!(parsed["label"], "last 7 days");
    assert_eq!(parsed["summary"]["days"], 0);
    assert_eq!(parsed["summary"]["streakDays"], 0);
    assert!(parsed["summary"]["busiest"].is_null());
    assert!(
        parsed["days"]
            .as_array()
            .is_some_and(|days| days.is_empty())
    );
    // The machine envelope carries no rendering.
    assert!(parsed.get("lines").is_none());
}

#[tokio::test]
async fn usage_refusal_is_the_daemon_sentence() {
    let dir = unique_dir("usage-refusal");
    let responder: Responder = Arc::new(|request| DaemonResponse::Failure {
        version: DAEMON_PROTOCOL_VERSION,
        id: request.id.clone(),
        ok: false,
        error: "days must be a whole number between 1 and 3650.".to_owned(),
    });
    let _server = serve(&dir, responder);
    let error = execute(
        Command::Usage {
            days: 30,
            session: None,
            model: None,
            json: false,
        },
        &dir,
    )
    .await
    .expect_err("a refusal is an error");
    let CliError::Answer(sentence) = error else {
        panic!("expected the daemon's own sentence, got {error:?}");
    };
    assert_eq!(sentence, "days must be a whole number between 1 and 3650.");
}

// --- config ---------------------------------------------------------------

#[tokio::test]
async fn config_prints_the_hosts_screen() {
    let dir = unique_dir("config");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "config.report");
        success(
            request,
            json!({
                "lines": [
                    { "tone": "plain", "text": "" },
                    { "tone": "plain", "text": "\u{2500}\u{2500} MCP servers \u{2500}\u{2500}\u{2500}\u{2500}" },
                    { "tone": "info", "text": "No MCP servers configured." },
                    { "tone": "plain", "text": "  Tool access            Workspace (default)" },
                    { "tone": "success", "text": "Ready to run." }
                ]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Config { command: None }, &dir)
        .await
        .unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "");
    assert!(lines[1].starts_with("\u{2500}\u{2500} MCP servers "));
    assert_eq!(lines[2], "\u{b7} No MCP servers configured.");
    assert_eq!(lines[3], "  Tool access            Workspace (default)");
    assert_eq!(lines[4], "\u{2714} Ready to run.");
}

#[tokio::test]
async fn config_surfaces_the_daemons_refusal_sentence() {
    let dir = unique_dir("config-refusal");
    let responder: Responder = Arc::new(|request| DaemonResponse::Failure {
        version: DAEMON_PROTOCOL_VERSION,
        id: request.id.clone(),
        ok: false,
        error: "settings are not loaded".to_owned(),
    });
    let _server = serve(&dir, responder);

    let error = execute(Command::Config { command: None }, &dir)
        .await
        .unwrap_err();
    assert!(matches!(error, CliError::Answer(_)));
    assert_eq!(error.to_string(), "settings are not loaded");
}

#[tokio::test]
async fn list_models_prints_the_hosts_lines_and_carries_the_flags() {
    use clap::Parser;
    // The source kept these as top-level flags (cli-main.ts L140): the
    // parse must accept them without a subcommand.
    let cli = openbutler_cli::Cli::try_parse_from([
        "openbutler",
        "--list-models",
        "--filter",
        "tools",
        "--limit",
        "5",
        "--provider",
        "mock",
    ])
    .expect("the flag set parses");
    assert!(cli.list_models);
    assert_eq!(cli.filter.as_deref(), Some("tools"));
    assert_eq!(cli.limit, Some(5));
    assert_eq!(cli.provider.as_deref(), Some("mock"));

    let dir = unique_dir("list-models");
    let seen: Arc<std::sync::Mutex<Option<Value>>> = Arc::new(std::sync::Mutex::new(None));
    let captured = seen.clone();
    let responder: Responder = Arc::new(move |request: &DaemonRequest| {
        match request.action.as_str() {
            "catalog.listToolModels" => {
                *captured.lock().unwrap() = Some(Value::Object(request.payload.clone()));
                success(
                    request,
                    json!({
                        "lines": [
                            { "tone": "plain", "text": "\u{2500}\u{2500} Models (1) \u{2500}\u{2500}\u{2500}" },
                            { "tone": "plain", "text": "  PROVIDER  MODEL  NAME" },
                            { "tone": "info", "text": "2 models match; showing 1." }
                        ],
                        "total": 2,
                        "shown": 1,
                        "limit": 1
                    }),
                )
            }
            other => panic!("unexpected action {other}"),
        }
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::ListModels {
            provider: Some("mock".to_owned()),
            filter: Some("tools".to_owned()),
            limit: Some(1),
        },
        &dir,
    )
    .await
    .unwrap();
    // Byte-exact: the client applies the tones and adds nothing.
    assert_eq!(
        text,
        "\u{2500}\u{2500} Models (1) \u{2500}\u{2500}\u{2500}\n  PROVIDER  MODEL  NAME\n\u{b7} 2 models match; showing 1."
    );
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(
            json!({ "provider": "mock", "filter": "tools", "limit": 1 })
        ))
    );
}

// --------------------------------------------------- policy (axes)

#[tokio::test]
async fn policy_bare_renders_the_daemons_screen_and_carries_nothing() {
    let dir = unique_dir("policy-report");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(move |request: &DaemonRequest| {
            assert_eq!(request.action, "settings.set-policy");
            *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
            success(request, policy_defaults())
        })
    };
    let _server = serve(&dir, responder);

    let text = execute(Command::Policy { command: None }, &dir)
        .await
        .unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0][2..25].trim_end(), "Sandbox mode");
    assert_eq!(&lines[0][25..], "Workspace-write");
    assert_eq!(&lines[1][25..], "On request");
    assert_eq!(&lines[2][25..], "User");
    assert_eq!(
        lines[6],
        "\u{b7} Set the account seed with: openbutler policy set --sandbox read-only"
    );
    assert_eq!(lines.len(), 7);
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({}))),
        "a bare call carries nothing beyond this client's identity"
    );
}

#[tokio::test]
async fn policy_set_axes_writes_the_account_seed() {
    let dir = unique_dir("policy-set-seed");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(move |request: &DaemonRequest| {
            assert_eq!(request.action, "runtime.save-policy");
            *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
            success(request, json!({ "sentence": "Saved the account seed." }))
        })
    };
    let _server = serve(&dir, responder);

    let mut set = empty_policy_set();
    set.sandbox = Some("read-only".to_owned());
    set.approval_granular = vec!["rules=false".to_owned(), "mcp=false".to_owned()];
    set.reviewer = Some("auto-review".to_owned());
    let text = execute(policy_set_command(set), &dir).await.unwrap();
    assert_eq!(text, "Saved the account seed.");
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({
            "sandboxMode": "read-only",
            "approvalPolicy": { "granular": {
                "sandboxApproval": true, "rules": false, "mcp": false,
                "requestPermissions": true, "skillScripts": true
            } },
            "approvalsReviewer": "auto-review"
        })))
    );
}

#[tokio::test]
async fn policy_set_with_a_session_stamps_that_session() {
    let dir = unique_dir("policy-set-session");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(move |request: &DaemonRequest| {
            assert_eq!(request.action, "session.set-policy");
            *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
            success(
                request,
                json!({
                    "lines": [
                        { "tone": "success", "text": "Stamped ses-1: danger-full-access, never, user." }
                    ]
                }),
            )
        })
    };
    let _server = serve(&dir, responder);

    let mut set = empty_policy_set();
    set.session = Some("ses-1".to_owned());
    set.sandbox = Some("danger-full-access".to_owned());
    set.approval = Some("never".to_owned());
    let text = execute(policy_set_command(set), &dir).await.unwrap();
    assert_eq!(
        text,
        "\u{2714} Stamped ses-1: danger-full-access, never, user."
    );
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({
            "sessionId": "ses-1",
            "sandboxMode": "danger-full-access",
            "approvalPolicy": "never"
        })))
    );
}

#[tokio::test]
async fn policy_set_with_timeouts_writes_the_host_seed() {
    let dir = unique_dir("policy-set-host");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(move |request: &DaemonRequest| {
            assert_eq!(request.action, "settings.set-policy");
            *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
            success(
                request,
                json!({
                    "lines": [
                        { "tone": "success", "text": "Auto-review timeout set to 45 seconds." },
                        { "tone": "success", "text": "Review model set to mock/model-x." }
                    ]
                }),
            )
        })
    };
    let _server = serve(&dir, responder);

    let mut set = empty_policy_set();
    set.review_timeout = Some(45);
    set.approval_timeout = Some(30);
    set.review_model = Some("mock/model-x".to_owned());
    let text = execute(policy_set_command(set), &dir).await.unwrap();
    assert_eq!(
        text,
        "\u{2714} Auto-review timeout set to 45 seconds.\n\u{2714} Review model set to mock/model-x."
    );
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({
            "reviewTimeoutSeconds": 45,
            "approvalTimeoutSeconds": 30,
            "reviewModel": "mock/model-x"
        })))
    );
}

#[tokio::test]
async fn policy_surfaces_the_daemons_refusal() {
    let dir = unique_dir("policy-refusal");
    let responder: Responder = Arc::new(|request: &DaemonRequest| DaemonResponse::Failure {
        version: DAEMON_PROTOCOL_VERSION,
        id: request.id.clone(),
        ok: false,
        error: "--review-timeout must be a whole number of seconds between 5 and 600.".to_owned(),
    });
    let _server = serve(&dir, responder);

    let mut set = empty_policy_set();
    set.review_timeout = Some(4);
    let error = execute(policy_set_command(set), &dir).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "--review-timeout must be a whole number of seconds between 5 and 600."
    );
}

// --------------------------------------------------- rules

#[tokio::test]
async fn rules_bare_lists_through_the_daemon_lines() {
    let dir = unique_dir("rules-list");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(move |request: &DaemonRequest| {
            assert_eq!(request.action, "rules.manage");
            *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
            success(
                request,
                json!({
                    "lines": [
                        { "tone": "plain", "text": "rule-1  prompt  git status" }
                    ]
                }),
            )
        })
    };
    let _server = serve(&dir, responder);

    let text = execute(Command::Rules { command: None }, &dir)
        .await
        .unwrap();
    assert_eq!(text, "rule-1  prompt  git status");
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({ "command": "list" })))
    );
}

#[tokio::test]
async fn rules_add_sends_each_token_as_one_pattern_position() {
    let dir = unique_dir("rules-add");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(move |request: &DaemonRequest| {
            assert_eq!(request.action, "rules.manage");
            *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
            success(request, json!({ "sentence": "Rule rule-1 added." }))
        })
    };
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Rules {
            command: Some(RulesCommand::Add {
                decision: "forbidden".to_owned(),
                justification: Some("never force-push".to_owned()),
                account: None,
                tokens: vec!["git".to_owned(), "push".to_owned(), "-f".to_owned()],
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "Rule rule-1 added.");
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({
            "command": "add",
            "pattern": [["git"], ["push"], ["-f"]],
            "decision": "forbidden",
            "justification": "never force-push"
        })))
    );
}

#[tokio::test]
async fn rules_remove_sends_the_rule_id() {
    let dir = unique_dir("rules-remove");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(move |request: &DaemonRequest| {
            assert_eq!(request.action, "rules.manage");
            *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
            success(request, json!({ "sentence": "Rule rule-1 removed." }))
        })
    };
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Rules {
            command: Some(RulesCommand::Remove {
                rule_id: "rule-1".to_owned(),
                account: None,
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "Rule rule-1 removed.");
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(
            json!({ "command": "remove", "ruleId": "rule-1" })
        ))
    );
}

#[tokio::test]
async fn rules_list_records_answer_renders_the_stored_rows() {
    let dir = unique_dir("rules-records");
    let responder: Responder = Arc::new(|request: &DaemonRequest| {
        assert_eq!(request.action, "rules.manage");
        success(
            request,
            json!({
                "rules": [
                    { "id": "rule-1", "pattern": [["git"], ["status"]], "decision": "prompt" }
                ]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Rules {
            command: Some(RulesCommand::List { account: None }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "rule-1  prompt  git status");
}
// ------------------------------------------------------- events/actions (S3)

#[tokio::test]
async fn events_lists_the_daemons_rows_as_pretty_json() {
    let dir = unique_dir("events-list");
    let responder: Responder = Arc::new(|request: &DaemonRequest| match request.action.as_str() {
        "ledger.events" => success(
            request,
            json!([{ "eventId": "e1", "source": "timer", "status": "delivered" }]),
        ),
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Events { command: None }, &dir)
        .await
        .unwrap();
    // JSON.stringify(rows, null, 2): two-space indentation, key order kept.
    assert_eq!(
        text,
        "[\n  {\n    \"eventId\": \"e1\",\n    \"source\": \"timer\",\n    \"status\": \"delivered\"\n  }\n]"
    );
}

#[tokio::test]
async fn events_retry_sends_the_id_and_prints_the_answer() {
    let dir = unique_dir("events-retry");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(
            move |request: &DaemonRequest| match request.action.as_str() {
                "events.retry" => {
                    *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
                    success(request, json!({ "status": "pending" }))
                }
                other => panic!("unexpected action {other}"),
            },
        )
    };
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Events {
            command: Some(EventsCommand::Retry {
                event_id: "e1".to_owned(),
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "{\n  \"status\": \"pending\"\n}");
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({ "eventId": "e1" })))
    );
}

#[tokio::test]
async fn about_prints_the_hosts_screen() {
    let dir = unique_dir("about");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "about.report");
        success(
            request,
            json!({
                "lines": [
                    { "tone": "plain", "text": "" },
                    { "tone": "plain", "text": "\u{2500}\u{2500} OpenButler \u{2500}\u{2500}\u{2500}\u{2500}" },
                    { "tone": "plain", "text": "  Version                0.0.9" },
                    { "tone": "plain", "text": "  Host                   0.0.9 (pid 4242)" },
                    { "tone": "plain", "text": "" }
                ]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::About, &dir).await.unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0], "",
        "the screen opens with the section's blank line"
    );
    assert!(lines[1].starts_with("\u{2500}\u{2500} OpenButler "));
    assert_eq!(lines[2], "  Version                0.0.9");
    assert_eq!(lines[3], "  Host                   0.0.9 (pid 4242)");
    // The host's closing blank line: the rendered text ends with its newline.
    assert!(text.ends_with('\n'), "the screen ends blank: {text:?}");
}

// ----------------------------------------------------------------- skills

#[tokio::test]
async fn skills_renders_the_host_table() {
    let dir = unique_dir("skills-table");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "skills.list");
        assert!(request.payload.get("workspace").is_none());
        success(
            request,
            json!({
                "skills": [
                    {
                        "name": "alpha", "scope": "global",
                        "description": "A user skill.",
                        "filePath": "C:\\Users\\me\\.agents\\skills\\alpha\\SKILL.md"
                    },
                    {
                        "name": "beta", "scope": "global",
                        "description": "A user skill.",
                        "filePath": "C:\\Users\\me\\.agents\\skills\\beta\\SKILL.md"
                    }
                ],
                "roots": [],
                "lines": [
                    { "tone": "plain", "text": "  NAME   SCOPE      DESCRIPTION        SKILL FILE" },
                    { "tone": "plain", "text": "  \u{2500}\u{2500}\u{2500}\u{2500}  \u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}  \u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}  \u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}" },
                    { "tone": "plain", "text": "  alpha  global     A user skill.       C:\\Users\\me\\.agents\\skills\\alpha\\SKILL.md" },
                    { "tone": "plain", "text": "  beta   global     A user skill.       C:\\Users\\me\\.agents\\skills\\beta\\SKILL.md" }
                ]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Skills, &dir).await.unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("  NAME"), "{:?}", lines[0]);
    assert!(lines[0].contains("SCOPE") && lines[0].contains("SKILL FILE"));
    // The rule line, then the rows in the host's order.
    assert!(lines[1].contains('\u{2500}'), "{:?}", lines[1]);
    assert!(lines[2].contains("alpha") && lines[2].contains("global"));
    assert!(lines[3].contains("beta") && lines[3].contains("global"));
}

#[tokio::test]
async fn skills_without_a_skill_names_the_roots() {
    let dir = unique_dir("skills-empty");
    let responder: Responder = Arc::new(|request| {
        assert!(request.payload.get("workspace").is_none());
        success(
            request,
            json!({
                "skills": [],
                "roots": [
                    { "scope": "builtin", "path": "C:\\app\\skills" },
                    { "scope": "global", "path": "C:\\Users\\me\\.agents\\skills" }
                ],
                "lines": [
                    { "tone": "info", "text": "No Agent Skills found." },
                    { "tone": "plain", "text": "  builtin                C:\\app\\skills" },
                    { "tone": "plain", "text": "  global                 C:\\Users\\me\\.agents\\skills" },
                    { "tone": "info", "text": "Add a skill-name/SKILL.md with Agent Skills frontmatter." }
                ]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Skills, &dir).await.unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "\u{b7} No Agent Skills found.");
    assert_eq!(
        lines[1],
        format!("  {:<22} {}", "builtin", "C:\\app\\skills")
    );
    assert_eq!(
        lines[2],
        format!("  {:<22} {}", "global", "C:\\Users\\me\\.agents\\skills")
    );
    assert_eq!(
        lines[3],
        "\u{b7} Add a skill-name/SKILL.md with Agent Skills frontmatter."
    );
}

// ------------------------------------------------------------------- keys

#[tokio::test]
async fn backup_prints_the_hosts_composed_lines() {
    let dir = unique_dir("backup");
    let _server = serve(&dir, backup_responder());

    let text = execute(
        Command::Backup {
            command: None,
            json: false,
        },
        &dir,
    )
    .await
    .unwrap();
    assert!(
        text.contains("Backup written to /ob/backups/20261130-183000"),
        "{text}"
    );
    assert!(text.contains("Restore with the host stopped"), "{text}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn backup_json_carries_the_report() {
    let dir = unique_dir("backup-json");
    let _server = serve(&dir, backup_responder());

    let raw = execute(
        Command::Backup {
            command: None,
            json: true,
        },
        &dir,
    )
    .await
    .unwrap();
    let report: Value = serde_json::from_str(&raw).expect("a JSON report");
    assert_eq!(report["path"], json!("/ob/backups/20261130-183000"));
    assert_eq!(report["bytes"], json!(4096));
    assert_eq!(report["database"], json!("ok"));

    let _ = std::fs::remove_dir_all(&dir);
}

/// With a stored backend the snapshot belongs to that backend: the client
/// dials it and surfaces the dial's own failure - never a local spawn.
#[tokio::test]
async fn backup_targets_the_stored_backend() {
    let dir = unique_dir("backup-remote");
    let target =
        openbutler_protocol::BackendTarget::new("127.0.0.1", 1, "cli-test", "2026-12-01T00:00:00Z");
    let session = openbutler_client::remote::StoredSession {
        session_id: "ses-TEST".to_owned(),
        token: "obt_test".to_owned(),
        expires_at: "2099-01-01T00:00:00Z".to_owned(),
    };
    openbutler_client::remote::save(&dir, &target, &session).expect("store the backend");

    let error = execute(
        Command::Backup {
            command: None,
            json: false,
        },
        &dir,
    )
    .await
    .expect_err("nothing listens on 127.0.0.1:1");
    let text = error.to_string();
    assert!(
        !text.contains("daemon executable"),
        "the stored backend is the target, not a local spawn: {text}"
    );
    assert!(
        text.contains("127.0.0.1"),
        "the refusal names the dialled endpoint: {text}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn notifications_prints_the_hosts_lines_and_sends_the_filters() {
    let dir = unique_dir("notifications-list");
    let (responder, seen) = notifications_responder();
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Notifications {
            action: None,
            unread: true,
            limit: 5,
            kind: Some("update.available".to_owned()),
            json: false,
        },
        &dir,
    )
    .await
    .unwrap();

    // The host's count first, then its composed lines, verbatim.
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "3 unread", "{text}");
    assert_eq!(lines[1], "○ A new release exists  notif-aaaaaaaa", "{text}");
    assert_eq!(lines[2], "● Older notice  notif-bbbbbbbb", "{text}");

    // The filters travelled: the host decided, the client only asked.
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["action"], "notifications.list");
    assert_eq!(requests[0]["payload"]["limit"], json!(5));
    assert_eq!(requests[0]["payload"]["unreadOnly"], json!(true));
    assert_eq!(requests[0]["payload"]["kind"], json!("update.available"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn notifications_read_marks_and_prints_the_hosts_answer() {
    let dir = unique_dir("notifications-read");
    let (responder, seen) = notifications_responder();
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Notifications {
            action: Some(NotificationsCommand::Read {
                id: Some("notif-aaaaaaaa".to_owned()),
                all: false,
            }),
            unread: false,
            limit: 20,
            kind: None,
            json: false,
        },
        &dir,
    )
    .await
    .unwrap();

    let answer: Value = serde_json::from_str(&text).expect("the mark-read answer is JSON");
    assert_eq!(answer["marked"], 1);

    let requests = seen.lock().unwrap();
    assert_eq!(requests[0]["action"], "notifications.mark-read");
    assert_eq!(
        requests[0]["payload"]["notificationId"],
        json!("notif-aaaaaaaa")
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn log_prints_the_hosts_records_as_jsonl_and_sends_the_filters() {
    let dir = unique_dir("log-query");
    let (responder, seen) = log_responder();
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Log {
            set_level: None,
            level: Some("error".to_owned()),
            event: Some("door.first_event_timeout".to_owned()),
            session: Some("ses-CAFEBABE1".to_owned()),
            code: None,
            category: None,
            since: None,
            until: None,
            limit: 20,
            follow: false,
            oldest: false,
        },
        &dir,
    )
    .await
    .unwrap();

    // JSONL: one host-built record per line, all fields carried through.
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "{text}");
    let first: Value = serde_json::from_str(lines[0]).expect("line one is JSON");
    assert_eq!(first["eventid"], "log-aaaaaaaaaaaaaaaa");
    assert_eq!(first["extra"]["call"], "c-1", "extra stays structured");
    assert_eq!(first["session"], "ses-CAFEBABE1");
    let second: Value = serde_json::from_str(lines[1]).expect("line two is JSON");
    assert_eq!(second["event"], "host.started");

    // The filters travelled: the host decided, the client only asked.
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["action"], "logs.query");
    assert_eq!(requests[0]["payload"]["limit"], json!(20));
    assert_eq!(requests[0]["payload"]["level"], json!("error"));
    assert_eq!(
        requests[0]["payload"]["event"],
        json!("door.first_event_timeout")
    );
    assert_eq!(requests[0]["payload"]["session"], json!("ses-CAFEBABE1"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn log_set_level_prints_the_hosts_snapshot_and_its_payload() {
    let dir = unique_dir("log-set-level");
    let (responder, seen) = log_responder();
    let _server = serve(&dir, responder);

    let raw = execute(
        Command::Log {
            set_level: Some("trace".to_owned()),
            level: None,
            event: None,
            session: None,
            code: None,
            category: Some("door".to_owned()),
            since: None,
            until: None,
            limit: 20,
            follow: false,
            oldest: false,
        },
        &dir,
    )
    .await
    .unwrap();
    let snapshot: Value = serde_json::from_str(&raw).expect("the snapshot is JSON");
    assert_eq!(snapshot["level"], "debug");
    assert_eq!(snapshot["categories"]["door"], "trace");

    let requests = seen.lock().unwrap();
    assert_eq!(requests[0]["action"], "logs.set-level");
    assert_eq!(requests[0]["payload"]["level"], json!("trace"));
    assert_eq!(requests[0]["payload"]["category"], json!("door"));
    assert!(
        requests[0]["payload"].get("limit").is_none(),
        "a level change is not a query"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn log_follow_polls_until_the_host_goes_away() {
    let dir = unique_dir("log-follow");
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls_in = std::sync::Arc::clone(&calls);
    let responder: Responder = Arc::new(move |request: &DaemonRequest| {
        let nth = calls_in.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if nth >= 2 {
            // The host went away: the command must end with its error,
            // not spin forever on a dead pipe.
            return DaemonResponse::Failure {
                version: openbutler_protocol::DAEMON_PROTOCOL_VERSION,
                id: request.id.clone(),
                ok: false,
                error: "The background host is not running.".to_owned(),
            };
        }
        success(
            request,
            json!({
                "records": [{
                    "schema": 1,
                    "event": "host.started",
                    "eventid": "log-follow00000001",
                    "ts": "2026-11-30T19:00:00.000Z",
                    "level": "info",
                    "title": "host.started",
                    "description": "started",
                    "code": "",
                    "category": "host",
                    "source": "daemon"
                }]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let error = execute(
        Command::Log {
            set_level: None,
            level: None,
            event: None,
            session: None,
            code: None,
            category: None,
            since: None,
            until: None,
            limit: 20,
            follow: true,
            oldest: false,
        },
        &dir,
    )
    .await
    .expect_err("a dead host must end the follow loop");
    assert!(error.to_string().contains("not running"), "{error}");
    assert!(
        calls.load(std::sync::atomic::Ordering::Relaxed) >= 3,
        "the loop must have polled at least twice before failing"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn audit_prints_jsonl_and_maps_action_to_the_event_filter() {
    let dir = unique_dir("audit-query");
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let seen_in = std::sync::Arc::clone(&seen);
    let responder: Responder = Arc::new(move |request: &DaemonRequest| {
        seen_in
            .lock()
            .unwrap()
            .push(json!({ "action": request.action, "payload": request.payload }));
        match request.action.as_str() {
            "audit.query" => success(
                request,
                json!({
                    "records": [{
                        "schema": 1,
                        "eventid": "log-audit0000000001",
                        "ts": "2026-11-30T20:00:00.000Z",
                        "event": "audit.key_changed",
                        "actor": "dev-ABCDEF123",
                        "target": "openai",
                        "result": "ok",
                        "code": "",
                        "source": "tcp",
                        "prev": "0000000000000000000000000000000000000000000000000000000000000000",
                        "hash": "abc123"
                    }]
                }),
            ),
            other => panic!("unexpected action {other}"),
        }
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Audit {
            action: Some("audit.key_changed".to_owned()),
            actor: Some("dev-ABCDEF123".to_owned()),
            result: None,
            since: None,
            until: None,
            limit: 20,
            oldest: false,
        },
        &dir,
    )
    .await
    .unwrap();

    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 1, "{text}");
    let record: Value = serde_json::from_str(lines[0]).expect("JSONL line");
    assert_eq!(record["event"], "audit.key_changed");
    assert_eq!(record["hash"], "abc123", "the chain link travels intact");

    // The wire: --action maps to the payload's event field (the envelope
    // already claims `action`), --actor rides along.
    let requests = seen.lock().unwrap();
    assert_eq!(requests[0]["action"], "audit.query");
    assert_eq!(requests[0]["payload"]["event"], json!("audit.key_changed"));
    assert_eq!(requests[0]["payload"]["actor"], json!("dev-ABCDEF123"));
    assert_eq!(requests[0]["payload"]["limit"], json!(20));

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn audit_refusals_surface_as_the_hosts_sentence() {
    let dir = unique_dir("audit-refusal");
    let responder: Responder = Arc::new(|request: &DaemonRequest| match request.action.as_str() {
        "audit.query" => DaemonResponse::Failure {
            version: openbutler_protocol::DAEMON_PROTOCOL_VERSION,
            id: request.id.clone(),
            ok: false,
            error: "limit must be a whole number between 1 and 1000.".to_owned(),
        },
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);

    let error = execute(
        Command::Audit {
            action: None,
            actor: None,
            result: None,
            since: None,
            until: None,
            limit: 0,
            oldest: false,
        },
        &dir,
    )
    .await
    .expect_err("the host refuses a bad limit");
    assert!(
        error
            .to_string()
            .contains("whole number between 1 and 1000"),
        "{error}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
