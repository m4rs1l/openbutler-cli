use super::*;

/// Compatibility from facts: the client states the actions it knows in
/// its status request, and only the host composes the advice - this
/// client never prints an action-name dump of its own.
#[tokio::test]
async fn status_states_its_known_actions_and_prints_only_the_hosts_line() {
    let dir = unique_dir("status-parity");
    let seen: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let mirror = Arc::clone(&seen);
    let responder: Responder = Arc::new(move |request| {
        if request.action == "status" {
            mirror
                .lock()
                .unwrap()
                .push(serde_json::Value::Object(request.payload.clone()));
        }
        match request.action.as_str() {
            "status" => {
                let status = DaemonStatus {
                    capabilities: Vec::new(),
                    pid: 4242,
                    started_at: "2026-11-22T01:02:03Z".to_owned(),
                    connected_clients: 1,
                    schedules: None,
                    unresponsive: None,
                    entry: None,
                    build_id: Some(None),
                    lines: vec![
                        openbutler_protocol::ScreenLine::plain("build:         source"),
                        openbutler_protocol::ScreenLine::plain(
                            "This client is out of date: update it.",
                        ),
                    ],
                };
                success(request, serde_json::to_value(&status).unwrap())
            }
            "about.report" => success(
                request,
                json!({
                    "actions": [
                        { "action": "session.search", "capability": "sessions.read" }
                    ]
                }),
            ),
            other => panic!("unexpected action: {other}"),
        }
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Info { json: false }, &dir).await.unwrap();
    assert!(
        text.contains("This client is out of date: update it."),
        "the host's advice is printed: {text:?}"
    );
    assert!(
        !text.contains("daemon declares"),
        "no client-side name dump: {text:?}"
    );

    let payloads = seen.lock().unwrap();
    let actions = payloads
        .first()
        .and_then(|payload| payload.get("actions"))
        .and_then(serde_json::Value::as_array)
        .expect("the status request states the actions it knows");
    let names: Vec<&str> = actions
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    assert!(
        names.contains(&"status"),
        "its own catalog travels: {names:?}"
    );
    assert!(
        !names.contains(&"host.only.action"),
        "a host-only name never comes from this client: {names:?}"
    );
}

#[tokio::test]
async fn daemon_update_is_one_synchronized_call() {
    let dir = unique_dir("daemon-update");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "daemon.update");
        success(
            request,
            json!({ "sentence": "Already on 0.0.13 - no newer release." }),
        )
    });
    let _server = serve(&dir, responder);

    // The arm contract: one action, the host's sentence back. (`ask_live`'s
    // status probe is the shared install/uninstall path, covered there.)
    let answer = openbutler_cli::commands::ask(&dir, "daemon.update")
        .await
        .unwrap();
    assert_eq!(
        answer["sentence"].as_str().unwrap(),
        "Already on 0.0.13 - no newer release."
    );
}

#[tokio::test]
async fn status_json_prints_the_raw_answer_with_the_version() {
    let dir = unique_dir("status-json");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "status");
        assert_eq!(
            request.payload.get("clientVersion").and_then(Value::as_str),
            Some(env!("CARGO_PKG_VERSION")),
            "the client states its version so the host computes the skew"
        );
        let status = DaemonStatus {
            capabilities: vec!["status.read".to_owned(), "sessions.read".to_owned()],
            pid: 4242,
            started_at: "2026-11-22T01:02:03Z".to_owned(),
            connected_clients: 1,
            schedules: None,
            unresponsive: None,
            entry: None,
            build_id: None,
            lines: vec![openbutler_protocol::ScreenLine::plain(
                "pid:           4242",
            )],
        };
        success(request, serde_json::to_value(&status).unwrap())
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Info { json: true }, &dir).await.unwrap();
    let value: Value = serde_json::from_str(&text).expect("--json prints valid JSON");
    assert_eq!(
        value["capabilities"],
        json!(["status.read", "sessions.read"]),
        "the keys travel in the raw answer"
    );
    assert_eq!(value["pid"], json!(4242));
}

#[tokio::test]
async fn daemon_status_defaults_to_the_status_report() {
    // Bare `daemon` means `status` (the source's default) and both
    // spellings share one render authority: identical text out.
    let responder_for = || -> Responder {
        Arc::new(|request| {
            assert_eq!(request.action, "status");
            success(request, status_fixture(77))
        })
    };
    let bare_dir = unique_dir("daemon-status-bare");
    let _bare_server = serve(&bare_dir, responder_for());
    let bare = execute(Command::Daemon { command: None }, &bare_dir)
        .await
        .unwrap();

    let named_dir = unique_dir("daemon-status-named");
    let _named_server = serve(&named_dir, responder_for());
    let named = execute(
        Command::Daemon {
            command: Some(DaemonCommand::Status),
        },
        &named_dir,
    )
    .await
    .unwrap();

    assert_eq!(bare, named);
    assert!(bare.starts_with("pid:           77"), "{bare}");
}

#[tokio::test]
async fn daemon_stop_asks_the_host_and_waits_for_the_endpoint() {
    let dir = unique_dir("daemon-stop");
    let steps = vec![
        Step {
            action: "status",
            result: status_fixture(9001),
            error: None,
            events: Vec::new(),
        },
        Step {
            action: "stop",
            result: json!({ "stopping": true }),
            error: None,
            events: Vec::new(),
        },
    ];
    // The fake leaves the endpoint after the script, so the stop flow
    // observes a host that is genuinely gone rather than timing out.
    let _server = serve_steps(&dir, steps);

    let text = execute(
        Command::Daemon {
            command: Some(DaemonCommand::Stop),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "Background host stopped.");
}

#[tokio::test]
async fn daemon_stop_on_a_missing_host_is_a_normal_answer() {
    let dir = unique_dir("daemon-nostop");
    let text = execute(
        Command::Daemon {
            command: Some(DaemonCommand::Stop),
        },
        &dir,
    )
    .await
    .unwrap();
    assert_eq!(text, "Background host is not running.");
}

#[tokio::test]
async fn daemon_start_reports_the_running_host_without_spawning() {
    let dir = unique_dir("daemon-start-active");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "status");
        success(request, status_fixture(77))
    });
    let _server = serve(&dir, responder);

    // Any executable: the running host must return before a spawn, so a
    // spawn attempt would fail this test loudly.
    let text = openbutler_cli::commands::daemon::start_with(
        &dir,
        Path::new("definitely-unused.exe"),
        None,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        text,
        "The machine custodian starts when a TUI turn arrives.\n\
         Background host running (pid 77).\n\
         It stays alive after this terminal closes. Stop it with `openbutler daemon stop`."
    );
}

/// A real executable that echoes its arguments, so a flag handed to the
/// child shows up in the log the failure quotes.
#[tokio::test]
async fn daemon_start_diagnoses_a_child_that_died_before_ready() {
    let dir = unique_dir("daemon-start-dead");
    // The stand-in fails at once, so the diagnosis must quote the log and
    // name the exit.
    let error = openbutler_cli::commands::daemon::start_with(&dir, &failing_exe(), None, false)
        .await
        .expect_err("a dead child must fail the start");
    let message = error.to_string();
    assert!(
        message.starts_with("The host exited before becoming ready (exit code "),
        "{message}"
    );
    assert!(
        !dir.join("daemon.log").metadata().is_err(),
        "the log exists"
    );
}

#[tokio::test]
async fn daemon_start_reports_a_missing_daemon_executable() {
    let dir = unique_dir("daemon-start-missing");
    let missing = dir.join("no-such-daemon.exe");
    let error = openbutler_cli::commands::daemon::start_with(&dir, &missing, None, false)
        .await
        .expect_err("a missing executable must fail the start");
    let message = error.to_string();
    assert!(
        message.starts_with("Could not start the background host: "),
        "{message}"
    );
}

// ------------------------------------------------- usage report (S3)

/// A host that is already up: the preference is persisted through the
/// daemon and the source's two lines follow the block.
#[tokio::test]
async fn daemon_start_persists_the_listener_through_the_daemon() {
    let dir = unique_dir("start-listen");
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorder = Arc::clone(&seen);
    let responder: Responder = Arc::new(move |request| match request.action.as_str() {
        "status" => success(
            request,
            json!({
                "pid": 9,
                "startedAt": "2026-11-23T20:00:00Z",
                "workspaceCount": 1,
                "connectedClients": 1,
            }),
        ),
        "settings.set-listen" => {
            recorder.lock().unwrap().push(request.payload.clone());
            success(request, json!({ "listen": "100.64.0.5:45280" }))
        }
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);

    let text = openbutler_cli::commands::daemon::start_with(
        &dir,
        Path::new("definitely-unused.exe"),
        Some("100.64.0.5:45280".to_owned()),
        false,
    )
    .await
    .unwrap();
    let expected =
        openbutler_cli::ui::kv("Listener", "100.64.0.5:45280 (remote clients attach here)");
    assert!(text.contains(&expected), "{text}");
    assert!(
        text.contains("The saved listener applies on the next `openbutler daemon restart`."),
        "{text}"
    );
    let payloads = seen.lock().unwrap();
    assert_eq!(payloads.len(), 1, "one write per start");
    assert_eq!(payloads[0]["listen"], "100.64.0.5:45280");
}

/// `--no-listen` clears the preference through the same action and says so
/// in the source's words.
#[tokio::test]
async fn daemon_start_no_listen_clears_the_preference() {
    let dir = unique_dir("start-nolisten");
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorder = Arc::clone(&seen);
    let responder: Responder = Arc::new(move |request| match request.action.as_str() {
        "status" => success(
            request,
            json!({
                "pid": 9,
                "startedAt": "2026-11-23T20:00:00Z",
                "workspaceCount": 1,
                "connectedClients": 1,
            }),
        ),
        "settings.set-listen" => {
            recorder.lock().unwrap().push(request.payload.clone());
            success(request, json!({ "listen": null }))
        }
        other => panic!("unexpected action {other}"),
    });
    let _server = serve(&dir, responder);

    let text = openbutler_cli::commands::daemon::start_with(
        &dir,
        Path::new("definitely-unused.exe"),
        None,
        true,
    )
    .await
    .unwrap();
    assert!(
        text.contains("Remote listener cleared; this host binds no listener."),
        "{text}"
    );
    assert!(
        !text.contains("Listener "),
        "a cleared listener prints no listener line: {text}"
    );
    let payloads = seen.lock().unwrap();
    assert_eq!(payloads.len(), 1);
    assert!(payloads[0]["listen"].is_null());
}

// ------------------------------------------------------ daemon restart (S3)

#[tokio::test]
async fn daemon_restart_stops_with_the_restart_flag_then_starts_again() {
    let dir = unique_dir("daemon-restart");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(
            move |request: &DaemonRequest| match request.action.as_str() {
                "status" => success(request, status_fixture(4242)),
                "stop" => {
                    *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
                    success(request, json!({ "stopping": true }))
                }
                other => panic!("unexpected action {other}"),
            },
        )
    };
    let _server = serve_restarts(&dir, responder);

    // The host relaunches itself on the wire: one ask, then the endpoint
    // answers again and the closing line names the pid it carried.
    let text = openbutler_cli::commands::daemon::restart_with(&dir)
        .await
        .unwrap();
    assert!(
        text.contains("Background host restarted (pid 4242)"),
        "{text}"
    );

    let payload = seen
        .lock()
        .unwrap()
        .clone()
        .expect("the stop ask must arrive");
    assert_eq!(
        payload,
        with_identity(json!({ "restart": true })),
        "the restart flow must carry the source's restart flag"
    );
}

#[tokio::test]
async fn daemon_restart_tolerates_a_host_that_is_not_running() {
    let dir = unique_dir("daemon-restart-idle");
    let error = openbutler_cli::commands::daemon::restart(&dir)
        .await
        .unwrap_err();
    // Nothing to recycle and no local executable to spawn: the answer
    // names the two real remedies instead of hunting a path.
    assert!(error.to_string().contains("No host is running"), "{error}");
}

// ------------------------------------------------ top-level stop/restart

#[tokio::test]
async fn top_level_stop_and_restart_are_the_daemon_spellings() {
    // The short spellings the source help listed; both must exist and the
    // stop half must be the same flow, sentence included.
    use clap::Parser;
    let stop = openbutler_cli::Cli::try_parse_from(["openbutler", "stop"]).unwrap();
    assert!(matches!(stop.command, Some(Command::Stop)));
    let restart = openbutler_cli::Cli::try_parse_from(["openbutler", "restart"]).unwrap();
    assert!(matches!(restart.command, Some(Command::Restart)));

    let dir = unique_dir("top-level-stop");
    let steps = vec![
        Step {
            action: "status",
            result: status_fixture(9101),
            error: None,
            events: Vec::new(),
        },
        Step {
            action: "stop",
            result: json!({ "stopping": true }),
            error: None,
            events: Vec::new(),
        },
    ];
    let _server = serve_steps(&dir, steps);

    let text = execute(Command::Stop, &dir).await.unwrap();
    assert_eq!(text, "Background host stopped.");
}

// --------------------------------------------------------- daemon run (S3)

#[tokio::test]
async fn daemon_run_hands_back_the_child_status() {
    // A real executable that exits 1 for an unexpected argument: the point
    // is that the foreground run returns the child's code, not an error.
    let exe = failing_exe();
    let dir = unique_dir("daemon-run");
    let code = openbutler_cli::commands::daemon::run_foreground_with(&dir, &exe, None, false)
        .await
        .unwrap();
    assert_eq!(code, 1);
}

#[tokio::test]
async fn daemon_run_reports_a_missing_executable() {
    let dir = unique_dir("daemon-run-missing");
    let missing = dir.join("no-such-daemon.exe");
    let error = openbutler_cli::commands::daemon::run_foreground_with(&dir, &missing, None, false)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("Could not start"), "{error}");
}
// ------------------------------------------------------ list-models (P4)

/// `daemon update` follows the same rule the whole surface follows now:
/// a registered host that is down is reported truthfully - the verb never
/// starts a local host to cover for it (the copy `ask_live` used to keep).
#[tokio::test]
async fn daemon_update_on_a_down_registered_host_reports_it() {
    let dir = unique_dir("update-down-host");
    let target =
        openbutler_protocol::BackendTarget::new("127.0.0.1", 1, "cli-test", "2026-12-01T00:00:00Z");
    let session = openbutler_cli::client::remote::StoredSession {
        session_id: "ses-TEST".to_owned(),
        token: "obt_test".to_owned(),
        expires_at: "2099-01-01T00:00:00Z".to_owned(),
    };
    openbutler_cli::client::remote::save(&dir, &target, &session).expect("store the backend");

    let error = execute(
        Command::Daemon {
            command: Some(DaemonCommand::Update),
        },
        &dir,
    )
    .await
    .expect_err("nothing listens on 127.0.0.1:1");
    let text = error.to_string();
    assert!(
        text.contains("is not answering"),
        "the truth about the registered host: {text}"
    );
    assert!(
        !text.contains("Drop the registration"),
        "no local-host story: {text}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The restart advice belongs to a command that has not tried yet: with
/// both doors dead the sentence names the recovery (start the host on
/// its machine) and never loops back to `restart` itself.
#[tokio::test]
async fn restart_with_two_dead_doors_advises_starting_not_restarting() {
    // The precondition is two dead doors: a live host stack on this
    // machine owns the plane, so the advice has nothing to prove.
    if std::net::TcpStream::connect_timeout(
        &"127.0.0.1:8318".parse().unwrap(),
        std::time::Duration::from_millis(250),
    )
    .is_ok()
    {
        eprintln!("skipped: a live control plane owns 8318 on this machine");
        return;
    }
    let dir = unique_dir("restart-dead");
    std::fs::write(
        dir.join("backend.json"),
        serde_json::to_vec(&openbutler_protocol::BackendTarget::new(
            "127.0.0.1".to_owned(),
            50_001,
            "pc".to_owned(),
            "2026-12-06T00:00:00.000Z".to_owned(),
        ))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("credential.json"),
        serde_json::to_vec(&json!({
            "sessionId": "ses-TEST0000001",
            "token": "obt_test",
            "expiresAt": "2099-01-01T00:00:00.000Z",
        }))
        .unwrap(),
    )
    .unwrap();

    // Nothing listens on the host door or the plane: both dials refuse
    // immediately on loopback.
    let error = execute(Command::Restart, &dir)
        .await
        .expect_err("both doors are dead");
    let message = error.to_string();
    assert!(
        message.contains("control plane at 127.0.0.1:8318 is unreachable"),
        "{message}"
    );
    assert!(
        message.contains("Start the host on its machine"),
        "{message}"
    );
    assert!(
        !message.contains("Bring it back with"),
        "the advice must not loop back to restart: {message}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The relay contract: the daemon binary's exit class decides —0/2 are
/// answers carried verbatim, anything else is a failure with the
/// child's own words (the client computes no sentence of its own).
#[tokio::test]
async fn executor_status_carries_the_child_failure() {
    let dir = unique_dir("executor-status-fail");
    let error = openbutler_cli::commands::executor::status_with(&dir, Some(&failing_exe()))
        .await
        .expect_err("a failing control child is a failure, never an answer");
    let message = error.to_string();
    assert!(!message.is_empty(), "the failure names something");
    assert!(
        !message.contains("running (pid") && !message.contains("not running"),
        "a failing child never renders an answer: {message}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn executor_stop_carries_the_child_failure() {
    let dir = unique_dir("executor-stop-fail");
    let error = openbutler_cli::commands::executor::stop_with(&dir, Some(&failing_exe()))
        .await
        .expect_err("a failing control child is a failure, never an answer");
    let message = error.to_string();
    assert!(!message.is_empty(), "the failure names something");
    assert!(
        !message.contains("stopped") && !message.contains("not running"),
        "a failing child never renders an answer: {message}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn executor_start_asks_the_status_child_before_spawning() {
    // The pre-spawn gate relays the daemon binary's own answer: a
    // control child that fails means this start fails with ITS words —
    // no spawn ever happens (the failing exe would die instantly anyway).
    let dir = unique_dir("executor-start-gate");
    let error = openbutler_cli::commands::executor::start_with(&dir, Some(&failing_exe()))
        .await
        .expect_err("a failing status child refuses the start");
    let message = error.to_string();
    assert!(!message.is_empty(), "the failure names something");
    assert!(
        !message.contains("Stop it with"),
        "a refused start never renders the started screen: {message}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
