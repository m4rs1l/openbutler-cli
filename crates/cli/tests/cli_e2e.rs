//! S1 end-to-end pins: the CLI against a contract-shaped fake daemon on
//! the endpoint the client itself derives. The fake speaks the real
//! envelope (protocol types only), so these tests pin dialing,
//! correlation, rendering, and the failure paths without a real daemon.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use openbutler_cli::{
    ActionsCommand, CliError, Command, ConfigCommand, DaemonCommand, DeviceCommand, EventsCommand,
    NotificationsCommand, OnOff, SessionsCommand, UserCommand, commands, execute,
};
use openbutler_client::remote;
use openbutler_protocol::{
    DAEMON_PROTOCOL_VERSION, DaemonRequest, DaemonResponse, DaemonStatus, FrameDecoder,
    MAX_DAEMON_FRAME_BYTES,
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type Responder = Arc<dyn Fn(&DaemonRequest) -> DaemonResponse + Send + Sync>;

/// One process-wide sweep of abandoned scratch trees. A test that panics or is
/// cancelled cannot remove its directory, and gate runs would otherwise pile
/// thousands of `ob-*` trees in the system temp area. Anything older than a day
/// is by definition not a run in progress.
fn sweep_stale_scratch() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let Ok(entries) = std::fs::read_dir(scratch_base()) else {
            return;
        };
        let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 60 * 60);
        for entry in entries.flatten() {
            if !entry.file_name().to_string_lossy().starts_with("ob-") {
                continue;
            }
            let abandoned = entry
                .metadata()
                .and_then(|meta| meta.modified())
                .map(|stamp| stamp < cutoff)
                .unwrap_or(false);
            if abandoned && entry.path().is_dir() {
                let _ = std::fs::remove_dir_all(entry.path());
            }
        }
    });
}

/// Where scratch trees live. Windows named pipes have no path limit and
/// keep the per-user temp. On unix every side derives `<dir>/daemon.sock`
/// from this directory, and macOS CI rejected that bind with "path must
/// be shorter than SUN_LEN": its per-user temp tree already spends most
/// of the sun_path budget before the leaf, and Linux's runner temp sits
/// within bytes of its own 108. /tmp is short on every Tier-1 host
/// (macOS canonicalizes it to /private/tmp) and is swept below like the
/// rest.
fn scratch_base() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::temp_dir()
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/tmp")
    }
}

fn unique_dir(tag: &str) -> PathBuf {
    sweep_stale_scratch();
    use std::sync::atomic::AtomicUsize;
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = scratch_base().join(format!(
        "ob-cli-e2e-{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // The one path every side derives its endpoint from, canonical: a temp
    // that resolves differently (8.3 short names on CI, junctions, macOS
    // symlinks) must not split the mock's bind from the client's dial.
    openbutler_cli::data_dir::canonical_absolute(&dir)
}

/// Binds the derived endpoint first (so the dial cannot race the bind),
/// then serves frames until the client hangs up.
#[cfg(windows)]
fn serve(dir: &Path, responder: Responder) -> tokio::task::JoinHandle<()> {
    // The client's command paths canonicalize the data dir before deriving
    // the endpoint (a TEMP with an 8.3 short name or a junction must hash
    // identically on both sides), so the mock binds exactly what the client
    // will dial.
    let dir = openbutler_cli::data_dir::canonical_absolute(dir);
    let name = openbutler_protocol::endpoint::endpoint_for(&dir).socket_name();
    let mut options = tokio::net::windows::named_pipe::ServerOptions::new();
    options.first_pipe_instance(true);
    let server = options.create(&name).unwrap();
    tokio::spawn(async move {
        let mut server = server;
        server.connect().await.unwrap();
        frame_loop(&mut server, responder).await;
    })
}

#[cfg(not(windows))]
fn serve(dir: &Path, responder: Responder) -> tokio::task::JoinHandle<()> {
    // Same canonicalization as the client's dial path: a symlinked temp
    // (macOS `/tmp` -> `/private/tmp`) must hash to the same socket.
    let dir = openbutler_cli::data_dir::canonical_absolute(dir);
    let path = openbutler_protocol::endpoint::endpoint_for(&dir)
        .target()
        .clone();
    let openbutler_protocol::endpoint::Endpoint::UnixSocket(path) = path else {
        panic!("posix endpoint must be a unix socket");
    };
    // A unix socket file outlives its listener: the first connection in
    // this directory closes, its file stays, and the second bind answers
    // AddrInUse. Only this fixture rebinds the same path (one test, two
    // connections, the first listener awaited), so clearing the stale
    // file before the bind is safe here.
    let _ = std::fs::remove_file(&path);
    let listener = tokio::net::UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        frame_loop(&mut stream, responder).await;
    })
}

/// A fake host that answers again after a stop: the restart flow probes
/// for the endpoint that came back (the real host's replacement rebinds
/// it), so this fixture listens twice. `serve` stays the one-connection
/// twin - a stopped host must go dark for the stop polls to see it.
#[cfg(windows)]
fn serve_restarts(dir: &Path, responder: Responder) -> tokio::task::JoinHandle<()> {
    let dir = openbutler_cli::data_dir::canonical_absolute(dir);
    let name = openbutler_protocol::endpoint::endpoint_for(&dir).socket_name();
    // The first instance is bound before the spawn, so the revival flow's
    // own first dial cannot race the bind (the same rule as `serve`).
    let mut options = tokio::net::windows::named_pipe::ServerOptions::new();
    options.first_pipe_instance(true);
    let first = options.create(&name).unwrap();
    tokio::spawn(async move {
        let mut pending = Some(first);
        for _ in 0..2 {
            let mut server = match pending.take() {
                Some(server) => server,
                None => {
                    // The previous instance can still be closing while a
                    // poll holds it: recreate until the name is free
                    // instead of panicking the fake host away.
                    let mut created = None;
                    for _ in 0..250 {
                        let mut options = tokio::net::windows::named_pipe::ServerOptions::new();
                        options.first_pipe_instance(true);
                        match options.create(&name) {
                            Ok(server) => {
                                created = Some(server);
                                break;
                            }
                            Err(_) => {
                                tokio::time::sleep(std::time::Duration::from_millis(20)).await
                            }
                        }
                    }
                    created.expect("the pipe name never came free")
                }
            };
            server.connect().await.unwrap();
            frame_loop(&mut server, responder.clone()).await;
        }
    })
}

#[cfg(not(windows))]
fn serve_restarts(dir: &Path, responder: Responder) -> tokio::task::JoinHandle<()> {
    let dir = openbutler_cli::data_dir::canonical_absolute(dir);
    let path = openbutler_protocol::endpoint::endpoint_for(&dir)
        .target()
        .clone();
    let openbutler_protocol::endpoint::Endpoint::UnixSocket(path) = path else {
        panic!("posix endpoint must be a unix socket");
    };
    let first = tokio::net::UnixListener::bind(&path).unwrap();
    tokio::spawn(async move {
        let mut pending = Some(first);
        for _ in 0..2 {
            let listener = match pending.take() {
                Some(listener) => listener,
                None => {
                    // A dropped listener leaves its socket file behind:
                    // clear it before the revival bind.
                    let _ = std::fs::remove_file(&path);
                    tokio::net::UnixListener::bind(&path).unwrap()
                }
            };
            let (mut stream, _) = listener.accept().await.unwrap();
            frame_loop(&mut stream, responder.clone()).await;
        }
    })
}

/// Two sequential connections on one endpoint, both instances bound
/// before the first dial (windows) so a refused first dial and the
/// reauth/login dial behind it queue instead of racing teardown.
/// For flows that reconnect once (dead-session verification, then the
/// replacement sign-in).
#[cfg(windows)]
fn serve_twice(dir: &Path, responder: Responder) -> tokio::task::JoinHandle<()> {
    let dir = openbutler_cli::data_dir::canonical_absolute(dir);
    let name = openbutler_protocol::endpoint::endpoint_for(&dir).socket_name();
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
}

#[cfg(not(windows))]
fn serve_twice(dir: &Path, responder: Responder) -> tokio::task::JoinHandle<()> {
    let dir = openbutler_cli::data_dir::canonical_absolute(dir);
    let path = openbutler_protocol::endpoint::endpoint_for(&dir)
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
}

async fn frame_loop<S>(stream: &mut S, responder: Responder)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut decoder = FrameDecoder::new(MAX_DAEMON_FRAME_BYTES);
    let mut buffer = vec![0u8; 4096];
    loop {
        let read = stream.read(&mut buffer).await.unwrap();
        if read == 0 {
            break;
        }
        for frame in decoder.append(&buffer[..read]).unwrap() {
            let request: DaemonRequest = serde_json::from_slice(&frame).unwrap();
            let response = responder(&request);
            let mut bytes = serde_json::to_vec(&response).unwrap();
            bytes.push(b'\n');
            stream.write_all(&bytes).await.unwrap();
        }
    }
}

fn success(request: &DaemonRequest, result: serde_json::Value) -> DaemonResponse {
    DaemonResponse::Success {
        version: DAEMON_PROTOCOL_VERSION,
        id: request.id.clone(),
        ok: true,
        result,
    }
}

/// The identity fields `stamp_identity` adds to every request this
/// client sends. The exact-payload pins below compare the whole
/// payload, so their expectation carries the stamp too.
fn with_identity(mut payload: Value) -> Value {
    if let Some(object) = payload.as_object_mut() {
        object.insert("clientName".to_owned(), json!(env!("CARGO_PKG_NAME")));
        object.insert("clientVersion".to_owned(), json!(env!("CARGO_PKG_VERSION")));
    }
    payload
}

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

#[derive(Clone)]
struct Step {
    action: &'static str,
    result: Value,
    error: Option<&'static str>,
    events: Vec<Value>,
}

/// Answers each request from a script (action-checked) and pushes the
/// scripted event frames after the response, like the real host flushes
/// its pending events.
fn serve_steps(dir: &Path, steps: Vec<Step>) -> tokio::task::JoinHandle<()> {
    #[cfg(windows)]
    {
        let name = openbutler_protocol::endpoint::endpoint_for(dir).socket_name();
        let mut options = tokio::net::windows::named_pipe::ServerOptions::new();
        options.first_pipe_instance(true);
        let server = options.create(&name).unwrap();
        tokio::spawn(async move {
            let mut server = server;
            server.connect().await.unwrap();
            steps_loop(&mut server, steps).await;
        })
    }
    #[cfg(not(windows))]
    {
        let path = openbutler_protocol::endpoint::endpoint_for(dir)
            .target()
            .clone();
        let openbutler_protocol::endpoint::Endpoint::UnixSocket(path) = path else {
            panic!("posix endpoint must be a unix socket");
        };
        let _ = std::fs::remove_file(&path);
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            steps_loop(&mut stream, steps).await;
        })
    }
}

/// The scripted answers and event flushes, over whichever endpoint the
/// platform uses.
async fn steps_loop<S>(stream: &mut S, steps: Vec<Step>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut decoder = FrameDecoder::new(MAX_DAEMON_FRAME_BYTES);
    let mut buffer = vec![0u8; 8192];
    let mut index = 0usize;
    loop {
        let read = stream.read(&mut buffer).await.unwrap();
        if read == 0 {
            break;
        }
        for frame in decoder.append(&buffer[..read]).unwrap() {
            let request: DaemonRequest = serde_json::from_slice(&frame).unwrap();
            // These three actions are session-bound: the host gates each on the
            // binding key, so a client that omits it is refused in production
            // and this fake refuses it the same way. (`stop` sits in the host's
            // top set and needs no binding.)
            if matches!(
                request.action.as_str(),
                "session.send" | "session.approve" | "session.answer"
            ) {
                let key = request
                    .payload
                    .get("bindingKey")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                assert!(
                    !key.is_empty(),
                    "{} must carry the bindingKey",
                    request.action
                );
            }
            let step = steps
                .get(index)
                .unwrap_or_else(|| panic!("unexpected request #{index}: {}", request.action));
            assert_eq!(request.action, step.action, "script step #{index}");
            index += 1;
            let response = match &step.error {
                Some(message) => DaemonResponse::Failure {
                    version: DAEMON_PROTOCOL_VERSION,
                    id: request.id.clone(),
                    ok: false,
                    error: (*message).to_owned(),
                },
                None => success(&request, step.result.clone()),
            };
            let mut bytes = serde_json::to_vec(&response).unwrap();
            bytes.push(b'\n');
            stream.write_all(&bytes).await.unwrap();
            for event in &step.events {
                let mut bytes = serde_json::to_vec(event).unwrap();
                bytes.push(b'\n');
                stream.write_all(&bytes).await.unwrap();
            }
        }
        // The script is the contract: once fulfilled the fake leaves
        // the endpoint, which is how the stop flow observes a host
        // that is actually gone.
        if index == steps.len() {
            break;
        }
    }
}

fn run_meta(id: &str) -> openbutler_protocol::session::view::SessionMeta {
    use openbutler_protocol::session::view::SessionMeta;
    SessionMeta {
        project: None,
        version: 1,
        id: id.to_owned(),
        title: "New session".to_owned(),
        created_at: "2026-11-22T05:00:00.000Z".to_owned(),
        updated_at: "2026-11-22T05:00:00.000Z".to_owned(),
        last_activity_at: Some("2026-11-22T05:00:00.000Z".to_owned()),
        provider_id: "mock".to_owned(),
        model_id: "demo".to_owned(),
        reasoning: None,
        show_reasoning: None,
        reasoning_variants: None,
        supports_vision: None,
        reasoning_support: None,
        reasoning_metadata_source: None,
        reasoning_titles: None,
        workspace_root: Some("/tmp/ws".to_owned()),
        workspace_id: None,
        context_tokens: None,
        context_estimate_tokens: None,
        context_window_tokens: None,
        key_positions: Some(Default::default()),
        has_user_message: None,
        automatic_wake_held: None,
        preview: None,
        first_user_message: None,
        last_assistant_message: None,
    }
}

fn run_runtime() -> openbutler_protocol::RuntimeViewData {
    openbutler_protocol::RuntimeViewData {
        supports_session_attachments: None,
        supports_projects: None,
        workspace_root: "/tmp/ws".to_owned(),
        model_name: "Test Model".to_owned(),
        provider_name: Some("MockProvider".to_owned()),
        provider_id: "mock".to_owned(),
        model_id: "demo".to_owned(),
        context_window_tokens: None,
        custodian_context_limit_tokens: None,
        supports_vision: false,
        reasoning_variants: Vec::new(),
        reasoning_metadata_source: None,
        reasoning_support: openbutler_protocol::runtime::view::ReasoningSupport::Available,
        reasoning_default: String::new(),
        reasoning_preference: String::new(),
        show_reasoning_default: false,
        reasoning_titles: None,
        approval_mode: None,
    }
}

fn run_state(busy: bool) -> openbutler_protocol::session::run::RunState {
    openbutler_protocol::session::run::RunState {
        busy,
        running_turn_id: if busy {
            Some("turn-1".to_owned())
        } else {
            None
        },
        pending_approval: None,
        pending_approval_id: None,
        pending_question: None,
        queued_message_count: 0,
        first_queued_message: None,
        queued_messages: Vec::new(),
        session_save_error: None,
        streaming_assistant_index: None,
    }
}

fn attach_fixture() -> Value {
    use openbutler_protocol::session::{SessionSnapshotData, SessionView};
    use openbutler_protocol::{AttachResult, LocalClientKind};
    serde_json::to_value(AttachResult {
        host_entry: None,
        host_build_id: Some(None),
        session_attachments: Some(true),
        binding_key: Some("/tmp/ws".to_owned()),
        client_kind: Some(LocalClientKind::Terminal),
        snapshot: SessionSnapshotData {
            session: SessionView {
                meta: run_meta("sess-run"),
                entries: Vec::new(),
            },
            run: run_state(false),
            entries_from: None,
            total_entries: None,
        },
        runtime: run_runtime(),
        saved_sessions: Vec::new(),
        workspace: None,
    })
    .unwrap()
}

fn busy_event() -> Value {
    use openbutler_protocol::DaemonEvent;
    use openbutler_protocol::session::{SessionSnapshotData, SessionView};
    serde_json::to_value(DaemonEvent::Snapshot {
        version: DAEMON_PROTOCOL_VERSION,
        snapshot: SessionSnapshotData {
            session: SessionView {
                meta: run_meta("sess-run"),
                entries: Vec::new(),
            },
            run: run_state(false),
            entries_from: None,
            total_entries: None,
        },
        runtime: run_runtime(),
    })
    .unwrap()
}

fn patch_event(busy: bool, deltas: &[&str]) -> Value {
    use openbutler_protocol::DaemonEvent;
    use openbutler_protocol::session::patch::TextDelta;
    use openbutler_protocol::session::{SessionEntriesPatch, SessionPatch, TextDeltaKind};
    serde_json::to_value(DaemonEvent::Patch {
        version: DAEMON_PROTOCOL_VERSION,
        patch: SessionPatch {
            session: run_meta("sess-run"),
            entries_patch: if deltas.is_empty() {
                None
            } else {
                Some(SessionEntriesPatch::Delta {
                    append: Vec::new(),
                    replace: Vec::new(),
                    append_text: deltas
                        .iter()
                        .map(|delta| TextDelta {
                            index: 0,
                            delta: (*delta).to_owned(),
                            kind: TextDeltaKind::Text,
                        })
                        .collect(),
                })
            },
            run: run_state(busy),
            runtime: run_runtime(),
        },
    })
    .unwrap()
}

/// The same patch with the continuations labelled as reasoning: the one-shot
/// lane must not print them into the answer.
fn reasoning_event(deltas: &[&str]) -> Value {
    use openbutler_protocol::DaemonEvent;
    use openbutler_protocol::session::patch::TextDelta;
    use openbutler_protocol::session::{SessionEntriesPatch, SessionPatch, TextDeltaKind};
    serde_json::to_value(DaemonEvent::Patch {
        version: DAEMON_PROTOCOL_VERSION,
        patch: SessionPatch {
            session: run_meta("sess-run"),
            entries_patch: Some(SessionEntriesPatch::Delta {
                append: Vec::new(),
                replace: Vec::new(),
                append_text: deltas
                    .iter()
                    .map(|delta| TextDelta {
                        index: 1,
                        delta: (*delta).to_owned(),
                        kind: TextDeltaKind::Reasoning,
                    })
                    .collect(),
            }),
            run: run_state(true),
            runtime: run_runtime(),
        },
    })
    .unwrap()
}

/// A patch that appends whole rows: the host sends the answer's opening row
/// this way when it is created in the same publish that stamps the reasoning
/// block.
fn append_event(entries: Vec<openbutler_protocol::SessionEntry>) -> Value {
    use openbutler_protocol::DaemonEvent;
    use openbutler_protocol::session::{SessionEntriesPatch, SessionPatch};
    serde_json::to_value(DaemonEvent::Patch {
        version: DAEMON_PROTOCOL_VERSION,
        patch: SessionPatch {
            session: run_meta("sess-run"),
            entries_patch: Some(SessionEntriesPatch::Delta {
                append: entries,
                replace: Vec::new(),
                append_text: Vec::new(),
            }),
            run: run_state(true),
            runtime: run_runtime(),
        },
    })
    .unwrap()
}

/// One continuation of the row at `index` (the host labels it `text`).
fn grow_event(index: i64, delta: &str) -> Value {
    use openbutler_protocol::DaemonEvent;
    use openbutler_protocol::session::patch::TextDelta;
    use openbutler_protocol::session::{SessionEntriesPatch, SessionPatch, TextDeltaKind};
    serde_json::to_value(DaemonEvent::Patch {
        version: DAEMON_PROTOCOL_VERSION,
        patch: SessionPatch {
            session: run_meta("sess-run"),
            entries_patch: Some(SessionEntriesPatch::Delta {
                append: Vec::new(),
                replace: Vec::new(),
                append_text: vec![TextDelta {
                    index,
                    delta: delta.to_owned(),
                    kind: TextDeltaKind::Text,
                }],
            }),
            run: run_state(true),
            runtime: run_runtime(),
        },
    })
    .unwrap()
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
            "name": "execute_command",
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
                        "tool": "execute_command", "running": false,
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

fn status_fixture(pid: u32) -> Value {
    let status = DaemonStatus {
        capabilities: Vec::new(),
        pid,
        started_at: "2026-11-22T02:00:00Z".to_owned(),
        connected_clients: 2,
        schedules: None,
        unresponsive: None,
        entry: None,
        build_id: None,
        lines: vec![
            openbutler_protocol::ScreenLine::plain(format!("pid:           {pid}")),
            openbutler_protocol::ScreenLine::plain("started:       2026-11-22T02:00:00Z"),
            openbutler_protocol::ScreenLine::plain("clients:       2"),
        ],
    };
    serde_json::to_value(&status).unwrap()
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

/// A real executable that fails on an unexpected argument: the start and
/// run paths only need a program that exits with a code, not a Windows
/// tool specifically. `false` sits in /bin on Linux and only in /usr/bin
/// on macOS, so the one that exists is detected, not guessed.
fn failing_exe() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("WINDIR")
            .map(|windir| PathBuf::from(windir).join("System32").join("where.exe"))
            .expect("WINDIR is set on Windows")
    }
    #[cfg(not(windows))]
    {
        ["/bin/false", "/usr/bin/false"]
            .iter()
            .map(PathBuf::from)
            .find(|path| path.exists())
            .expect("`false` exists on every supported Unix")
    }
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

/// A canned `usage.report` answer — the daemon's shape, lines included.
fn usage_report(label: &str, days: Value, summary: Value, lines: Vec<&str>) -> Value {
    json!({
        "label": label,
        "summary": summary,
        "days": days,
        "lines": lines,
    })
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

// --- setup ----------------------------------------------------------------

#[test]
fn setup_refuses_without_a_terminal() {
    let dir = unique_dir("setup-guard");
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_openbutler"))
        .arg("setup")
        .env("OPENBUTLER_DATA_DIR", &dir)
        .stdin(std::process::Stdio::piped())
        .output()
        .expect("spawn the binary");
    assert_eq!(output.status.code(), Some(1), "a refusal is exit class 1");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains(openbutler_cli::commands::setup::TTY_REFUSAL),
        "stderr must carry the guard sentence, got: {stderr}"
    );
}

#[tokio::test]
async fn setup_save_posts_the_payload_and_names_the_file() {
    let dir = unique_dir("setup-save");
    let responder: Responder = Arc::new(|request| {
        assert_eq!(request.action, "settings.setup");
        assert_eq!(request.payload["providers"][0]["id"], "mock");
        assert_eq!(request.payload["providers"][0]["keys"][0], "sk-x");
        assert_eq!(request.payload["providers"][0]["url"], "http://h");
        assert_eq!(request.payload["defaultProvider"], "mock");
        assert_eq!(request.payload["defaultModel"], "mock/m");
        success(
            request,
            json!({
                "settingsFile": "/ob/data/settings.yaml",
                "configFile": "/ob/data/config.yaml",
            }),
        )
    });
    let _server = serve(&dir, responder);

    let file = openbutler_cli::commands::setup::save(
        &dir,
        json!({
            "providers": [{ "id": "mock", "keys": ["sk-x"], "url": "http://h" }],
            "defaultProvider": "mock",
            "defaultModel": "mock/m",
        }),
    )
    .await
    .expect("the fake daemon answers");
    assert_eq!(file, "/ob/data/settings.yaml");
}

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

// --------------------------------------------------- permissions (S3)

fn permissions_command(
    mode: Option<&str>,
    review_timeout: Option<u64>,
    approval_timeout: Option<u64>,
    review_model: Option<&str>,
) -> Command {
    Command::Permissions {
        mode: mode.map(str::to_owned),
        review_timeout,
        approval_timeout,
        review_model: review_model.map(str::to_owned),
    }
}

fn permissions_defaults() -> Value {
    json!({
        "lines": [
            { "tone": "plain", "text": "  Current mode           Workspace (default)" },
            { "tone": "plain", "text": "  Auto-review timeout    15 seconds (default)" },
            { "tone": "plain", "text": "  Approval timeout       120 seconds (default)" },
            { "tone": "plain", "text": "  Auto-review model      (main model)" },
            { "tone": "info", "text": "Workspace paths run without prompts. Auto-review asks the selected model about actions outside the workspace." },
            { "tone": "info", "text": "Use `openbutler permissions full-access` to disable tool permission prompts." }
        ]
    })
}

#[tokio::test]
async fn permissions_renders_the_four_values_and_the_two_explanations() {
    let dir = unique_dir("permissions-report");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(move |request: &DaemonRequest| {
            *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
            success(request, permissions_defaults())
        })
    };
    let _server = serve(&dir, responder);

    let text = execute(permissions_command(None, None, None, None), &dir)
        .await
        .unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0][2..25].trim_end(), "Current mode");
    assert_eq!(&lines[0][25..], "Workspace (default)");
    assert_eq!(lines[1][2..25].trim_end(), "Auto-review timeout");
    assert_eq!(&lines[1][25..], "15 seconds (default)");
    assert_eq!(lines[2][2..25].trim_end(), "Approval timeout");
    assert_eq!(&lines[2][25..], "120 seconds (default)");
    assert_eq!(lines[3][2..25].trim_end(), "Auto-review model");
    assert_eq!(&lines[3][25..], "(main model)");
    assert_eq!(
        lines[4],
        "\u{b7} Workspace paths run without prompts. Auto-review asks the selected model about actions outside the workspace."
    );
    assert_eq!(
        lines[5],
        "\u{b7} Use `openbutler permissions full-access` to disable tool permission prompts."
    );
    assert_eq!(lines.len(), 6, "a bare call prints the two info lines only");
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({}))),
        "a bare call carries nothing beyond this client's identity"
    );
}

#[tokio::test]
async fn permissions_sends_every_flag_and_prints_the_success_lines() {
    let dir = unique_dir("permissions-set");
    let seen = Arc::new(std::sync::Mutex::new(None));
    let responder: Responder = {
        let seen = seen.clone();
        Arc::new(move |request: &DaemonRequest| {
            *seen.lock().unwrap() = Some(Value::Object(request.payload.clone()));
            success(
                request,
                json!({
                    "lines": [
                        { "tone": "plain", "text": "  Current mode           Approve for me (Auto-review outside workspace)" },
                        { "tone": "plain", "text": "  Auto-review timeout    45 seconds" },
                        { "tone": "plain", "text": "  Approval timeout       30 seconds" },
                        { "tone": "plain", "text": "  Auto-review model      mock/model-x" },
                        { "tone": "info", "text": "Workspace paths run without prompts. Auto-review asks the selected model about actions outside the workspace." },
                        { "tone": "info", "text": "Use `openbutler permissions full-access` to disable tool permission prompts." },
                        { "tone": "success", "text": "Saved Approve for me (Auto-review outside workspace) mode." },
                        { "tone": "success", "text": "Auto-review timeout set to 45 seconds." },
                        { "tone": "success", "text": "Approval timeout set to 30 seconds." },
                        { "tone": "success", "text": "Auto-review model set to mock/model-x." },
                        { "tone": "info", "text": "Restart the host for the reviewer model to take effect: openbutler daemon restart" }
                    ]
                }),
            )
        })
    };
    let _server = serve(&dir, responder);

    let text = execute(
        permissions_command(
            Some("auto-review"),
            Some(45),
            Some(30),
            Some("mock/model-x"),
        ),
        &dir,
    )
    .await
    .unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        seen.lock().unwrap().clone(),
        Some(with_identity(json!({
            "mode": "auto-review",
            "reviewTimeoutSeconds": 45,
            "approvalTimeoutSeconds": 30,
            "reviewModel": "mock/model-x"
        })))
    );
    assert_eq!(
        &lines[0][25..],
        "Approve for me (Auto-review outside workspace)"
    );
    assert_eq!(
        lines[6],
        "\u{2714} Saved Approve for me (Auto-review outside workspace) mode."
    );
    assert_eq!(lines[7], "\u{2714} Auto-review timeout set to 45 seconds.");
    assert_eq!(lines[8], "\u{2714} Approval timeout set to 30 seconds.");
    assert_eq!(lines[9], "\u{2714} Auto-review model set to mock/model-x.");
    assert_eq!(
        lines[10],
        "\u{b7} Restart the host for the reviewer model to take effect: openbutler daemon restart"
    );
}

#[tokio::test]
async fn permissions_surfaces_the_daemons_refusal() {
    let dir = unique_dir("permissions-refusal");
    let responder: Responder = Arc::new(|request: &DaemonRequest| DaemonResponse::Failure {
        version: DAEMON_PROTOCOL_VERSION,
        id: request.id.clone(),
        ok: false,
        error: "--review-timeout must be a whole number of seconds between 5 and 600.".to_owned(),
    });
    let _server = serve(&dir, responder);

    let error = execute(permissions_command(None, Some(4), None, None), &dir)
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "--review-timeout must be a whole number of seconds between 5 and 600."
    );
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

/// A scripted terminal: queued answers (None = EOF), captured transcript.
struct ScriptTerm {
    answers: std::collections::VecDeque<Option<String>>,
    transcript: Vec<String>,
}

impl ScriptTerm {
    fn new(answers: Vec<Option<&str>>) -> Self {
        Self {
            answers: answers
                .into_iter()
                .map(|answer| answer.map(str::to_owned))
                .collect(),
            transcript: Vec::new(),
        }
    }
}

impl openbutler_cli::commands::setup::Term for ScriptTerm {
    fn write(&mut self, text: &str) {
        self.transcript.push(text.to_owned());
    }

    fn read_line(&mut self, prompt: &str) -> Option<String> {
        self.transcript.push(prompt.to_owned());
        self.answers.pop_front().flatten()
    }

    fn read_password(&mut self, prompt: &str) -> Option<String> {
        self.transcript.push(prompt.to_owned());
        self.answers.pop_front().flatten()
    }
}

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
            error: "Unknown provider \"nope\". Configure it first with openbutler setup."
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
        Command::Mcp {
            action: Some("list".to_owned()),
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
async fn mcp_without_a_terminal_lists_and_says_so() {
    let dir = unique_dir("mcp-notty");
    let responder: Responder = Arc::new(|request| {
        success(
            request,
            json!({
                "servers": [],
                "lines": [{ "tone": "info", "text": "No MCP servers configured." }]
            }),
        )
    });
    let _server = serve(&dir, responder);

    // The test process has no terminal on stdin, so add degrades to the
    // source's read-only path plus its hint.
    let text = execute(
        Command::Mcp {
            action: Some("add".to_owned()),
        },
        &dir,
    )
    .await
    .unwrap();
    assert!(text.contains("No MCP servers configured."), "{text:?}");
    assert!(
        text.ends_with("Use an interactive terminal with openbutler mcp to add or remove servers."),
        "{text:?}"
    );
}

#[tokio::test]
async fn mcp_refuses_an_unknown_subcommand() {
    let dir = unique_dir("mcp-usage");
    let error = execute(
        Command::Mcp {
            action: Some("frobnicate".to_owned()),
        },
        &dir,
    )
    .await
    .expect_err("a refusal");
    assert_eq!(error.to_string(), "Usage: openbutler mcp [list|add|remove]");
}

// --- user add ---------------------------------------------------------------

/// Answers from a script and claims a terminal, so the masked prompts stay
/// exercised without a real tty.
struct ScriptedPrompt(Vec<String>);

impl openbutler_cli::commands::connect::SecretPrompt for ScriptedPrompt {
    fn is_interactive(&self) -> bool {
        true
    }

    fn ask(&mut self, _label: &str) -> Result<String, CliError> {
        Ok(self.0.remove(0))
    }
}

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

/// The fixture answer `admin.backup` returns: the composed screen and the
/// report fields, exactly as the host answers them. Each test binds its own
/// one-shot server, so the responder is built per test.
fn backup_responder() -> Responder {
    Arc::new(|request: &DaemonRequest| match request.action.as_str() {
        "admin.backup" => success(
            request,
            json!({
                "path": "/ob/backups/20261130-183000",
                "entries": [{ "name": "state.db", "bytes": 4096 }],
                "bytes": 4096,
                "database": "ok",
                "lines": [
                    {
                        "tone": "success",
                        "text": "Backup written to /ob/backups/20261130-183000"
                    },
                    {
                        "tone": "info",
                        "text": "Restore with the host stopped: replace the data directory with this folder."
                    }
                ]
            }),
        ),
        other => panic!("unexpected action {other}"),
    })
}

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

/// `daemon update` follows the same rule the whole surface follows now:
/// a registered host that is down is reported truthfully - the verb never
/// starts a local host to cover for it (the copy `ask_live` used to keep).
#[tokio::test]
async fn daemon_update_on_a_down_registered_host_reports_it() {
    let dir = unique_dir("update-down-host");
    let target =
        openbutler_protocol::BackendTarget::new("127.0.0.1", 1, "cli-test", "2026-12-01T00:00:00Z");
    let session = openbutler_client::remote::StoredSession {
        session_id: "ses-TEST".to_owned(),
        token: "obt_test".to_owned(),
        expires_at: "2099-01-01T00:00:00Z".to_owned(),
    };
    openbutler_client::remote::save(&dir, &target, &session).expect("store the backend");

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
fn notifications_responder() -> (Responder, std::sync::Arc<std::sync::Mutex<Vec<Value>>>) {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let seen_in = std::sync::Arc::clone(&seen);
    let responder: Responder = Arc::new(move |request: &DaemonRequest| {
        seen_in
            .lock()
            .unwrap()
            .push(json!({ "action": request.action, "payload": request.payload }));
        match request.action.as_str() {
            "notifications.list" => success(
                request,
                json!({
                    "notifications": [
                        {
                            "id": "notif-aaaaaaaa",
                            "kind": "update.available",
                            "level": "info",
                            "title": "A new release exists",
                            "body": "v0.0.12 is out.",
                            "source": "daemon",
                            "createdAt": "2026-12-01T16:00:00.000Z",
                            "read": false
                        }
                    ],
                    "unread": 3,
                    "lines": [
                        { "tone": "info", "text": "○ A new release exists  notif-aaaaaaaa" },
                        { "tone": "plain", "text": "● Older notice  notif-bbbbbbbb" }
                    ]
                }),
            ),
            "notifications.mark-read" => success(request, json!({ "marked": 1 })),
            other => panic!("unexpected action {other}"),
        }
    });
    (responder, seen)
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

/// The fixture answer `logs.query` returns plus a record of the request
/// payloads it saw, so a test can pin what the client put on the wire.
fn log_responder() -> (Responder, std::sync::Arc<std::sync::Mutex<Vec<Value>>>) {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let seen_in = std::sync::Arc::clone(&seen);
    let responder: Responder = Arc::new(move |request: &DaemonRequest| {
        seen_in
            .lock()
            .unwrap()
            .push(json!({ "action": request.action, "payload": request.payload }));
        match request.action.as_str() {
            "logs.query" => success(
                request,
                json!({
                    "records": [
                        {
                            "schema": 1,
                            "event": "door.first_event_timeout",
                            "eventid": "log-aaaaaaaaaaaaaaaa",
                            "ts": "2026-01-01T00:00:00.000Z",
                            "level": "error",
                            "title": "door.first_event_timeout",
                            "description": "No event arrived before the first-event deadline.",
                            "code": "FirstEventTimeout",
                            "category": "door",
                            "session": "ses-CAFEBABE1",
                            "source": "daemon",
                            "extra": { "call": "c-1" }
                        },
                        {
                            "schema": 1,
                            "event": "host.started",
                            "eventid": "log-bbbbbbbbbbbbbbbb",
                            "ts": "2026-11-30T19:00:00.000Z",
                            "level": "info",
                            "title": "host.started",
                            "description": "The daemon process started and holds its entry lock.",
                            "code": "",
                            "category": "host",
                            "source": "daemon"
                        }
                    ]
                }),
            ),
            "logs.set-level" => success(
                request,
                json!({
                    "enabled": true,
                    "level": "debug",
                    "categories": { "door": "trace" }
                }),
            ),
            other => panic!("unexpected action {other}"),
        }
    });
    (responder, seen)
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

/// The fixture answers `user.list` / `user.add` / `user.remove` return plus
/// a record of the request payloads it saw.
fn user_responder() -> (Responder, std::sync::Arc<std::sync::Mutex<Vec<Value>>>) {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let seen_in = std::sync::Arc::clone(&seen);
    let responder: Responder = Arc::new(move |request: &DaemonRequest| {
        seen_in
            .lock()
            .unwrap()
            .push(json!({ "action": request.action, "payload": request.payload }));
        match request.action.as_str() {
            "user.list" => success(
                request,
                json!({
                    "users": [
                        {
                            "id": "usr-OWNER00001",
                            "username": "owner",
                            "role": "admin",
                            "enabled": true,
                            "createdAt": "2026-12-01T10:00:00.000Z"
                        },
                        {
                            "id": "usr-MEMBER0001",
                            "username": "guest",
                            "role": "member",
                            "enabled": false,
                            "createdAt": "2026-12-02T00:00:00.000Z"
                        }
                    ],
                    "lines": [
                        { "tone": "plain", "text": "accounts:  2" },
                        { "tone": "plain", "text": "  owner        admin    enabled" },
                        { "tone": "plain", "text": "  guest        member   disabled" }
                    ]
                }),
            ),
            "user.remove" => success(
                request,
                json!({
                    "username": "alice",
                    "lines": [
                        {
                            "tone": "success",
                            "text": "Account alice removed with its sessions."
                        }
                    ]
                }),
            ),
            other => panic!("unexpected action {other}"),
        }
    });
    (responder, seen)
}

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
