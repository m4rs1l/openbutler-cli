//! S1 end-to-end pins: the CLI against a contract-shaped fake daemon on
//! the endpoint the client itself derives. The fake speaks the real
//! envelope (protocol types only), so these tests pin dialing,
//! correlation, rendering, and the failure paths without a real daemon.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use openbutler_cli::{
    ActionsCommand, CliError, Command, ConfigCommand, DaemonCommand, DeviceCommand, EventsCommand,
    McpCommand, ModelsCommand, NotificationsCommand, OnOff, PolicyCommand, ProvidersCommand,
    RulesCommand, SessionsCommand, UserCommand, commands, execute,
};
use openbutler_client::remote;
use openbutler_protocol::{
    DAEMON_PROTOCOL_VERSION, DaemonRequest, DaemonResponse, DaemonStatus, FrameDecoder,
    MAX_DAEMON_FRAME_BYTES,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

mod accounts;
mod auth;
mod daemon;
mod providers;
mod screens;
mod session;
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
        sandbox_mode: None,
        approval_policy: None,
        approvals_reviewer: None,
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
        sandbox_mode: None,
        approval_policy: None,
        approvals_reviewer: None,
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
/// A canned `usage.report` answer — the daemon's shape, lines included.
fn usage_report(label: &str, days: Value, summary: Value, lines: Vec<&str>) -> Value {
    json!({
        "label": label,
        "summary": summary,
        "days": days,
        "lines": lines,
    })
}
fn empty_policy_set() -> commands::policy::SetArgs {
    commands::policy::SetArgs {
        sandbox: None,
        approval: None,
        approval_granular: Vec::new(),
        reviewer: None,
        review_timeout: None,
        approval_timeout: None,
        review_model: None,
        session: None,
        host: false,
    }
}
fn policy_set_command(set: commands::policy::SetArgs) -> Command {
    Command::Policy {
        command: Some(PolicyCommand::Set {
            sandbox: set.sandbox,
            approval: set.approval,
            approval_granular: set.approval_granular,
            reviewer: set.reviewer,
            review_timeout: set.review_timeout,
            approval_timeout: set.approval_timeout,
            review_model: set.review_model,
            session: set.session,
            host: set.host,
        }),
    }
}
fn policy_defaults() -> Value {
    json!({
        "lines": [
            { "tone": "plain", "text": "  Sandbox mode           Workspace-write" },
            { "tone": "plain", "text": "  Approval policy        On request" },
            { "tone": "plain", "text": "  Approvals reviewer     User" },
            { "tone": "plain", "text": "  Review timeout         15 seconds (default)" },
            { "tone": "plain", "text": "  Approval timeout       120 seconds (default)" },
            { "tone": "plain", "text": "  Review model           (main model)" },
            { "tone": "info", "text": "Set the account seed with: openbutler policy set --sandbox read-only" }
        ]
    })
}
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
impl openbutler_cli::commands::terminal::Term for ScriptTerm {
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
