#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `connect` and the stored backend, end to end over loopback TCP.
//!
//! The fake host speaks the real envelope: it answers `login` with the
//! contract's `LoginSuccess`, `auth` with `authenticated`, and `status` with the
//! host's own screen. That pins the client's side of the contract — the frame
//! it sends, the two files it writes, and the single sentence it adds.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use openbutler_cli::commands::connect::{self, SecretPrompt};
use openbutler_cli::commands::{login, logout, session};
use openbutler_cli::{CliError, Command, execute};
use openbutler_client::remote::{self, StoredSession};
use openbutler_protocol::{
    AccountFile, BackendTarget, DaemonResponse, FrameDecoder, MAX_DAEMON_FRAME_BYTES,
    SESSION_REFUSED,
};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

const SESSION_TOKEN: &str = "obt_test_session";

type Seen = Arc<Mutex<Vec<Value>>>;

fn unique_dir(tag: &str) -> PathBuf {
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "ob-cli-connect-{tag}-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Binds a loopback listener and answers `connections` connections with the
/// contract's shapes, recording every request frame it saw.
async fn serve(connections: usize) -> (SocketAddr, Seen) {
    serve_behavior(connections, false).await
}

/// The same host, but the stored token is refused - the state a client
/// reaches after the session expired or was revoked.
async fn serve_refusing_auth(connections: usize) -> (SocketAddr, Seen) {
    serve_behavior(connections, true).await
}

async fn serve_behavior(connections: usize, refuse_auth: bool) -> (SocketAddr, Seen) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&seen);
    tokio::spawn(async move {
        for _ in 0..connections {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let seen = Arc::clone(&recorded);
            tokio::spawn(async move {
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                while let Some(message) = socket.next().await {
                    // A client may drop without the closing handshake (the
                    // refused-sign-in path does); that ends the exchange,
                    // it is not a protocol fault here.
                    let Ok(message) = message else {
                        break;
                    };
                    let payload = match message {
                        Message::Text(text) => text.as_str().as_bytes().to_vec(),
                        Message::Binary(bytes) => bytes.to_vec(),
                        _ => continue,
                    };
                    let mut decoder = FrameDecoder::new(MAX_DAEMON_FRAME_BYTES);
                    for frame in decoder.append(&payload).unwrap() {
                        let value: Value = serde_json::from_slice(&frame).unwrap();
                        seen.lock().unwrap().push(value.clone());
                        let id = value["id"].as_str().unwrap_or_default().to_owned();
                        let action = value["action"].as_str().unwrap_or_default().to_owned();
                        let response = match action.as_str() {
                            "login" => success(
                                id,
                                json!({
                                    "deviceId": "dev-1",
                                    "token": SESSION_TOKEN,
                                    "expiresAt": "2026-12-27T09:00:00.000Z"
                                }),
                            ),
                            "auth" if refuse_auth => DaemonResponse::Failure {
                                version: openbutler_protocol::DAEMON_PROTOCOL_VERSION,
                                id,
                                ok: false,
                                error: SESSION_REFUSED.to_owned(),
                            },
                            "auth" => success(id, json!({ "authenticated": true })),
                            "auth.logout" => success(
                                id,
                                json!({
                                    "revoked": true,
                                    "lines": [{
                                        "tone": "success",
                                        "text": "Signed out; this device's session is revoked."
                                    }]
                                }),
                            ),
                            "status" => success(
                                id,
                                json!({
                                    "pid": 21104,
                                    "startedAt": "2026-11-15T20:41:21.790Z",
                                    "entry": "/opt/openbutler/cli.js",
                                    "workspaceCount": 3,
                                    "connectedClients": 2,
                                    "schedules": 0,
                                    "telegram": {
                                        "state": "disabled",
                                        "paired": false,
                                        "username": null,
                                        "error": null
                                    },
                                    "lines": [{ "tone": "plain", "text": "host line" }]
                                }),
                            ),
                            "whoami" => {
                                success(id, json!({ "line": "owner (laptop) - admin - via tcp" }))
                            }
                            other => DaemonResponse::Failure {
                                version: openbutler_protocol::DAEMON_PROTOCOL_VERSION,
                                id,
                                ok: false,
                                error: format!("unexpected action {other}"),
                            },
                        };
                        let mut bytes = serde_json::to_vec(&response).unwrap();
                        bytes.push(b'\n');
                        socket
                            .send(Message::Text(String::from_utf8(bytes).unwrap().into()))
                            .await
                            .unwrap();
                    }
                }
            });
        }
    });
    (addr, seen)
}

fn success(id: String, result: Value) -> DaemonResponse {
    DaemonResponse::Success {
        version: openbutler_protocol::DAEMON_PROTOCOL_VERSION,
        id,
        ok: true,
        result,
    }
}

/// A prompt that answers from a script and claims a terminal.
struct Script {
    answers: Vec<String>,
    interactive: bool,
}

impl Script {
    fn new(answers: &[&str]) -> Self {
        Self {
            answers: answers.iter().map(|answer| (*answer).to_owned()).collect(),
            interactive: true,
        }
    }

    fn headless() -> Self {
        Self {
            answers: Vec::new(),
            interactive: false,
        }
    }
}

impl SecretPrompt for Script {
    fn is_interactive(&self) -> bool {
        self.interactive
    }

    fn ask(&mut self, _label: &str) -> Result<String, CliError> {
        Ok(self.answers.remove(0))
    }
}

fn store(dir: &std::path::Path, addr: SocketAddr) {
    let target = BackendTarget::new(
        addr.ip().to_string(),
        addr.port(),
        "laptop",
        "2026-11-27T09:00:00.000Z",
    );
    let session = StoredSession {
        session_id: "dev-1".to_owned(),
        token: SESSION_TOKEN.to_owned(),
        expires_at: "2026-12-27T09:00:00.000Z".to_owned(),
    };
    remote::save(dir, &target, &session).unwrap();
}

#[tokio::test]
async fn connect_stores_the_target_and_the_session_and_prints_the_host_screen() {
    let dir = unique_dir("login");
    // Two connections: the registration probe, then the sign-in itself.
    let (addr, seen) = serve(2).await;
    let mut prompt = Script::new(&["correct horse battery"]);

    let text = connect::run(
        &dir,
        Some(addr.to_string()),
        Some("owner".to_owned()),
        false,
        false,
        &mut prompt,
    )
    .await
    .expect("sign-in succeeds");

    let frames = seen.lock().unwrap().clone();
    assert_eq!(frames[0]["action"], "login", "the first frame signs in");
    assert_eq!(frames[0]["username"], "owner");
    assert_eq!(frames[0]["password"], "correct horse battery");
    assert!(
        frames[0]["device"]
            .as_str()
            .is_some_and(|label| !label.is_empty()),
        "the client names itself for `device list`"
    );
    assert_eq!(
        frames[1]["action"], "whoami",
        "the identity line comes from the host"
    );

    assert!(
        text.contains("owner (laptop) - admin - via tcp"),
        "the host's identity line is printed: {text}"
    );

    let target = std::fs::read_to_string(dir.join(remote::BACKEND_FILE)).expect("backend file");
    assert!(
        !target.contains(SESSION_TOKEN),
        "the target file must never hold the credential"
    );
    let backend: Value = serde_json::from_str(&target).unwrap();
    assert_eq!(backend["port"], addr.port());
    assert!(
        backend.get("username").is_none(),
        "the account lives in its own file, not the target"
    );
    let account = std::fs::read_to_string(dir.join(remote::ACCOUNT_FILE)).expect("account file");
    assert!(account.contains("owner"), "the account names who signs in");

    let credential =
        std::fs::read_to_string(dir.join(remote::CREDENTIAL_FILE)).expect("credential file");
    assert!(
        credential.contains(SESSION_TOKEN),
        "the session lives in its own file"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_stored_backend_routes_later_commands_over_tcp() {
    let dir = unique_dir("routed");
    let (addr, seen) = serve(1).await;
    store(&dir, addr);

    let text = execute(Command::Info { json: false }, &dir)
        .await
        .expect("status runs remotely");
    assert!(text.contains("host line"), "the host's screen is printed");

    let frames = seen.lock().unwrap().clone();
    assert_eq!(
        frames[0]["action"], "auth",
        "a stored backend authenticates first"
    );
    assert_eq!(frames[0]["token"], SESSION_TOKEN);
    assert_eq!(frames[1]["action"], "status");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn saving_again_replaces_the_credential_and_restores_private_permissions() {
    let dir = unique_dir("credential-rewrite");
    let target = BackendTarget::new(
        "127.0.0.1".to_owned(),
        45280,
        "laptop".to_owned(),
        "2026-11-27T09:00:00.000Z".to_owned(),
    );
    let mut session = StoredSession {
        session_id: "dev-1".to_owned(),
        token: SESSION_TOKEN.to_owned(),
        expires_at: "2026-12-27T09:00:00.000Z".to_owned(),
    };
    remote::save(&dir, &target, &session).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            dir.join(remote::CREDENTIAL_FILE),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
    }

    session.token = "obt_replacement_session".to_owned();
    remote::save(&dir, &target, &session).unwrap();
    assert_eq!(
        remote::load(&dir).unwrap(),
        Some(openbutler_client::remote::StoredBackend { target, session })
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join(remote::CREDENTIAL_FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn forget_removes_both_files() {
    let dir = unique_dir("forget");
    let (addr, _seen) = serve(0).await;
    store(&dir, addr);

    let mut prompt = Script::headless();
    let text = connect::run(&dir, None, None, true, false, &mut prompt)
        .await
        .expect("forget succeeds");

    assert!(text.contains("no longer has a stored backend"), "{text}");
    assert!(!dir.join(remote::BACKEND_FILE).exists(), "target removed");
    assert!(
        !dir.join(remote::CREDENTIAL_FILE).exists(),
        "session removed"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// A half-stored backend is routed, never ignored: a target on this
/// machine with no session answers on the machine's own door (the pipe,
/// where the machine identity needs no session), and a remote target
/// with no session is still the sign-in refusal - never an answer from
/// a different host than the owner registered.
#[tokio::test]
async fn a_half_stored_backend_is_routed_not_ignored() {
    // Loopback: honored through the pipe; with no host running the
    // screen says so instead of demanding a sign-in.
    let dir = unique_dir("half-local");
    let target = BackendTarget::new(
        "127.0.0.1".to_owned(),
        50_000,
        "laptop".to_owned(),
        "2026-11-27T09:00:00.000Z",
    );
    std::fs::write(
        dir.join(remote::BACKEND_FILE),
        serde_json::to_string(&target).unwrap(),
    )
    .unwrap();

    let text = execute(Command::Info { json: false }, &dir)
        .await
        .expect("the machine's own door answers");
    assert!(text.contains("no host is running"), "{text}");

    // Remote: the session is missing where it can only come from a
    // sign-in, so the refusal names the sign-in.
    let dir = unique_dir("half-remote");
    let target = BackendTarget::new(
        "100.64.0.5".to_owned(),
        50_000,
        "laptop".to_owned(),
        "2026-11-27T09:00:00.000Z",
    );
    std::fs::write(
        dir.join(remote::BACKEND_FILE),
        serde_json::to_string(&target).unwrap(),
    )
    .unwrap();

    let error = execute(Command::Info { json: false }, &dir)
        .await
        .expect_err("a remote target without a credential must not be used");
    let message = error.to_string();
    assert!(
        message.contains("signed out") && message.contains("openbutler login"),
        "the sign-in state says sign in, not that a file is broken: {message}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn connect_without_a_terminal_is_refused_before_dialing() {
    let dir = unique_dir("headless");
    let mut prompt = Script::headless();
    let error = connect::run(
        &dir,
        Some("127.0.0.1:1".to_owned()),
        Some("owner".to_owned()),
        false,
        false,
        &mut prompt,
    )
    .await
    .expect_err("no terminal, no prompt");
    assert_eq!(error.to_string(), connect::TTY_REFUSAL);
    assert!(
        !dir.join(remote::BACKEND_FILE).exists(),
        "a refused connect writes nothing"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_piped_password_skips_the_prompt_and_reads_the_line() {
    let dir = unique_dir("password-stdin");
    // Registration probe first, then the sign-in with the piped line.
    let (addr, seen) = serve(2).await;
    // A headless terminal must not be asked: the line comes from the source
    // and travels verbatim to the host - the same promise `admin create`
    // and `user add` keep behind --password-stdin.
    let mut prompt = Script::headless();
    connect::run_with_source(
        &dir,
        Some(addr.to_string()),
        Some("owner".to_owned()),
        false,
        true,
        &mut &b"piped secret\n"[..],
        &mut prompt,
    )
    .await
    .expect("the piped password signs in");

    let frames = seen.lock().unwrap().clone();
    assert_eq!(frames[0]["action"], "login");
    assert_eq!(frames[0]["password"], "piped secret", "verbatim line");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn connect_without_a_username_only_registers() {
    let dir = unique_dir("register");
    // The registration probe needs the upgrade to succeed; it sends nothing.
    let (addr, seen) = serve(1).await;
    let mut prompt = Script::headless();

    let text = connect::run(
        &dir,
        Some(addr.to_string()),
        None,
        false,
        false,
        &mut prompt,
    )
    .await
    .expect("registration succeeds without a terminal");

    assert!(
        text.contains(&format!("This client now points at {addr}")),
        "the registration names the address: {text}"
    );
    assert!(
        text.contains("openbutler login"),
        "the way in is named: {text}"
    );
    assert!(
        dir.join(remote::BACKEND_FILE).exists(),
        "the target is stored"
    );
    assert!(
        !dir.join(remote::CREDENTIAL_FILE).exists(),
        "no session is minted by registration"
    );
    assert!(
        seen.lock().unwrap().is_empty(),
        "registration sends no frames - the upgrade is the proof"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn login_stores_the_session_and_the_account() {
    let dir = unique_dir("login-cmd");
    // The budget carries one spare connection: a successful login
    // best-effort starts the local executor, which dials this host
    // with its hello before the repeat-sign-in check runs.
    let (addr, seen) = serve(6).await;
    connect::run(
        &dir,
        Some(addr.to_string()),
        None,
        false,
        false,
        &mut Script::headless(),
    )
    .await
    .expect("register first");

    // First sign-in names the account; the piped line is the password.
    let text = login::run_with_source(
        &dir,
        Some("owner".to_owned()),
        true,
        &mut &b"piped secret\n"[..],
        &mut Script::headless(),
    )
    .await
    .expect("login succeeds");
    assert!(
        text.contains("owner (laptop) - admin - via tcp"),
        "the host's identity line proves it: {text}"
    );
    assert!(dir.join(remote::CREDENTIAL_FILE).exists(), "session stored");
    let account = std::fs::read_to_string(dir.join(remote::ACCOUNT_FILE)).expect("account file");
    assert!(account.contains("owner"), "the account names who signed in");

    // A repeat sign-in is refused by THIS client, before any dial:
    // the credential this client holds is the session, so asking the
    // host again would only mint a duplicate to replace. (A client
    // that LOST its credential signs in freely - the host replaces.
    // This is the owner's live-test finding: repeated logins answered
    // success every time.)
    let error = login::run_with_source(
        &dir,
        None,
        true,
        &mut &b"piped secret\n"[..],
        &mut Script::headless(),
    )
    .await
    .expect_err("the stored credential refuses the repeat sign-in");
    assert_eq!(
        error.to_string(),
        "Already signed in on that device; sign out first (openbutler logout)."
    );
    let frames = seen.lock().unwrap().clone();
    let logins = frames
        .iter()
        .filter(|frame| frame["action"] == "login")
        .count();
    assert_eq!(logins, 1, "no second sign-in frame ever left the client");

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn logout_renders_the_hosts_line_and_keeps_the_registration() {
    let dir = unique_dir("logout-cmd");
    let (addr, seen) = serve(3).await;
    store(&dir, addr);
    remote::save_account(&dir, &AccountFile::new("owner", "2026-12-05T00:00:00.000Z")).unwrap();

    let text = logout::run(&dir, false).await.expect("sign-out succeeds");

    // The sentence is the host's, rendered verbatim.
    assert!(
        text.contains("Signed out; this device's session is revoked."),
        "the host's own line is what prints: {text}"
    );
    assert!(
        !dir.join(remote::CREDENTIAL_FILE).exists(),
        "the local session is gone"
    );
    assert!(
        dir.join(remote::BACKEND_FILE).exists(),
        "the registration stays"
    );
    assert!(
        dir.join(remote::ACCOUNT_FILE).exists(),
        "the account stays for the next login"
    );

    let frames = seen.lock().unwrap().clone();
    assert_eq!(
        frames[0]["action"], "auth",
        "the session authenticates first"
    );
    assert_eq!(
        frames[1]["action"], "auth.logout",
        "the sign-out travels as the catalogued action"
    );
    // The admission frame is the client ring's own lane; the request
    // behind it is this client's, so it names itself for the roster.
    assert_eq!(
        frames[1]["clientName"],
        env!("CARGO_PKG_NAME"),
        "the non-admission frame carries this client's package name"
    );
    assert_eq!(
        frames[1]["clientVersion"],
        env!("CARGO_PKG_VERSION"),
        "the non-admission frame carries this build's version"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn an_expired_session_prompts_once_and_signs_in_again() {
    let dir = unique_dir("reauth");
    let (addr, seen) = serve_refusing_auth(3).await;
    store(&dir, addr);
    remote::save_account(&dir, &AccountFile::new("owner", "2026-12-05T00:00:00.000Z")).unwrap();

    let mut prompt = Script::new(&["correct horse battery"]);
    let client = session::open_with(&dir, &mut prompt)
        .await
        .expect("the refused session is re-entered with one prompt");
    drop(client);

    let frames = seen.lock().unwrap().clone();
    assert_eq!(
        frames[0]["action"], "auth",
        "the stored token is tried first"
    );
    // The refusal itself is why a login frame exists at all: with an
    // accepted session `open_with` returns without prompting.
    assert_eq!(frames[1]["action"], "login", "one prompt, one sign-in");
    assert_eq!(
        frames[1]["password"], "correct horse battery",
        "the answer travels verbatim"
    );
    assert_eq!(
        frames[1]["username"], "owner",
        "the stored account names who is signing in"
    );
    assert!(
        dir.join(remote::CREDENTIAL_FILE).exists(),
        "the fresh session is stored"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

/// The single rule for subcommands: `mcp add` belongs to this machine, so
/// a registered backend - even one that answers - is refused before any
/// dial, not after the daemon turns the command away.
#[tokio::test]
async fn a_local_subcommand_refuses_a_registered_backend_before_dialing() {
    let dir = unique_dir("mcp-local");
    let (addr, _seen) = serve(1).await;
    store(&dir, addr);

    let error = match openbutler_cli::commands::session::connect_for_sub(
        &dir,
        "mcp.manage",
        Some("add"),
        &openbutler_cli::commands::session::NoopEnsure,
    )
    .await
    {
        Ok(_) => panic!("a local subcommand never dials a registered backend"),
        Err(error) => error,
    };
    let message = error.to_string();
    assert!(message.contains("Drop the registration"), "{message}");

    let _ = std::fs::remove_dir_all(&dir);
}
