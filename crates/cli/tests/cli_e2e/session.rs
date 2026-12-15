use super::*;

#[tokio::test]
async fn sessions_renders_full_ids_models_and_the_running_marker() {
    let dir = unique_dir("sessions");
    let rows = json!([
        {
            "id": "sess-alpha", "title": "Alpha chat", "preview": "hi",
            "updatedAt": "2026-11-22T03:00:00Z",
            "providerId": "mock", "modelId": "demo", "running": true
        },
        {
            "id": "sess-beta", "title": "Beta chat", "preview": "yo",
            "updatedAt": "2026-11-21T22:00:00Z",
            "providerId": "openai", "modelId": "gpt-x"
        }
    ]);
    let responder: Responder = Arc::new(move |request| {
        assert_eq!(request.action, "session.list");
        success(
            request,
            json!({
                "sessions": rows.clone(),
                "lines": [
                    { "tone": "plain", "text": "sess-alpha  2026-11-22T03:00:00Z  mock/demo [running]  Alpha chat" },
                    { "tone": "plain", "text": "sess-beta  2026-11-21T22:00:00Z  openai/gpt-x  Beta chat" }
                ]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Sessions { command: None }, &dir)
        .await
        .unwrap();
    assert_eq!(
        text,
        "sess-alpha  2026-11-22T03:00:00Z  mock/demo [running]  Alpha chat\n\
         sess-beta  2026-11-21T22:00:00Z  openai/gpt-x  Beta chat"
    );
}

#[tokio::test]
async fn an_empty_session_list_says_so() {
    let dir = unique_dir("sessions-empty");
    let responder: Responder = Arc::new(|request| {
        success(
            request,
            json!({
                "sessions": [],
                "lines": [{ "tone": "plain", "text": "No sessions." }]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Sessions { command: None }, &dir)
        .await
        .unwrap();
    assert_eq!(text, "No sessions.");
}

#[tokio::test]
async fn a_run_streams_the_answer_and_exits_cleanly() {
    let dir = unique_dir("run-stream");
    let steps = vec![
        Step {
            action: "attach",
            result: attach_fixture(),
            error: None,
            events: vec![busy_event()],
        },
        Step {
            action: "session.send",
            result: json!({ "accepted": true }),
            error: None,
            events: vec![
                reasoning_event(&["the user", " wants", " a hello"]),
                patch_event(true, &["Hel", "lo"]),
                patch_event(false, &[]),
            ],
        },
    ];
    let _server = serve_steps(&dir, steps);

    let mut out = Vec::new();
    let mut err = Vec::new();
    openbutler_cli::commands::run::run(
        &dir,
        openbutler_cli::commands::run::RunOptions::new("say hello"),
        &mut out,
        &mut err,
    )
    .await
    .unwrap();

    assert_eq!(String::from_utf8_lossy(&out), "Hello\n");
    assert!(
        err.is_empty(),
        "stderr stays quiet: {}",
        String::from_utf8_lossy(&err)
    );
}

#[tokio::test]
async fn a_headless_run_never_answers_an_approval_and_the_host_times_out() {
    let dir = unique_dir("run-approval");
    // The host publishes the pending approval in a run-state patch; a
    // run without a terminal sends no answer at all - neither yes nor
    // no - and the host's own timeout settles the turn.
    let mut asking = patch_event(false, &[]);
    {
        let patch = asking
            .get_mut("patch")
            .expect("the patch event carries its patch");
        patch["busy"] = json!(true);
        patch["runningTurnId"] = json!("turn-1");
        patch["pendingApprovalId"] = json!("apv-1");
        patch["pendingApproval"] = json!({
            "requestId": "call-1",
            "providerId": "host",
            "name": "shell",
            "input": { "command": "echo hi" },
            "effect": {
                "change": "execute",
                "data": "local",
                "network": "none",
                "reversible": "full",
                "outbound": "none"
            }
        });
    }
    // The host times out on its own: the denial rides the next patch.
    let settled = patch_event(false, &[]);
    let steps = vec![
        Step {
            action: "attach",
            result: attach_fixture(),
            error: None,
            events: vec![busy_event()],
        },
        Step {
            action: "session.send",
            result: json!({ "accepted": true }),
            error: None,
            events: vec![asking, settled],
        },
    ];
    let _server = serve_steps(&dir, steps);

    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut options = openbutler_cli::commands::run::RunOptions::new("run something");
    options.start_timeout = Duration::from_secs(30);
    openbutler_cli::commands::run::run(&dir, options, &mut out, &mut err)
        .await
        .expect("the turn settles without this client's answer");

    let stderr = String::from_utf8_lossy(&err);
    assert!(
        stderr.contains("needs approval") && stderr.contains("no terminal"),
        "the headless prompt says it is not answering: {stderr}"
    );
}

#[tokio::test]
async fn a_run_prints_an_appended_answer_row_and_its_continuation() {
    let dir = unique_dir("run-append");
    let steps = vec![
        Step {
            action: "attach",
            result: attach_fixture(),
            error: None,
            events: vec![busy_event()],
        },
        Step {
            action: "session.send",
            result: json!({ "accepted": true }),
            error: None,
            events: vec![
                // The answer's opening row arrives whole, after the reasoning
                // row it follows — the shape the host sends when the reasoning
                // block's duration is stamped in the same publish.
                append_event(vec![
                    serde_json::from_value(json!({ "kind": "user", "at": 1, "text": "say hello" }))
                        .unwrap(),
                    serde_json::from_value(json!({
                        "kind": "reasoning", "at": 2, "turnId": "t",
                        "text": "the user wants a hello"
                    }))
                    .unwrap(),
                    serde_json::from_value(
                        json!({ "kind": "assistant", "at": 3, "turnId": "t", "text": "after" }),
                    )
                    .unwrap(),
                ]),
                grow_event(2, "noon"),
                patch_event(false, &[]),
            ],
        },
    ];
    let _server = serve_steps(&dir, steps);

    let mut out = Vec::new();
    let mut err = Vec::new();
    openbutler_cli::commands::run::run(
        &dir,
        openbutler_cli::commands::run::RunOptions::new("say hello"),
        &mut out,
        &mut err,
    )
    .await
    .unwrap();

    // The appended row and its continuation are one word: a client that only
    // printed continuations would show "noon".
    assert_eq!(String::from_utf8_lossy(&out), "afternoon\n");
    assert!(
        err.is_empty(),
        "stderr stays quiet: {}",
        String::from_utf8_lossy(&err)
    );
}

#[tokio::test]
async fn a_run_prints_only_the_answer_when_the_turn_uses_a_tool() {
    let dir = unique_dir("run-tool-quiet");
    let steps = vec![
        Step {
            action: "attach",
            result: attach_fixture(),
            error: None,
            events: vec![busy_event()],
        },
        Step {
            action: "session.send",
            result: json!({ "accepted": true }),
            error: None,
            events: vec![
                // A preamble entry, then the tool row and its result: the row
                // belongs to the transcript, not to the one-shot lane's output.
                append_event(vec![
                    serde_json::from_value(json!({
                        "kind": "assistant", "at": 1, "turnId": "t",
                        "text": "I'll check the installed Docker tooling."
                    }))
                    .unwrap(),
                ]),
                append_event(vec![
                    serde_json::from_value(json!({
                        "kind": "tool", "at": 2, "turnId": "t",
                        "tool": "shell", "running": false,
                        "result": "/usr/bin/docker\nDocker version 29.8.2"
                    }))
                    .unwrap(),
                ]),
                append_event(vec![
                    serde_json::from_value(json!({
                        "kind": "assistant", "at": 3, "turnId": "t",
                        "text": "Docker is installed."
                    }))
                    .unwrap(),
                ]),
                patch_event(false, &[]),
            ],
        },
    ];
    let _server = serve_steps(&dir, steps);

    let mut out = Vec::new();
    let mut err = Vec::new();
    openbutler_cli::commands::run::run(
        &dir,
        openbutler_cli::commands::run::RunOptions::new("is docker installed?"),
        &mut out,
        &mut err,
    )
    .await
    .unwrap();

    assert_eq!(
        String::from_utf8_lossy(&out),
        "I'll check the installed Docker tooling.\nDocker is installed.\n"
    );
    assert!(
        err.is_empty(),
        "stderr stays quiet: {}",
        String::from_utf8_lossy(&err)
    );
}

#[tokio::test]
async fn a_run_sends_one_message_object_and_surfaces_a_refusal() {
    let dir = unique_dir("run-refusal");
    let responder: Responder = Arc::new(|request: &DaemonRequest| match request.action.as_str() {
        "attach" => success(request, attach_fixture()),
        "session.send" => {
            // The daemon's parser reads one message object; a flat text
            // field is the wrong wire shape and would be refused there.
            assert!(
                request.payload.get("text").is_none(),
                "flat text must not be sent"
            );
            let message = request.payload.get("message").expect("message object");
            assert_eq!(message["text"], "say hello");
            assert_eq!(message["images"], json!([]));
            DaemonResponse::Failure {
                version: DAEMON_PROTOCOL_VERSION,
                id: request.id.clone(),
                ok: false,
                error: "the daemon refused the message".to_owned(),
            }
        }
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let error = openbutler_cli::commands::run::run(
        &dir,
        openbutler_cli::commands::run::RunOptions::new("say hello"),
        &mut out,
        &mut err,
    )
    .await
    .expect_err("a refusal must not look like a start");
    assert!(
        error.to_string().contains("the daemon refused the message"),
        "{error}"
    );
}

#[tokio::test]
async fn a_stalled_run_stops_with_the_source_sentence() {
    let dir = unique_dir("run-stall");
    let steps = vec![
        Step {
            action: "attach",
            result: attach_fixture(),
            error: None,
            events: vec![busy_event()],
        },
        Step {
            action: "session.send",
            result: json!({ "accepted": true }),
            error: None,
            events: vec![patch_event(true, &["started"])],
        },
        // The stall path stops the run before leaving.
        Step {
            action: "session.stop",
            result: json!(true),
            error: None,
            events: Vec::new(),
        },
    ];
    let _server = serve_steps(&dir, steps);

    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut options = openbutler_cli::commands::run::RunOptions::new("never settles");
    options.start_timeout = Duration::from_secs(30);
    options.idle_timeout = Duration::from_millis(150);
    let error = openbutler_cli::commands::run::run(&dir, options, &mut out, &mut err)
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "One-shot run stopped: no session progress was reported for 10 minutes."
    );
    assert_eq!(String::from_utf8_lossy(&out), "started");
}

#[tokio::test]
async fn a_run_that_never_starts_fails_with_the_start_sentence() {
    let dir = unique_dir("run-nostart");
    let steps = vec![
        Step {
            action: "attach",
            result: attach_fixture(),
            error: None,
            events: vec![busy_event()],
        },
        Step {
            action: "session.send",
            result: json!({ "accepted": true }),
            error: None,
            events: Vec::new(),
        },
        Step {
            action: "session.stop",
            result: json!(true),
            error: None,
            events: Vec::new(),
        },
    ];
    let _server = serve_steps(&dir, steps);

    let mut out = Vec::new();
    let mut err = Vec::new();
    let mut options = openbutler_cli::commands::run::RunOptions::new("never busy");
    options.start_timeout = Duration::from_millis(150);
    let error = openbutler_cli::commands::run::run(&dir, options, &mut out, &mut err)
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "The background host did not start the one-shot run."
    );
}

// ------------------------------------------------- daemon lifecycle (S3)

#[tokio::test]
async fn prune_previews_with_the_source_lines() {
    let dir = unique_dir("events-prune-preview");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(
            move |request: &DaemonRequest| match request.action.as_str() {
                "ledger.prune" => {
                    *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
                    success(
                        request,
                        json!({ "events": 2, "actions": 1, "transitions": 3, "lines": [
                            { "tone": "plain", "text": "  2 event(s), 1 action(s), 3 transition(s)" },
                            { "tone": "info", "text": "Nothing was deleted; re-run with --yes to delete these 6 record(s)." }
                        ] }),
                    )
                }
                other => panic!("unexpected action {other}"),
            },
        )
    };
    let _server = serve(&dir, responder);

    let preview = execute(
        Command::Events {
            command: Some(EventsCommand::Prune {
                older_than: "30d".to_owned(),
                yes: false,
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    let lines: Vec<&str> = preview.lines().collect();
    assert_eq!(lines[0], "  2 event(s), 1 action(s), 3 transition(s)");
    assert_eq!(
        lines[1],
        "\u{b7} Nothing was deleted; re-run with --yes to delete these 6 record(s)."
    );
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({
            "kind": "events",
            "olderThan": "30d",
            "apply": false
        })))
    );
}

#[tokio::test]
async fn prune_applies_with_the_success_line() {
    let dir = unique_dir("events-prune-apply");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(
            move |request: &DaemonRequest| match request.action.as_str() {
                "ledger.prune" => {
                    *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
                    success(
                        request,
                        json!({ "events": 0, "actions": 4, "transitions": 2, "lines": [
                            { "tone": "plain", "text": "  0 event(s), 4 action(s), 2 transition(s)" },
                            { "tone": "success", "text": "Pruned 6 record(s)." }
                        ] }),
                    )
                }
                other => panic!("unexpected action {other}"),
            },
        )
    };
    let _server = serve(&dir, responder);

    let applied = execute(
        Command::Actions {
            command: Some(ActionsCommand::Prune {
                older_than: "30d".to_owned(),
                yes: true,
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    let lines: Vec<&str> = applied.lines().collect();
    assert_eq!(lines[0], "  0 event(s), 4 action(s), 2 transition(s)");
    assert_eq!(lines[1], "\u{2714} Pruned 6 record(s).");
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({
            "kind": "actions",
            "olderThan": "30d",
            "apply": true
        })))
    );
}

#[tokio::test]
async fn prune_with_nothing_to_delete_says_so() {
    let dir = unique_dir("events-prune-empty");
    let responder: Responder = Arc::new(|request: &DaemonRequest| match request.action.as_str() {
        "ledger.prune" => success(
            request,
            json!({ "events": 0, "actions": 0, "transitions": 0, "lines": [
                { "tone": "info", "text": "No actions records are older than 12h; nothing to prune." }
            ] }),
        ),
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Actions {
            command: Some(ActionsCommand::Prune {
                older_than: "12h".to_owned(),
                yes: false,
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(
        text,
        "\u{b7} No actions records are older than 12h; nothing to prune."
    );
}

// ---------------------------------------------------------------- about

#[tokio::test]
async fn sessions_prune_previews_the_host_lines() {
    let dir = unique_dir("sessions-prune-preview");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(
            move |request: &DaemonRequest| match request.action.as_str() {
                "sessions.prune" => {
                    *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
                    success(
                        request,
                        json!({
                            "count": 1,
                            "totalBytes": 1024,
                            "lines": [
                                { "tone": "plain", "text": "  2020-01-02  ses-111111111  1.0 KB" },
                                { "tone": "info", "text": "1 session file(s), 1.0 KB total. Nothing was deleted; re-run with --yes to delete them." }
                            ]
                        }),
                    )
                }
                other => panic!("unexpected action {other}"),
            },
        )
    };
    let _server = serve(&dir, responder);

    let preview = execute(
        Command::Sessions {
            command: Some(SessionsCommand::Prune {
                older_than: "30d".to_owned(),
                yes: false,
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    let lines: Vec<&str> = preview.lines().collect();
    assert_eq!(lines[0], "  2020-01-02  ses-111111111  1.0 KB");
    assert_eq!(
        lines[1],
        "\u{b7} 1 session file(s), 1.0 KB total. Nothing was deleted; re-run with --yes to delete them."
    );
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({ "olderThan": "30d", "apply": false })))
    );
}

#[tokio::test]
async fn sessions_prune_applies_with_the_success_line() {
    let dir = unique_dir("sessions-prune-apply");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(
            move |request: &DaemonRequest| match request.action.as_str() {
                "sessions.prune" => {
                    *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
                    success(
                        request,
                        json!({
                            "count": 1,
                            "totalBytes": 1024,
                            "deleted": 1,
                            "failed": 0,
                            "lines": [
                                { "tone": "plain", "text": "  2020-01-02  ses-111111111  1.0 KB" },
                                { "tone": "success", "text": "Deleted 1 session file(s) (1.0 KB)." }
                            ]
                        }),
                    )
                }
                other => panic!("unexpected action {other}"),
            },
        )
    };
    let _server = serve(&dir, responder);

    let output = execute(
        Command::Sessions {
            command: Some(SessionsCommand::Prune {
                older_than: "30d".to_owned(),
                yes: true,
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(
        output.lines().last().unwrap(),
        "\u{2714} Deleted 1 session file(s) (1.0 KB)."
    );
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({ "olderThan": "30d", "apply": true })))
    );
}

#[tokio::test]
async fn sessions_prune_keeps_the_duration_refusal_verbatim() {
    let dir = unique_dir("sessions-prune-refusal");
    let responder: Responder = Arc::new(|request: &DaemonRequest| match request.action.as_str() {
        "sessions.prune" => DaemonResponse::Failure {
            version: DAEMON_PROTOCOL_VERSION,
            id: request.id.clone(),
            ok: false,
            error: "Invalid duration \"3x\". Use a value like 30d, 12h, 90m, or 2w.".to_owned(),
        },
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);

    let error = execute(
        Command::Sessions {
            command: Some(SessionsCommand::Prune {
                older_than: "3x".to_owned(),
                yes: false,
            }),
        },
        &dir,
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Invalid duration \"3x\". Use a value like 30d, 12h, 90m, or 2w."
    );
}

#[test]
fn sessions_prune_needs_the_window() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_openbutler"))
        .args(["sessions", "prune"])
        .output()
        .expect("spawn the binary");
    assert_eq!(
        output.status.code(),
        Some(2),
        "a usage error is exit class 2"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--older-than"), "{stderr}");
}

#[tokio::test]
async fn approve_lists_the_hosts_dials() {
    let dir = unique_dir("approve-list");
    let seen: Arc<std::sync::Mutex<Option<Value>>> = Arc::new(std::sync::Mutex::new(None));
    let captured = seen.clone();
    let responder: Responder = Arc::new(move |request: &DaemonRequest| {
        match request.action.as_str() {
            "auto_review.approve" => {
                *captured.lock().unwrap() = Some(Value::Object(request.payload.clone()));
                success(
                    request,
                    json!({ "lines": [
                        { "tone": "plain", "text": "\u{2500}\u{2500} Recent auto-review denials \u{2500}\u{2500}" },
                        { "tone": "plain", "text": "  #  TOOL" },
                        { "tone": "info", "text": "Approve one with `openbutler approve <n>`." }
                    ] }),
                )
            }
            other => panic!("unexpected action {other}"),
        }
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Approve { index: None }, &dir)
        .await
        .unwrap();
    assert_eq!(
        text,
        "\u{2500}\u{2500} Recent auto-review denials \u{2500}\u{2500}\n  #  TOOL\n\u{b7} Approve one with `openbutler approve <n>`."
    );
    assert_eq!(seen.lock().unwrap().clone(), Some(with_identity(json!({}))));
}

#[tokio::test]
async fn approve_sends_the_number_and_prints_the_hosts_answer() {
    let dir = unique_dir("approve-one");
    let seen: Arc<std::sync::Mutex<Option<Value>>> = Arc::new(std::sync::Mutex::new(None));
    let captured = seen.clone();
    let responder: Responder = Arc::new(move |request: &DaemonRequest| {
        match request.action.as_str() {
            "auto_review.approve" => {
                *captured.lock().unwrap() = Some(Value::Object(request.payload.clone()));
                success(
                    request,
                    json!({ "lines": [{ "tone": "success", "text": "Approved `execute_command` for one retry." }] }),
                )
            }
            other => panic!("unexpected action {other}"),
        }
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Approve { index: Some(1) }, &dir)
        .await
        .unwrap();
    assert_eq!(text, "\u{2714} Approved `execute_command` for one retry.");
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({ "index": 1 })))
    );
}

/// A search prints exactly the screen the host composed, and sends the
/// keywords and the paging knobs it was given - nothing else.
#[tokio::test]
async fn sessions_search_prints_the_host_screen() {
    let dir = unique_dir("sessions-search");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "session.search");
        assert_eq!(request.payload["query"], "quantum computing");
        assert_eq!(request.payload["limit"], 5);
        assert_eq!(request.payload["includeOutputs"], true);
        success(
            request,
            json!({
                "matches": [],
                "total": 0,
                "terms": ["quantum", "computing"],
                "dropped": [],
                "truncated": false,
                "lines": [
                    { "tone": "plain", "text": "Search \"quantum computing\" · 1 match · phrase · 44 ms" },
                    { "tone": "plain", "text": "ses-DEADBEEF1  1246  user       …[quantum] [computing] notes…" },
                    { "tone": "info", "text": "searched quantum, computing" }
                ]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Sessions {
            command: Some(SessionsCommand::Search {
                query: "quantum computing".to_owned(),
                limit: Some(5),
                offset: None,
                include_outputs: true,
                json: false,
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(
        text,
        "Search \"quantum computing\" · 1 match · phrase · 44 ms\n\
         ses-DEADBEEF1  1246  user       …[quantum] [computing] notes…\n\
         \u{00b7} searched quantum, computing"
    );
}

/// `--json` is for a caller that wants the data: the answer's fields travel
/// unchanged, and the screen is not printed in their place.
#[tokio::test]
async fn sessions_search_json_prints_the_raw_answer() {
    let dir = unique_dir("sessions-search-json");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "session.search");
        assert!(request.payload.get("limit").is_none());
        success(
            request,
            json!({
                "matches": [{
                    "sessionId": "ses-DEADBEEF1",
                    "entry": 12,
                    "kind": "user",
                    "snippet": "…[quantum] [computing]…",
                    "score": 8.31,
                    "tier": "phrase",
                    "title": "Quantum notes",
                    "updatedAt": "2026-11-20T18:04:11.512Z"
                }],
                "total": 1,
                "terms": ["quantum", "computing"],
                "dropped": ["the"],
                "truncated": false,
                "lines": [{ "tone": "plain", "text": "Search …" }]
            }),
        )
    });
    let _server = serve(&dir, responder);

    let text = execute(
        Command::Sessions {
            command: Some(SessionsCommand::Search {
                query: "quantum computing".to_owned(),
                limit: None,
                offset: None,
                include_outputs: false,
                json: true,
            }),
        },
        &dir,
    )
    .await
    .unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["matches"][0]["sessionId"], "ses-DEADBEEF1");
    assert_eq!(value["matches"][0]["tier"], "phrase");
    assert_eq!(value["dropped"], json!(["the"]));
    assert!(text.contains("\"snippet\""), "{text}");
}

#[tokio::test]
async fn a_run_with_workspace_sends_the_root_and_origin_in_attach() {
    let dir = unique_dir("run-workspace-flag");
    let workspace = dir.join("ws-folder");
    let expected_root = workspace.display().to_string();
    let responder: Responder =
        Arc::new(
            move |request: &DaemonRequest| match request.action.as_str() {
                "attach" => {
                    assert_eq!(
                        request.payload.get("workspaceRoot").and_then(Value::as_str),
                        Some(expected_root.as_str()),
                        "the declared workspace root travels on attach"
                    );
                    assert_eq!(
                        request.payload.get("newChatSession"),
                        Some(&json!(true)),
                        "a fresh chat still opens"
                    );
                    let origin = request
                        .payload
                        .get("originId")
                        .and_then(Value::as_str)
                        .expect("origin id rides along");
                    assert!(!origin.is_empty(), "origin id is the machine identity");
                    success(request, attach_fixture())
                }
                "session.send" => DaemonResponse::Failure {
                    version: DAEMON_PROTOCOL_VERSION,
                    id: request.id.clone(),
                    ok: false,
                    error: "stop after attach".to_owned(),
                },
                other => panic!("unexpected action {other}"),
            },
        );
    let _server = serve(&dir, responder);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let options = openbutler_cli::commands::run::RunOptions {
        workspace_root: Some(workspace),
        ..openbutler_cli::commands::run::RunOptions::new("say hello")
    };
    let error = openbutler_cli::commands::run::run(&dir, options, &mut out, &mut err)
        .await
        .expect_err("the refusal ends the run after attach");
    assert!(error.to_string().contains("stop after attach"), "{error}");
}

#[tokio::test]
async fn a_run_with_a_provider_pair_stamps_it_on_the_fresh_chat() {
    let dir = unique_dir("run-pair-flag");
    let responder: Responder = Arc::new(|request: &DaemonRequest| match request.action.as_str() {
        "attach" => {
            assert_eq!(
                request.payload.get("providerId").and_then(Value::as_str),
                Some("vercel"),
                "the pair's provider travels on attach"
            );
            assert_eq!(
                request.payload.get("modelId").and_then(Value::as_str),
                Some("mimo-v2.6-flash"),
                "the pair's model travels on attach"
            );
            assert_eq!(request.payload.get("newChatSession"), Some(&json!(true)));
            assert!(
                request.payload.get("workspaceRoot").is_none(),
                "the pair alone declares no workspace"
            );
            success(request, attach_fixture())
        }
        "session.send" => DaemonResponse::Failure {
            version: DAEMON_PROTOCOL_VERSION,
            id: request.id.clone(),
            ok: false,
            error: "stop after attach".to_owned(),
        },
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let options = openbutler_cli::commands::run::RunOptions {
        provider_id: Some("vercel".to_owned()),
        model_id: Some("mimo-v2.6-flash".to_owned()),
        ..openbutler_cli::commands::run::RunOptions::new("say hello")
    };
    let error = openbutler_cli::commands::run::run(&dir, options, &mut out, &mut err)
        .await
        .expect_err("the refusal ends the run after attach");
    assert!(error.to_string().contains("stop after attach"), "{error}");
}

#[tokio::test]
async fn a_run_with_session_attaches_the_existing_chat_without_a_root() {
    let dir = unique_dir("run-session-flag");
    let responder: Responder = Arc::new(|request: &DaemonRequest| match request.action.as_str() {
        "attach" => {
            assert_eq!(
                request.payload.get("chatSessionId").and_then(Value::as_str),
                Some("ses-existing"),
                "the named session attaches"
            );
            assert!(
                request.payload.get("newChatSession").is_none(),
                "no fresh chat opens beside the named one"
            );
            assert!(
                request.payload.get("workspaceRoot").is_none(),
                "the session's own bound workspace applies, not a new root"
            );
            assert!(
                request.payload.get("providerId").is_none()
                    && request.payload.get("modelId").is_none(),
                "a continued session keeps its own stamped pair"
            );
            success(request, attach_fixture())
        }
        "session.send" => DaemonResponse::Failure {
            version: DAEMON_PROTOCOL_VERSION,
            id: request.id.clone(),
            ok: false,
            error: "stop after attach".to_owned(),
        },
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let options = openbutler_cli::commands::run::RunOptions {
        session_id: Some("ses-existing".to_owned()),
        ..openbutler_cli::commands::run::RunOptions::new("say hello")
    };
    let error = openbutler_cli::commands::run::run(&dir, options, &mut out, &mut err)
        .await
        .expect_err("the refusal ends the run after attach");
    assert!(error.to_string().contains("stop after attach"), "{error}");
}

#[tokio::test]
async fn a_plain_run_sends_no_workspace_root() {
    let dir = unique_dir("run-plain-attach");
    let responder: Responder = Arc::new(|request: &DaemonRequest| match request.action.as_str() {
        "attach" => {
            assert!(
                request.payload.get("workspaceRoot").is_none(),
                "the default run declares no workspace"
            );
            assert!(
                request.payload.get("providerId").is_none()
                    && request.payload.get("modelId").is_none(),
                "the default run stamps no pair: there is no default to fall back to"
            );
            assert!(
                request.payload.get("sandboxMode").is_none()
                    && request.payload.get("approvalPolicy").is_none()
                    && request.payload.get("approvalsReviewer").is_none(),
                "the default run stamps no policy axes: the seeds resolve daemon-side"
            );
            assert_eq!(request.payload.get("newChatSession"), Some(&json!(true)));
            success(request, attach_fixture())
        }
        "session.send" => DaemonResponse::Failure {
            version: DAEMON_PROTOCOL_VERSION,
            id: request.id.clone(),
            ok: false,
            error: "stop after attach".to_owned(),
        },
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let error = openbutler_cli::commands::run::run(
        &dir,
        openbutler_cli::commands::run::RunOptions::new("say hello"),
        &mut out,
        &mut err,
    )
    .await
    .expect_err("the refusal ends the run after attach");
    assert!(error.to_string().contains("stop after attach"), "{error}");
}

#[tokio::test]
async fn a_run_with_policy_axes_stamps_them_on_the_fresh_chat() {
    let dir = unique_dir("run-policy-fresh");
    let responder: Responder = Arc::new(|request: &DaemonRequest| match request.action.as_str() {
        "attach" => {
            assert_eq!(
                request.payload.get("sandboxMode").and_then(Value::as_str),
                Some("read-only"),
                "the sandbox axis travels on attach"
            );
            assert_eq!(
                request.payload.get("approvalPolicy"),
                Some(&json!({ "granular": {
                    "sandboxApproval": true, "rules": false, "mcp": true,
                    "requestPermissions": true, "skillScripts": true
                } })),
                "the granular object travels whole"
            );
            assert_eq!(
                request
                    .payload
                    .get("approvalsReviewer")
                    .and_then(Value::as_str),
                Some("auto-review")
            );
            assert_eq!(request.payload.get("newChatSession"), Some(&json!(true)));
            success(request, attach_fixture())
        }
        "session.send" => DaemonResponse::Failure {
            version: DAEMON_PROTOCOL_VERSION,
            id: request.id.clone(),
            ok: false,
            error: "stop after attach".to_owned(),
        },
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let options = openbutler_cli::commands::run::RunOptions {
        sandbox_mode: Some("read-only".to_owned()),
        approval_policy: Some(json!({ "granular": {
            "sandboxApproval": true, "rules": false, "mcp": true,
            "requestPermissions": true, "skillScripts": true
        } })),
        approvals_reviewer: Some("auto-review".to_owned()),
        ..openbutler_cli::commands::run::RunOptions::new("say hello")
    };
    let error = openbutler_cli::commands::run::run(&dir, options, &mut out, &mut err)
        .await
        .expect_err("the refusal ends the run after attach");
    assert!(error.to_string().contains("stop after attach"), "{error}");
}

#[tokio::test]
async fn a_run_with_policy_axes_updates_a_continued_sessions_stamp() {
    let dir = unique_dir("run-policy-continued");
    let responder: Responder = Arc::new(|request: &DaemonRequest| match request.action.as_str() {
        "attach" => {
            assert_eq!(
                request.payload.get("chatSessionId").and_then(Value::as_str),
                Some("ses-existing")
            );
            assert!(request.payload.get("newChatSession").is_none());
            assert_eq!(
                request.payload.get("sandboxMode").and_then(Value::as_str),
                Some("danger-full-access"),
                "the axes ride past the continued-session branch and update the stamp"
            );
            assert_eq!(
                request
                    .payload
                    .get("approvalPolicy")
                    .and_then(Value::as_str),
                Some("never")
            );
            success(request, attach_fixture())
        }
        "session.send" => DaemonResponse::Failure {
            version: DAEMON_PROTOCOL_VERSION,
            id: request.id.clone(),
            ok: false,
            error: "stop after attach".to_owned(),
        },
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);
    let mut out = Vec::new();
    let mut err = Vec::new();
    let options = openbutler_cli::commands::run::RunOptions {
        session_id: Some("ses-existing".to_owned()),
        sandbox_mode: Some("danger-full-access".to_owned()),
        approval_policy: Some(json!("never")),
        ..openbutler_cli::commands::run::RunOptions::new("say hello")
    };
    let error = openbutler_cli::commands::run::run(&dir, options, &mut out, &mut err)
        .await
        .expect_err("the refusal ends the run after attach");
    assert!(error.to_string().contains("stop after attach"), "{error}");
}

#[tokio::test]
async fn a_dispatched_yolo_run_presets_danger_and_never_on_attach() {
    let dir = unique_dir("run-yolo-dispatch");
    let responder: Responder = Arc::new(|request: &DaemonRequest| match request.action.as_str() {
        "attach" => {
            assert_eq!(
                request.payload.get("sandboxMode").and_then(Value::as_str),
                Some("danger-full-access"),
                "--yolo presets the sandbox axis at dispatch, the one helper both paths share"
            );
            assert_eq!(
                request
                    .payload
                    .get("approvalPolicy")
                    .and_then(Value::as_str),
                Some("never")
            );
            assert!(
                request.payload.get("approvalsReviewer").is_none(),
                "no reviewer flag, no reviewer axis"
            );
            success(request, attach_fixture())
        }
        "session.send" => DaemonResponse::Failure {
            version: DAEMON_PROTOCOL_VERSION,
            id: request.id.clone(),
            ok: false,
            error: "stop after attach".to_owned(),
        },
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);

    let error = execute(
        Command::Run {
            request: "say hello".to_owned(),
            workspace: None,
            session: None,
            provider: None,
            model: None,
            sandbox: None,
            approval: None,
            approval_granular: Vec::new(),
            reviewer: None,
            yolo: true,
        },
        &dir,
    )
    .await
    .expect_err("the refusal ends the run after attach");
    assert!(error.to_string().contains("stop after attach"), "{error}");
}
