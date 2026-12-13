use super::*;

/// The local door is a door: with no registration at all, `login` still
/// signs this client in through the endpoint every other command
/// derives - the machine's own pipe carries the sign-in the way a
/// remote host would, and no session file is written because there is
/// no remote route to store one for. Before this, `login` demanded a
/// registration first ("This client has no host") while `info`
/// answered on the very same door.
#[tokio::test]
async fn login_signs_in_on_the_local_door_without_a_registration() {
    let dir = unique_dir("login-local");
    let seen: Arc<std::sync::Mutex<Option<serde_json::Map<String, Value>>>> =
        Arc::new(std::sync::Mutex::new(None));
    let recorded = Arc::clone(&seen);
    let responder: Responder = Arc::new(move |request| match request.action.as_str() {
        "login" => {
            *recorded.lock().unwrap() = Some(request.payload.clone());
            success(
                request,
                json!({
                    "deviceId": "dev-local",
                    "token": "obt_local_session",
                    "expiresAt": "2026-12-27T09:00:00.000Z"
                }),
            )
        }
        "status" => success(
            request,
            json!({ "lines": [{ "tone": "plain", "text": "host line" }] }),
        ),
        "whoami" => success(
            request,
            json!({ "line": "admin (local) - admin - via pipe" }),
        ),
        other => panic!("unexpected action: {other}"),
    });
    let _server = serve(&dir, responder);

    let text = commands::login::run_with_source(
        &dir,
        Some("admin".to_owned()),
        true,
        &mut &b"piped secret\n"[..],
        &mut ScriptedPrompt(Vec::new()),
    )
    .await
    .expect("the local door answers without a registration");

    assert!(
        text.contains("admin (local) - admin - via pipe"),
        "the local sign-in prints the host's identity line: {text}"
    );
    let frame = seen
        .lock()
        .unwrap()
        .clone()
        .expect("the login frame reached the door");
    assert_eq!(
        frame.get("username").and_then(Value::as_str),
        Some("admin"),
        "the account travels with the frame"
    );
    assert_eq!(
        frame.get("device").and_then(Value::as_str),
        Some("local"),
        "a door with no registration labels itself local"
    );
    assert!(
        dir.join(remote::CREDENTIAL_FILE).exists(),
        "the local sign-in stores its session: the next command presents it"
    );
    let account = std::fs::read_to_string(dir.join(remote::ACCOUNT_FILE)).expect("account file");
    assert!(
        account.contains("admin"),
        "the stored account names who signed in"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A client that already holds a LIVE credential refuses the repeat
/// sign-in after verifying it against the host, before any password
/// prompt: the "already signed in" UX is this client's own state,
/// earned by a credential the host still honors. (A credential the
/// host refuses is dropped and replaced instead — next test.)
#[tokio::test]
async fn login_with_a_live_stored_credential_refuses_before_the_prompt() {
    let dir = unique_dir("login-stored");
    remote::save_session(
        &dir,
        &remote::StoredSession {
            session_id: "ses-STORED00001".to_owned(),
            token: "obt_stored_token".to_owned(),
            expires_at: "2099-01-01T00:00:00.000Z".to_owned(),
        },
    )
    .expect("the stored session");
    let responder: Responder = Arc::new(|request| match request.action.as_str() {
        "auth" => success(request, json!({ "authenticated": true })),
        other => panic!("unexpected action: {other}"),
    });
    let _server = serve(&dir, responder);

    // The prompt is scripted empty: asking for a password would panic,
    // so reaching the refusal proves the prompt never ran.
    let error = commands::login::run_with_source(
        &dir,
        Some("admin".to_owned()),
        false,
        &mut &b""[..],
        &mut ScriptedPrompt(Vec::new()),
    )
    .await
    .expect_err("a live stored credential refuses the repeat sign-in");
    assert_eq!(
        error.to_string(),
        "Already signed in on that device; sign out first (openbutler logout)."
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A stored credential the host refuses (revoked, expired, signed out
/// elsewhere) must not strand the client behind its own refusal: the
/// login drops it on the spot and signs in fresh through the same
/// run. Before the liveness check, this state answered "Already
/// signed in" forever - every path out needed a manual logout first.
#[tokio::test]
async fn login_with_a_dead_stored_credential_replaces_it() {
    let dir = unique_dir("login-dead-stored");
    remote::save_session(
        &dir,
        &remote::StoredSession {
            session_id: "ses-DEAD00002".to_owned(),
            token: "obt_dead".to_owned(),
            expires_at: "2099-01-01T00:00:00.000Z".to_owned(),
        },
    )
    .expect("the stored session");
    let responder: Responder = Arc::new(|request| match request.action.as_str() {
        "auth" => {
            if request.get("token").and_then(Value::as_str) == Some("obt_dead") {
                DaemonResponse::Failure {
                    version: openbutler_protocol::DAEMON_PROTOCOL_VERSION,
                    id: request.id.clone(),
                    ok: false,
                    error: openbutler_protocol::SESSION_REFUSED.to_owned(),
                }
            } else {
                success(request, json!({ "authenticated": true }))
            }
        }
        "login" => success(
            request,
            json!({
                "deviceId": "dev-fresh",
                "token": "obt_fresh",
                "expiresAt": "2099-01-01T00:00:00.000Z"
            }),
        ),
        "whoami" => success(
            request,
            json!({ "line": "admin (local) - admin - via pipe" }),
        ),
        other => panic!("unexpected action: {other}"),
    });
    let _server = serve_twice(&dir, responder);

    let text = commands::login::run_with_source(
        &dir,
        Some("admin".to_owned()),
        true,
        &mut &b"the-password\n"[..],
        &mut ScriptedPrompt(Vec::new()),
    )
    .await
    .expect("a dead stored credential is replaced, not refused");
    assert!(
        text.contains("admin (local) - admin - via pipe"),
        "the fresh sign-in prints the host line: {text}"
    );
    let stored = remote::load_session(&dir)
        .expect("the credential store reads")
        .expect("a fresh session was stored");
    assert_eq!(stored.token, "obt_fresh");
    assert_eq!(stored.session_id, "dev-fresh");

    let _ = std::fs::remove_dir_all(&dir);
}

/// The stored-session loop end to end on the local door: a sign-in's
/// token rides the next command as the opening frame, and the answer
/// is the account's - the same exchange a remote registration has.
#[tokio::test]
async fn a_stored_local_session_travels_with_the_next_command() {
    let dir = unique_dir("local-session-present");
    remote::save_session(
        &dir,
        &remote::StoredSession {
            session_id: "ses-LOCAL00001".to_owned(),
            token: "obt_local_present".to_owned(),
            expires_at: "2099-01-01T00:00:00.000Z".to_owned(),
        },
    )
    .expect("the stored session");
    let responder: Responder = Arc::new(|request| match request.action.as_str() {
        "auth" => {
            assert_eq!(
                request.get("token").and_then(Value::as_str),
                Some("obt_local_present"),
                "the stored token travels with the command"
            );
            success(request, json!({ "authenticated": true }))
        }
        "whoami" => success(
            request,
            json!({
                "line": "owner (laptop) — admin — via pipe",
                "user": "owner",
                "role": "admin",
                "door": "pipe",
                "keys": []
            }),
        ),
        other => panic!("unexpected action: {other}"),
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Whoami { full: false }, &dir)
        .await
        .expect("the signed-in command");
    assert!(
        text.contains("owner (laptop) — admin — via pipe"),
        "the host's own line: {text}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A local sign-out revokes over the pipe it was issued on: the
/// stored token authenticates, the host composes the sentence, and
/// this machine's copy is gone afterwards.
#[tokio::test]
async fn a_local_sign_out_revokes_over_the_pipe() {
    let dir = unique_dir("local-logout");
    remote::save_session(
        &dir,
        &remote::StoredSession {
            session_id: "ses-LOCAL00002".to_owned(),
            token: "obt_local_revoke".to_owned(),
            expires_at: "2099-01-01T00:00:00.000Z".to_owned(),
        },
    )
    .expect("the stored session");
    let responder: Responder = Arc::new(|request| match request.action.as_str() {
        "auth" => success(request, json!({ "authenticated": true })),
        "auth.logout" => success(
            request,
            json!({
                "revoked": true,
                "lines": [{
                    "tone": "success",
                    "text": "Signed out; this device's session is revoked."
                }]
            }),
        ),
        other => panic!("unexpected action: {other}"),
    });
    let _server = serve(&dir, responder);

    let text = execute(Command::Logout { forget: false }, &dir)
        .await
        .expect("the local sign-out");
    assert!(
        text.contains("Signed out; this device's session is revoked."),
        "the host's sentence: {text}"
    );
    assert!(
        text.contains("Sign in again with: openbutler login."),
        "no registration to mention: {text}"
    );
    assert!(
        !dir.join(remote::CREDENTIAL_FILE).exists(),
        "this machine's copy is gone"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A revoked local session must not strand this machine's own CLI:
/// the interactive reauth signs in over the pipe it already lives on
/// (no remote registration exists on this profile), stores the fresh
/// credential, and the connection it returns carries the account.
/// Before the pipe branch, this state dead-ended every command with
/// "This client has no host" while the host sat on the same pipe.
#[tokio::test]
async fn reauth_without_a_target_signs_in_over_the_pipe() {
    let dir = unique_dir("reauth-pipe");
    remote::save_account(
        &dir,
        &openbutler_protocol::AccountFile::new("owner", "test-stamp"),
    )
    .expect("the stored account");
    remote::save_session(
        &dir,
        &remote::StoredSession {
            session_id: "ses-DEAD00001".to_owned(),
            token: "obt_dead".to_owned(),
            expires_at: "2099-01-01T00:00:00.000Z".to_owned(),
        },
    )
    .expect("the dead session");
    let responder: Responder = Arc::new(|request| match request.action.as_str() {
        "auth" => {
            if request.get("token").and_then(Value::as_str) == Some("obt_dead") {
                DaemonResponse::Failure {
                    version: openbutler_protocol::DAEMON_PROTOCOL_VERSION,
                    id: request.id.clone(),
                    ok: false,
                    error: openbutler_protocol::SESSION_REFUSED.to_owned(),
                }
            } else {
                success(request, json!({ "authenticated": true }))
            }
        }
        "login" => success(
            request,
            json!({
                "deviceId": "dev-pipe",
                "token": "obt_pipe_new",
                "expiresAt": "2099-01-01T00:00:00.000Z"
            }),
        ),
        "whoami" => success(
            request,
            json!({
                "line": "owner (local) - admin - via pipe",
                "user": "owner",
                "role": "admin",
                "door": "pipe",
                "keys": []
            }),
        ),
        other => panic!("unexpected action: {other}"),
    });
    // Two sequential connections on one endpoint: the refused first
    // dial and the reauth dial that follows it. Both instances are
    // created up front (windows) so the second dial queues instead of
    // racing the first instance's teardown.
    #[cfg(windows)]
    let _server = {
        let name = openbutler_protocol::endpoint::endpoint_for(
            &openbutler_cli::data_dir::canonical_absolute(&dir),
        )
        .socket_name();
        let mut first_options = tokio::net::windows::named_pipe::ServerOptions::new();
        first_options.first_pipe_instance(true);
        let first = first_options.create(&name).unwrap();
        let mut second_options = tokio::net::windows::named_pipe::ServerOptions::new();
        second_options.first_pipe_instance(false);
        let second = second_options.create(&name).unwrap();
        tokio::spawn(async move {
            for mut server in [first, second] {
                server.connect().await.unwrap();
                frame_loop(&mut server, responder.clone()).await;
            }
        })
    };
    #[cfg(not(windows))]
    let _server = {
        let path = openbutler_protocol::endpoint::endpoint_for(
            &openbutler_cli::data_dir::canonical_absolute(&dir),
        )
        .target()
        .clone();
        let openbutler_protocol::endpoint::Endpoint::UnixSocket(path) = path else {
            panic!("posix endpoint must be a unix socket");
        };
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                frame_loop(&mut stream, responder.clone()).await;
            }
        })
    };

    let mut prompt = ScriptedPrompt(vec!["the-password".to_owned()]);
    let mut client = commands::session::open_with(&dir, &mut prompt)
        .await
        .expect("the pipe reauth signs in");
    let stored = remote::load_session(&dir)
        .expect("the credential store reads")
        .expect("a fresh session was stored");
    assert_eq!(
        stored.token, "obt_pipe_new",
        "the fresh credential replaces the dead one"
    );
    assert_eq!(stored.session_id, "dev-pipe");

    let answer = client
        .call(&openbutler_protocol::DaemonRequest::new(
            "t-whoami", "whoami",
        ))
        .await
        .expect("the reauthenticated connection carries commands");
    let DaemonResponse::Success { result, .. } = answer else {
        panic!("whoami refused after reauth: {answer:?}");
    };
    assert_eq!(
        result["line"].as_str(),
        Some("owner (local) - admin - via pipe"),
        "the account's own line, not the machine identity"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

// --- the origin executor relay (faz8b task1) -----------------------------
