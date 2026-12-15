//! The surface's port, implemented on the client ring.
//!
//! This is the only place that knows both what the surface wants
//! ([`openbutler_tui::session::Command`]) and what the wire says
//! (`session.send`, `approvalId`, `bindingKey`). It lives here, in the
//! composition root, so the surface can be handed a host without ever naming a
//! socket - and a test can be handed a host made of a channel.
//!
//! Two details are easy to get wrong and are the reason this file exists at
//! all:
//!
//! * The binding key comes from `attach` and must ride on every session-scoped
//!   call. A call without it is refused by the host, and the refusal arrives as
//!   a sentence, not as a crash.
//! * A request is answered while events stream past it. Those events belong to
//!   the transcript, so they are queued here and handed out by `next` before
//!   the socket is read again.

use std::collections::VecDeque;
use std::path::Path;

use openbutler_client::{Client, ClientError};
use openbutler_protocol::session::attach::AttachResult;
use openbutler_protocol::{DaemonEvent, DaemonRequest, DaemonResponse};
use openbutler_tui::session::{Backend, Found, SavedSession};
use serde_json::{Value, json};
use uuid::Uuid;

/// One live connection, bound to a chat.
pub struct ClientBackend {
    client: Client,
    binding: String,
    queued: VecDeque<DaemonEvent>,
    origin_id: String,
    /// The workspace fresh chats bind on this machine (the bare
    /// surface's resolved `--workspace`); `None` binds nothing.
    workspace_root: Option<String>,
}

impl ClientBackend {
    /// Dials the host this data directory points at: the registered remote
    /// host when there is one, the local endpoint otherwise.
    ///
    /// "Nothing answered" has two different causes and they must not share a
    /// sentence: a registered host that is down is a daemon problem, while
    /// having no registration at all is a setup step the operator has not
    /// taken yet. Saying "is it running?" to someone who never registered a
    /// host sends them looking for a process they never had.
    pub async fn connect(
        data_dir: &Path,
        workspace_root: Option<String>,
    ) -> Result<Self, ClientError> {
        let registered =
            openbutler_client::remote::load_target(data_dir).is_ok_and(|stored| stored.is_some());
        match Client::connect(data_dir).await {
            Ok(client) => Ok(Self {
                client,
                binding: String::new(),
                queued: VecDeque::new(),
                origin_id: crate::machine_id::machine_id(data_dir),
                workspace_root,
            }),
            Err(ClientError::Unreachable { .. }) if !registered => Err(ClientError::Backend(
                "This client has no host registered yet. Run `openbutler connect <address> <user>` \
                 to add one, or `openbutler daemon start` to run one on this machine."
                    .to_owned(),
            )),
            Err(error) => Err(error),
        }
    }

    /// Where this connection points, for the surface's own messages.
    pub fn endpoint(&self) -> &str {
        self.client.endpoint()
    }

    /// One request whose answer must be an acknowledgement, with the events
    /// that arrive meanwhile queued for the transcript.
    async fn ask(&mut self, request: &DaemonRequest) -> Result<(), ClientError> {
        // Destructured so the queue and the connection are borrowed separately:
        // the callback cannot borrow `self` while `self.client` is busy.
        let Self {
            client,
            queued,
            binding: _,
            origin_id: _,
            workspace_root: _,
        } = self;
        let response = client
            .call_with_events(request, |event| queued.push_back(event))
            .await?;
        match response {
            DaemonResponse::Success { .. } => Ok(()),
            DaemonResponse::Failure { error, .. } => Err(ClientError::Refused(error)),
        }
    }

    fn scoped(&self, action: &str) -> DaemonRequest {
        DaemonRequest::new(Uuid::new_v4().to_string(), action)
            .with("bindingKey", json!(self.binding))
    }

    /// The attach request: the chat vocabulary plus this machine's
    /// origin id, so a workspace selected here stamps this machine
    /// as its origin on the host.
    fn attach_request(
        session: Option<&str>,
        origin_id: &str,
        workspace_root: Option<&str>,
    ) -> DaemonRequest {
        let request = match session {
            Some(id) => DaemonRequest::new(Uuid::new_v4().to_string(), "attach")
                .with("clientKind", json!("terminal"))
                .with("chatSessionId", json!(id)),
            None => DaemonRequest::new(Uuid::new_v4().to_string(), "attach")
                .with("clientKind", json!("terminal"))
                .with("newChatSession", json!(true)),
        };
        let request = request.with("originId", json!(origin_id));
        // A fresh chat binds the surface's workspace (when one was
        // resolved); a resumed chat never carries one — its bound
        // workspace is the host's record.
        match (session, workspace_root) {
            (None, Some(root)) => request.with("workspaceRoot", json!(root)),
            _ => request,
        }
    }
}

impl Backend for ClientBackend {
    type Error = ClientError;

    async fn attach(&mut self, session: Option<&str>) -> Result<Vec<SavedSession>, Self::Error> {
        // The host names the two ways to bind in one vocabulary: `chatSessionId`
        // resumes a chat, `newChatSession` starts one. Sending both would be a
        // request the host must guess about.
        let request =
            Self::attach_request(session, &self.origin_id, self.workspace_root.as_deref());
        let Self {
            client,
            queued,
            binding,
            origin_id: _,
            workspace_root: _,
        } = self;
        let response = client
            .call_with_events(&request, |event| queued.push_back(event))
            .await?;
        let result = match response {
            DaemonResponse::Success { result, .. } => result,
            DaemonResponse::Failure { error, .. } => return Err(ClientError::Refused(error)),
        };
        let attach: AttachResult =
            serde_json::from_value(result).map_err(|error| attach_shape_error(&error))?;
        let key = attach.binding_key.unwrap_or_default();
        if key.is_empty() {
            // An empty key is not a detail: every later call would be refused
            // one by one, with a sentence that blames the caller.
            return Err(ClientError::Backend(
                "The host opened a chat but gave it no key, so it would refuse every message. \
                 The daemon and this client are probably different builds; update whichever is \
                 older."
                    .to_owned(),
            ));
        }
        *binding = key;
        Ok(attach
            .saved_sessions
            .into_iter()
            .map(|session| SavedSession {
                id: session.id,
                title: session.title,
                model: session.model_id,
                preview: session.preview,
                updated_at: session.updated_at,
                running: session.running.unwrap_or(false),
            })
            .collect())
    }

    async fn send(&mut self, text: &str) -> Result<(), Self::Error> {
        let request = self
            .scoped("session.send")
            .with("message", json!({ "text": text, "images": [] }));
        self.ask(&request).await
    }

    async fn approve(&mut self, request_id: &str, allow: bool) -> Result<(), Self::Error> {
        let request = self
            .scoped("session.approve")
            .with("approvalId", json!(request_id))
            .with("decision", json!(if allow { "allow" } else { "deny" }));
        self.ask(&request).await
    }

    async fn answer(&mut self, question_id: &str, answer: Option<&str>) -> Result<(), Self::Error> {
        let request = self
            .scoped("session.answer")
            .with("questionId", json!(question_id))
            .with("answer", json!(answer));
        self.ask(&request).await
    }

    async fn stop(&mut self) -> Result<(), Self::Error> {
        // Stopping the machine's turn is not scoped to a binding: the host
        // accepts it from any client that can reach the socket.
        let request = DaemonRequest::new(Uuid::new_v4().to_string(), "session.stop");
        self.ask(&request).await
    }

    async fn compact(&mut self) -> Result<(), Self::Error> {
        // Compaction is the host's work on one binding's transcript, so the
        // key rides along the way it does for send.
        let request = self.scoped("session.compact");
        self.ask(&request).await
    }

    async fn search(&mut self, query: &str) -> Result<Found, Self::Error> {
        // The host words the hits itself (`lines`), so the client prints them
        // and never formats a match. Search is a session action: it sits outside
        // the pre-attach set, so it must carry the binding key like send does.
        let request = self
            .scoped("session.search")
            .with("query", json!(query))
            .with("limit", json!(20));
        let Self {
            client,
            queued,
            binding: _,
            origin_id: _,
            workspace_root: _,
        } = self;
        let response = client
            .call_with_events(&request, |event| queued.push_back(event))
            .await?;
        let result = match response {
            DaemonResponse::Success { result, .. } => result,
            DaemonResponse::Failure { error, .. } => return Err(ClientError::Refused(error)),
        };
        let lines = result
            .get("lines")
            .and_then(|value| value.as_array())
            .map(|rows| {
                rows.iter()
                    // The host sends `ScreenLine { text, tone }`, not bare
                    // strings: the text is what a reader sees, the tone is the
                    // host's own hint.
                    .filter_map(|row| {
                        row.get("text")
                            .and_then(Value::as_str)
                            .or_else(|| row.as_str())
                            .map(str::to_owned)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let total = result.get("total").and_then(Value::as_i64).unwrap_or(0);
        Ok(Found { lines, total })
    }

    async fn next(&mut self) -> Result<DaemonEvent, Self::Error> {
        if let Some(event) = self.queued.pop_front() {
            return Ok(event);
        }
        self.client.next_event().await
    }
}
/// The sentence a shape mismatch deserves.
///
/// A field renamed under an unchanged wire version is the failure this project
/// actually hit: the host answers, the client cannot read the answer, and the
/// old sentence - "malformed" - sent the operator looking at the wrong side.
/// The cause is almost always version skew between the two binaries, so the
/// sentence says that and carries the decoder's own words, which name the field.
fn attach_shape_error(error: &serde_json::Error) -> ClientError {
    ClientError::Backend(format!(
        "The host and this client are running different builds, so its answer to `attach` could \
         not be read. Update whichever is older, then try again. The host said: {error}"
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    /// A directory that never registered a host is not a daemon that is down:
    /// the operator has skipped a setup step, and the sentence must say which.
    #[tokio::test]
    async fn an_unregistered_client_is_told_to_register_first() {
        let dir =
            std::env::temp_dir().join(format!("openbutler-unregistered-{}", std::process::id()));
        let refused = ClientBackend::connect(&dir, None)
            .await
            .err()
            .expect("a directory with no host cannot connect");

        let message = refused.to_string();
        assert!(
            message.contains("no host registered yet"),
            "the sentence names the missing registration: {message}"
        );
        assert!(
            message.contains("openbutler connect"),
            "the sentence says which command registers one: {message}"
        );
        assert!(
            !message.contains("is it running"),
            "an unregistered client must not be sent looking for a process: {message}"
        );
    }

    /// The decoder's words ride along: "missing field `bindingKey`" is exactly
    /// what tells a developer which side is the older one.
    #[test]
    fn a_shape_mismatch_names_the_likely_cause() {
        let error = serde_json::from_str::<AttachResult>("{}")
            .expect_err("an empty answer is not an attach");
        let message = attach_shape_error(&error).to_string();
        assert!(message.contains("different build"), "{message}");
        assert!(message.contains("attach"), "{message}");
        assert!(message.contains("missing field"), "{message}");
    }

    #[test]
    fn attach_request_carries_the_origin_id() {
        let fresh = ClientBackend::attach_request(None, "machine-abc", None);
        assert_eq!(fresh.payload.get("originId"), Some(&json!("machine-abc")));
        assert_eq!(fresh.payload.get("newChatSession"), Some(&json!(true)));
        assert_eq!(fresh.payload.get("workspaceRoot"), None);
        let resumed = ClientBackend::attach_request(Some("ses-1"), "machine-abc", None);
        assert_eq!(resumed.payload.get("originId"), Some(&json!("machine-abc")));
        assert_eq!(resumed.payload.get("chatSessionId"), Some(&json!("ses-1")));
    }

    /// A fresh chat carries the surface's resolved workspace; a
    /// resumed chat never does (its bound workspace is the host's
    /// record, and sending both would be a request to guess about).
    #[test]
    fn attach_request_binds_workspace_on_fresh_chats_only() {
        let fresh = ClientBackend::attach_request(None, "machine-abc", Some("/work/proj"));
        assert_eq!(
            fresh.payload.get("workspaceRoot"),
            Some(&json!("/work/proj"))
        );
        let resumed =
            ClientBackend::attach_request(Some("ses-1"), "machine-abc", Some("/work/proj"));
        assert_eq!(resumed.payload.get("workspaceRoot"), None);
    }
}
