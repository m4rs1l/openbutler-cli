//! The surface's types: the changes it hands out, and the values
//! those changes carry.

use std::fmt;

use crate::session::entry::Entry;

/// What a search found, already worded by the host: the client prints these
/// lines and never formats a hit itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Found {
    pub lines: Vec<String>,
    pub total: i64,
}

/// One instruction for the surface. The drawing layer applies these in order
/// and keeps no other state, so what a reader sees is exactly this list.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// The session's identity: the bar at the top of the screen.
    Head(Head),
    /// The whole transcript, replacing whatever was on screen.
    Reset(Vec<Indexed>),
    /// A new host entry at `index`.
    Append { index: i64, entry: Entry },
    /// A host entry rewritten in place.
    Replace { index: i64, entry: Entry },
    /// More text for the entry at `index`.
    AppendText {
        index: i64,
        delta: String,
        stream: Stream,
    },
    /// A line the host did not index: an owner notification promoted into the
    /// conversation. It takes no host index, so it can never collide with one.
    Local(Entry),
    /// The run state: busy, the queue, the approval, the question.
    Run(RunView),
    /// The chats the host already has, for the picker.
    Sessions(Vec<SavedSession>),
    /// What a search found, worded by the host.
    Search(Found),
    /// Something went wrong on this side of the wire. The surface shows it and
    /// keeps running.
    Problem(String),
}

/// A chat the host already holds, as the picker lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSession {
    pub id: String,
    pub title: String,
    pub model: String,
    /// The host's own one-line preview of where the chat left off.
    pub preview: String,
    /// When it last changed, as the host stamped it.
    pub updated_at: String,
    /// Whether a turn is running in it right now.
    pub running: bool,
}

/// An entry and the absolute host index it arrived at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Indexed {
    pub index: i64,
    pub entry: Entry,
}

/// Which stream a text continuation belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    Text,
    Reasoning,
}

/// The session's identity, as the bar shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    pub id: String,
    pub title: String,
    pub model: String,
    /// The provider the host picked, when it says: the footer shows the model
    /// the way the host named it.
    pub provider: String,
    /// The reasoning effort the host is running this chat with.
    pub reasoning: Option<String>,
    /// What the chat has used and what the window holds, from the host: the
    /// footer's context indicator is the host's number, never a guess.
    pub context_tokens: Option<i64>,
    pub context_window: Option<i64>,
}

/// A tool call waiting for a decision.
#[derive(Debug, Clone, PartialEq)]
pub struct Approval {
    /// The id the host expects back with the decision.
    pub id: String,
    /// The tool's machine name.
    pub tool: String,
    /// The host's human label for the call.
    pub title: Option<String>,
    /// The command line, when the call is a command.
    pub command: Option<String>,
    /// Everything the tool was asked to do, as the host sent it: the panel
    /// shows a folded preview and Ctrl+O opens it.
    pub input: Option<serde_json::Value>,
    /// Why the call needs a human.
    pub reason: Option<String>,
}

/// A question the host is waiting for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub id: String,
    pub text: String,
    /// Empty for a free-text question.
    pub options: Vec<String>,
}

/// The run state the composer and the modals read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunView {
    pub busy: bool,
    pub queued: u32,
    pub approval: Option<Approval>,
    pub question: Option<Question>,
    /// The host's own report that the chat could not be written to disk. The
    /// conversation carries on in memory; the operator is told.
    pub save_error: Option<String>,
}

/// A frame the surface refuses to apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    /// The frame speaks a protocol version this build does not.
    Version { expected: u32, got: u32 },
    /// A text delta for an index the surface has not been given.
    Index { index: i64, next: i64 },
}

impl fmt::Display for Reject {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Version { expected, got } => write!(
                formatter,
                "the host speaks session protocol v{got} but this client speaks v{expected}; \
                 update whichever is older"
            ),
            Self::Index { index, next } => write!(
                formatter,
                "the host sent text for entry {index}, but the transcript ends at {next}"
            ),
        }
    }
}

impl std::error::Error for Reject {}
