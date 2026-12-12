//! The framed client: one connection, one request at a time.
//!
//! Frames, envelope shapes, and every validation rule come from
//! `openbutler-protocol`; this module only owns transport (dialing the
//! derived endpoint, or upgrading to the stored backend over the WebSocket, and
//! moving bytes)
//! and the correlation check the envelope does not perform on the client side
//! (response id echoes the request id).
//!
//! Resolution order: a stored backend wins, so a client that signed in with
//! `connect` keeps talking to that host; without one, the derived local
//! endpoint is dialed and no admission frame is sent. There is no silent
//! fallback in either direction — a stored backend that fails to authenticate
//! is an error, never a quiet question to the local socket.

use std::path::Path;

use futures_util::{SinkExt, StreamExt};
use openbutler_protocol::BackendTarget;
use openbutler_protocol::auth::LoginSuccess;
use openbutler_protocol::constants::{
    ATTACH_REQUEST_TIMEOUT_MS, AUTH_HANDSHAKE_TIMEOUT_MS, CLIENT_CONNECT_TIMEOUT_MS,
    HOST_LOAD_DEADLINE_MS, REQUEST_TIMEOUT_MS,
};
use openbutler_protocol::endpoint::ResolvedEndpoint;
use openbutler_protocol::payload::check_json_budget;
use openbutler_protocol::{
    DAEMON_PROTOCOL_VERSION, DaemonEvent, DaemonRequest, DaemonResponse, FrameDecoder,
    MAX_DAEMON_FRAME_BYTES, ValidationError, validate_event, validate_response,
};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

/// Transport failures with the context a human needs to act.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// Nothing is listening where this data directory points.
    #[error("{}", display_unreachable(.endpoint, .data_dir))]
    Unreachable {
        endpoint: String,
        /// The local pipe's directory; `None` for a remote host, whose data
        /// directory this client does not know.
        data_dir: Option<String>,
        #[source]
        source: std::io::Error,
    },
    /// The socket spoke but the exchange failed.
    #[error("daemon I/O failed: {0}")]
    Io(#[from] std::io::Error),
    /// A frame breached the contract cap or split badly.
    #[error("daemon frame error: {0}")]
    Frame(#[from] openbutler_protocol::FrameError),
    /// A frame was not JSON.
    #[error("daemon sent a frame that is not JSON")]
    Json(#[from] serde_json::Error),
    /// The response settled a different request (or arrived malformed).
    #[error("daemon answered a different request id (expected {expected})")]
    CorrelationMismatch { expected: String },
    /// A response frame where only events belong (the run loop's lane).
    #[error("daemon sent an unexpected response frame (id {id})")]
    StrayResponse { id: String },
    /// The response failed the envelope's own response gate.
    #[error("daemon response violates the contract: {0}")]
    Response(#[from] ValidationError),
    /// A request exceeded its transport deadline.
    #[error("daemon request {action} timed out after {timeout_ms} ms")]
    Timeout { action: String, timeout_ms: u64 },
    /// The stored backend cannot be used (the message names the file).
    #[error("{0}")]
    Backend(String),
    /// The host answered an admission step with its own refusal sentence.
    #[error("{0}")]
    Refused(String),
    /// An admission answer did not carry what the contract promises.
    #[error("daemon admission answer is malformed")]
    Handshake,
    /// The TCP address could not be parsed into `host:port`.
    #[error("`{0}` is not a host and port, e.g. 100.64.0.5:45280")]
    Address(String),
}

/// One sentence for a registered host that does not answer. Every verb
/// that dials a stored backend says exactly this - the connection rule's
/// own words, so the surface never invents a second version.
pub fn unreachable_sentence(endpoint: &str) -> String {
    format!(
        "The registered host at {endpoint} is not answering. Bring it back with `openbutler restart`."
    )
}

/// The sentence for a refused connection. The data directory belongs only
/// to a local pipe (it is where the door file lives); a remote endpoint is
/// some other machine, and its directory is not this client's to name.
fn display_unreachable(endpoint: &str, data_dir: &Option<String>) -> String {
    match data_dir {
        Some(directory) => format!(
            "cannot connect to the daemon at {endpoint} — is it running? (data dir: {directory})"
        ),
        None => unreachable_sentence(endpoint),
    }
}

/// One stream per transport; both speak the same framed bytes.
enum Transport {
    Local(Stream),
    Remote(Box<RemoteSocket>),
}

/// A WebSocket seen as the byte stream the local door carries: one message
/// per frame, newline included.
struct RemoteSocket {
    ws: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    pending: Vec<u8>,
    at: usize,
}

impl RemoteSocket {
    async fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        loop {
            if self.at < self.pending.len() {
                let take = (self.pending.len() - self.at).min(buffer.len());
                buffer[..take].copy_from_slice(&self.pending[self.at..self.at + take]);
                self.at += take;
                if self.at == self.pending.len() {
                    self.pending.clear();
                    self.at = 0;
                }
                return Ok(take);
            }
            match self.ws.next().await {
                None => return Ok(0),
                Some(Err(error)) => return Err(std::io::Error::other(error.to_string())),
                Some(Ok(Message::Binary(bytes))) => {
                    self.pending = bytes.to_vec();
                    self.at = 0;
                }
                Some(Ok(Message::Text(text))) => {
                    self.pending = text.as_str().as_bytes().to_vec();
                    self.at = 0;
                }
                Some(Ok(Message::Close(_))) => return Ok(0),
                Some(Ok(_)) => {}
            }
        }
    }

    async fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        let frame = String::from_utf8_lossy(bytes).into_owned();
        self.ws
            .send(Message::Text(frame.into()))
            .await
            .map_err(|error| std::io::Error::other(error.to_string()))
    }
}

impl Transport {
    async fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Transport::Local(stream) => stream.read(buffer).await,
            Transport::Remote(stream) => stream.read(buffer).await,
        }
    }

    async fn write_all(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        match self {
            Transport::Local(stream) => stream.write_all(bytes).await,
            Transport::Remote(stream) => stream.write_all(bytes).await,
        }
    }
}

#[cfg(windows)]
type Stream = tokio::net::windows::named_pipe::NamedPipeClient;
#[cfg(not(windows))]
type Stream = tokio::net::UnixStream;

/// One live connection to the daemon.
pub struct Client {
    transport: Transport,
    decoder: FrameDecoder,
    buffer: Vec<u8>,
    /// Frames a single read completed but the caller has not asked for yet:
    /// one read can carry a burst (the host flushes a response and the events
    /// behind it back to back), and dropping the tail loses state changes.
    pending: std::collections::VecDeque<Vec<u8>>,
    data_dir: String,
    endpoint: String,
}

impl Client {
    /// Dials the stored backend when there is one, otherwise the derived
    /// local endpoint.
    pub async fn connect(data_dir: &Path) -> Result<Self, ClientError> {
        // The door a registered target answers on: with no session to
        // present, this machine's own pipe carries the machine's
        // identity - the local operator's authority, the way a local
        // socket does in every host product - so a fresh install can
        // create its first account without a sign-in loop. Anywhere
        // else keeps the remote route: never an answer from a
        // different host than the owner registered.
        if let Ok(Some(target)) = crate::remote::load_target(data_dir) {
            let session = crate::remote::load_session(data_dir).ok().flatten();
            if uses_local_door(&target, session.as_ref()) {
                return Self::connect_local(data_dir).await;
            }
        }
        match crate::remote::load(data_dir).map_err(ClientError::Backend)? {
            None => Self::connect_local_authenticated(data_dir).await,
            Some(stored) => {
                let address = address_of(&stored.target);
                let mut client = Self::dial_remote(&address, data_dir).await?;
                client.authenticate(&stored.session.token).await?;
                Ok(client)
            }
        }
    }

    /// Dials the control plane at its one pinned default beside the
    /// stored backend's host: the plane does not move with the door's
    /// own port - it is a product default from the protocol. Without a
    /// registered backend there is no remote plane to find.
    pub async fn connect_control_plane(data_dir: &Path) -> Result<Self, ClientError> {
        let stored = crate::remote::load(data_dir)
            .map_err(ClientError::Backend)?
            .ok_or_else(|| ClientError::Backend("There is no registered host.".to_owned()))?;
        let address = control_plane_address(&stored.target);
        let mut client = Self::dial_remote(&address, data_dir).await?;
        client.authenticate(&stored.session.token).await?;
        Ok(client)
    }

    /// Dials this machine's own control plane (loopback, the pinned port).
    /// The plane's loopback door demands the machine credential: the
    /// token file in the data directory only this machine's user can
    /// read — the peer address alone proves no OS user. Without the
    /// file (a plane that never generated one) a stored session is
    /// offered instead and rides the ordinary verification arm.
    pub async fn connect_local_plane(data_dir: &Path) -> Result<Self, ClientError> {
        let address = format!(
            "127.0.0.1:{}",
            openbutler_protocol::DEFAULT_CONTROL_PLANE_PORT
        );
        let mut client = Self::dial_remote(&address, data_dir).await?;
        // The frame needs a non-empty token to classify as `auth`.
        let plane_token = std::fs::read_to_string(data_dir.join("control-plane.token"))
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|token| !token.is_empty());
        let token = match plane_token {
            Some(token) => token,
            None => crate::remote::load_session(data_dir)
                .map_err(ClientError::Backend)?
                .map(|session| session.token)
                .unwrap_or_else(|| "local".to_owned()),
        };
        client.authenticate(&token).await?;
        Ok(client)
    }

    /// Dials this machine's own door and presents the stored session,
    /// when there is one: an ordinary command then arrives as the
    /// signed-in account - the same loop a remote registration has,
    /// TTL and all. With no stored session this is the plain
    /// machine-identity dial (the fresh-install bootstrap path).
    pub async fn connect_local_authenticated(data_dir: &Path) -> Result<Self, ClientError> {
        let mut client = Self::connect_local(data_dir).await?;
        if let Ok(Some(session)) = crate::remote::load_session(data_dir) {
            client.authenticate(&session.token).await?;
        }
        Ok(client)
    }

    /// Dials the local endpoint, skipping the stored backend. Host
    /// management (`daemon start|stop|restart|run`) uses this: those verbs
    /// are about this machine's process, never the remote one.
    pub async fn connect_local(data_dir: &Path) -> Result<Self, ClientError> {
        let resolved = openbutler_protocol::endpoint::endpoint_for(data_dir);
        let endpoint = resolved.socket_name();
        let connect = tokio::time::timeout(
            std::time::Duration::from_millis(CLIENT_CONNECT_TIMEOUT_MS),
            dial(&resolved),
        )
        .await
        .map_err(|_| {
            std::io::Error::new(std::io::ErrorKind::TimedOut, "the connection timed out")
        })?;
        let stream = connect.map_err(|source| ClientError::Unreachable {
            endpoint: endpoint.clone(),
            data_dir: Some(data_dir.display().to_string()),
            source,
        })?;
        Ok(Self::with_transport(
            Transport::Local(stream),
            data_dir,
            endpoint,
        ))
    }

    /// Upgrades to a remote host (`host:port`) without authenticating. The
    /// caller sends `login` or `auth` next; nothing is dispatched before that.
    pub async fn dial_remote(address: &str, data_dir: &Path) -> Result<Self, ClientError> {
        let url = format!("ws://{address}/ws");
        let upgrade = tokio::time::timeout(
            std::time::Duration::from_millis(CLIENT_CONNECT_TIMEOUT_MS),
            connect_async(&url),
        )
        .await
        .map_err(|_| ClientError::Unreachable {
            endpoint: address.to_owned(),
            data_dir: None,
            source: std::io::Error::new(std::io::ErrorKind::TimedOut, "the connection timed out"),
        })?
        .map_err(|error| ClientError::Unreachable {
            endpoint: address.to_owned(),
            data_dir: None,
            source: std::io::Error::other(error.to_string()),
        })?;
        Ok(Self::with_transport(
            Transport::Remote(Box::new(RemoteSocket {
                ws: upgrade.0,
                pending: Vec::new(),
                at: 0,
            })),
            data_dir,
            address.to_owned(),
        ))
    }

    fn with_transport(transport: Transport, data_dir: &Path, endpoint: String) -> Self {
        Self {
            transport,
            decoder: FrameDecoder::new(MAX_DAEMON_FRAME_BYTES),
            buffer: vec![0u8; 16 * 1024],
            pending: std::collections::VecDeque::new(),
            data_dir: data_dir.display().to_string(),
            endpoint,
        }
    }

    /// Presents a stored session as the connection's first frame.
    pub async fn authenticate(&mut self, token: &str) -> Result<(), ClientError> {
        let request = DaemonRequest::new("auth-handshake", "auth").with("token", token);
        let result = self.call_ok(&request).await?;
        if result.get("authenticated").and_then(Value::as_bool) != Some(true) {
            return Err(ClientError::Handshake);
        }
        Ok(())
    }

    /// Signs this connection in with the account credentials and returns the
    /// session the host issued.
    pub async fn login(
        &mut self,
        username: &str,
        password: &str,
        device: &str,
    ) -> Result<LoginSuccess, ClientError> {
        let request = DaemonRequest::new("login-handshake", "login")
            .with("username", username)
            .with("password", password)
            .with("device", device);
        let result = self.call_ok(&request).await?;
        serde_json::from_value::<LoginSuccess>(result).map_err(|_| ClientError::Handshake)
    }

    /// Sends one request and waits for its correlated response. Frames
    /// that belong to the event lane are dropped — use
    /// [`Self::call_with_events`] when a caller renders them.
    pub async fn call(&mut self, request: &DaemonRequest) -> Result<DaemonResponse, ClientError> {
        self.call_with_events(request, |_| {}).await
    }

    /// Sends one request and waits for its correlated response, handing
    /// every event frame on the same socket to `on_event` as it arrives
    /// (the answer is correlated, events stream past it).
    pub async fn call_with_events<F>(
        &mut self,
        request: &DaemonRequest,
        mut on_event: F,
    ) -> Result<DaemonResponse, ClientError>
    where
        F: FnMut(DaemonEvent),
    {
        let timeout_ms = request_timeout_ms(&request.action);
        let result = tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), async {
            let mut bytes = serde_json::to_vec(request)?;
            bytes.push(b'\n');
            self.transport.write_all(&bytes).await?;
            loop {
                let frame = match self.next_frame().await? {
                    Some(frame) => frame,
                    None => {
                        return Err(ClientError::Io(std::io::Error::new(
                            std::io::ErrorKind::UnexpectedEof,
                            "daemon closed the connection before answering",
                        )));
                    }
                };
                check_json_budget(&frame).map_err(ClientError::Response)?;
                let value: serde_json::Value = serde_json::from_slice(&frame)?;
                if value.get("event").is_some() {
                    let event: DaemonEvent = serde_json::from_value(value)?;
                    validate_event(&event, DAEMON_PROTOCOL_VERSION)?;
                    on_event(event);
                    continue;
                }
                let response: DaemonResponse = serde_json::from_value(value)?;
                if response.id() != request.id {
                    return Err(ClientError::CorrelationMismatch {
                        expected: request.id.clone(),
                    });
                }
                validate_response(&response, request.version)?;
                return Ok(response);
            }
        })
        .await;
        result.map_err(|_| ClientError::Timeout {
            action: request.action.clone(),
            timeout_ms,
        })?
    }

    /// One request whose answer must be a success: the admission steps use
    /// this, because a refusal there is the answer, not a payload.
    async fn call_ok(&mut self, request: &DaemonRequest) -> Result<Value, ClientError> {
        match self.call(request).await? {
            DaemonResponse::Success { result, .. } => Ok(result),
            DaemonResponse::Failure { error, .. } => Err(ClientError::Refused(error)),
        }
    }

    /// Reads the next event frame (the run loop's lane); a response here
    /// is a protocol fault, EOF is an I/O fault. Timeout is the caller's
    /// deadline, not this method's.
    pub async fn next_event(&mut self) -> Result<DaemonEvent, ClientError> {
        let frame = match self.next_frame().await? {
            Some(frame) => frame,
            None => {
                return Err(ClientError::Io(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "daemon closed the connection",
                )));
            }
        };
        check_json_budget(&frame).map_err(ClientError::Response)?;
        let value: serde_json::Value = serde_json::from_slice(&frame)?;
        if value.get("event").is_some() {
            let event: DaemonEvent = serde_json::from_value(value)?;
            validate_event(&event, DAEMON_PROTOCOL_VERSION)?;
            return Ok(event);
        }
        let response: DaemonResponse = serde_json::from_value(value)?;
        Err(ClientError::StrayResponse {
            id: response.id().to_owned(),
        })
    }

    /// Reads until one complete frame is assembled, keeping every frame the
    /// read completed: the next call serves them from the queue instead of
    /// waiting for a socket read that will never come.
    async fn next_frame(&mut self) -> Result<Option<Vec<u8>>, ClientError> {
        loop {
            if let Some(frame) = self.pending.pop_front() {
                return Ok(Some(frame));
            }
            let read = self.transport.read(&mut self.buffer).await?;
            // A zero-byte read is EOF, but the decoder may still hold a
            // complete frame from bytes already consumed.
            let frames = if read == 0 {
                self.decoder.append(&[])?
            } else {
                self.decoder.append(&self.buffer[..read])?
            };
            self.pending.extend(frames);
            if read == 0 && self.pending.is_empty() {
                return Ok(None);
            }
        }
    }

    /// Where this client dialed (error context for callers that need it).
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// The data directory this connection belongs to.
    pub fn data_dir(&self) -> &str {
        &self.data_dir
    }
}

fn request_timeout_ms(action: &str) -> u64 {
    match action {
        "auth" | "login" => AUTH_HANDSHAKE_TIMEOUT_MS,
        "attach" => ATTACH_REQUEST_TIMEOUT_MS,
        "session.load" => HOST_LOAD_DEADLINE_MS,
        _ => REQUEST_TIMEOUT_MS,
    }
}

/// The host as stored internally: square brackets are address syntax
/// around an IP literal, never part of the host itself, so a stored
/// `[::1]` and a bare `::1` name the same machine.
pub(crate) fn normalize_host(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host)
}

/// The host as it appears inside a `host:port` composition: an IPv6
/// literal is bracketed, a name or an IPv4 host is not.
fn bracket_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_owned()
    }
}

/// The `host:port` string for a bare host and port.
pub fn format_address(host: &str, port: u16) -> String {
    format!("{}:{port}", bracket_host(host))
}

/// The `host:port` string a stored target dials.
pub fn address_of(target: &BackendTarget) -> String {
    format_address(&target.host, target.port)
}

/// The control plane's address: the stored backend's host plus the one
/// pinned default from the protocol. The door's own port never derives
/// it - a host on any port keeps the same plane address.
pub fn control_plane_address(target: &BackendTarget) -> String {
    format_address(
        &target.host,
        openbutler_protocol::DEFAULT_CONTROL_PLANE_PORT,
    )
}

/// Parses `host:port` the way the client needs it: a non-empty host, a port in
/// 1-65535. The host may be a name or a literal; the daemon's own listen rule
/// (tailnet or loopback) is the server's business, not the client's.
pub fn parse_address(spec: &str) -> Result<(String, u16), ClientError> {
    let trimmed = spec.trim();
    let Some((raw_host, port_text)) = trimmed.rsplit_once(':') else {
        return Err(ClientError::Address(spec.to_owned()));
    };
    let host = normalize_host(raw_host);
    if host.is_empty()
        || host.contains('[')
        || host.contains(']')
        || port_text.is_empty()
        || port_text.len() > 5
        || !port_text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(ClientError::Address(spec.to_owned()));
    }
    let port: u16 = port_text
        .parse()
        .map_err(|_| ClientError::Address(spec.to_owned()))?;
    if port == 0 {
        return Err(ClientError::Address(spec.to_owned()));
    }
    Ok((host.to_owned(), port))
}

#[cfg(windows)]
async fn dial(resolved: &ResolvedEndpoint) -> std::io::Result<Stream> {
    // CreateFile itself proves the connection; no probe read (a zero-byte
    // read would wait for readability the server can never send first).
    tokio::net::windows::named_pipe::ClientOptions::new().open(resolved.socket_name())
}

#[cfg(not(windows))]
async fn dial(resolved: &ResolvedEndpoint) -> std::io::Result<Stream> {
    Stream::connect(resolved.socket_name()).await
}

/// The door a registered target answers on when this client presents no
/// session: this machine's own pipe for this machine (the machine
/// identity the host trusts without a session), the remote route
/// anywhere else - a stored session never changes the route it was
/// issued for.
fn uses_local_door(
    target: &openbutler_protocol::BackendTarget,
    session: Option<&crate::remote::StoredSession>,
) -> bool {
    session.is_none() && is_this_machine(&target.host)
}

/// Whether `host` names this machine: a loopback address or
/// `localhost` in any case.
fn is_this_machine(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    /// The sessionless bootstrap door: this machine answers on the pipe,
    /// anywhere else keeps the remote route, and a stored session never
    /// leaves the route it was issued for.
    #[test]
    fn only_a_sessionless_registration_on_this_machine_opens_the_local_door() {
        let at = |host: &str| {
            openbutler_protocol::BackendTarget::new(
                host.to_owned(),
                8317,
                "pc".to_owned(),
                "2026-12-06T00:00:00.000Z".to_owned(),
            )
        };
        let session = crate::remote::StoredSession {
            session_id: "ses-TEST0000001".to_owned(),
            token: "obt_test".to_owned(),
            expires_at: "2026-12-07T00:00:00.000Z".to_owned(),
        };
        for host in ["127.0.0.1", "127.9.9.9", "::1", "localhost", "LOCALHOST"] {
            assert!(
                uses_local_door(&at(host), None),
                "{host} without a session is this machine's door"
            );
            assert!(
                !uses_local_door(&at(host), Some(&session)),
                "{host} with a session keeps its route"
            );
        }
        for host in ["100.64.0.5", "192.168.1.10", "example.com"] {
            assert!(
                !uses_local_door(&at(host), None),
                "{host} is elsewhere, session or not"
            );
        }
    }

    #[test]
    fn request_deadlines_follow_the_protocol_matrix() {
        assert_eq!(request_timeout_ms("auth"), AUTH_HANDSHAKE_TIMEOUT_MS);
        assert_eq!(request_timeout_ms("login"), AUTH_HANDSHAKE_TIMEOUT_MS);
        assert_eq!(request_timeout_ms("attach"), ATTACH_REQUEST_TIMEOUT_MS);
        assert_eq!(request_timeout_ms("session.load"), HOST_LOAD_DEADLINE_MS);
        assert_eq!(request_timeout_ms("status"), REQUEST_TIMEOUT_MS);
    }

    #[test]
    fn the_control_plane_keeps_the_hosts_host_on_the_pinned_default() {
        let target = openbutler_protocol::BackendTarget::new(
            "100.64.0.5".to_owned(),
            50_000,
            "laptop".to_owned(),
            "2026-11-27T09:00:00.000Z".to_owned(),
        );
        assert_eq!(
            control_plane_address(&target),
            format!(
                "100.64.0.5:{}",
                openbutler_protocol::DEFAULT_CONTROL_PLANE_PORT
            )
        );
    }

    #[test]
    fn a_refused_remote_endpoint_never_names_the_local_data_directory() {
        let remote = display_unreachable("100.64.0.9:45280", &None);
        assert!(
            !remote.contains("data dir"),
            "the local directory does not belong in a remote refusal: {remote}"
        );
        assert!(
            remote.contains("100.64.0.9:45280 is not answering"),
            "the registered-host sentence: {remote}"
        );
        assert!(
            remote.contains("openbutler restart"),
            "the refusal names the way back: {remote}"
        );
        let local = display_unreachable(
            "\\\\.\\pipe\\openbutler",
            &Some("C:\\data\\openbutler-daemon".to_owned()),
        );
        assert!(
            local.contains("(data dir: C:\\data\\openbutler-daemon)"),
            "{local}"
        );
    }

    #[test]
    fn parse_address_normalizes_bracketed_ipv6_hosts() {
        assert_eq!(
            parse_address("[::1]:8317").unwrap(),
            ("::1".to_owned(), 8317)
        );
        assert_eq!(parse_address("::1:8317").unwrap(), ("::1".to_owned(), 8317));
        assert_eq!(
            parse_address("[2001:db8::1]:443").unwrap(),
            ("2001:db8::1".to_owned(), 443)
        );
        assert_eq!(
            parse_address("127.0.0.1:8317").unwrap(),
            ("127.0.0.1".to_owned(), 8317)
        );
        assert!(parse_address("[]:8317").is_err());
        // Unbalanced brackets are a malformed address, not a host a
        // later dial should discover for itself.
        assert!(parse_address("[::1:8317").is_err());
        assert!(parse_address("host]:8317").is_err());
        assert!(parse_address("[::1").is_err());
    }

    #[test]
    fn a_bracketed_loopback_address_opens_the_local_door() {
        let (host, port) = parse_address("[::1]:8317").unwrap();
        let target = openbutler_protocol::BackendTarget::new(
            host,
            port,
            "pc".to_owned(),
            "2026-12-06T00:00:00.000Z".to_owned(),
        );
        assert!(
            uses_local_door(&target, None),
            "a bracketed loopback registration is this machine's door"
        );
        // Composition re-brackets the literal, so the dialed URL keeps
        // the one spelling every consumer parses the same way.
        assert_eq!(address_of(&target), "[::1]:8317");
        assert_eq!(format_address("::1", 8317), "[::1]:8317");
        assert_eq!(format_address("127.0.0.1", 8317), "127.0.0.1:8317");
    }
}
