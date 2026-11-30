//! The transcript as the surface draws it.
//!
//! One reduction, in one place: the wire's `SessionEntry` becomes an [`Entry`]
//! here, and nothing above this module reads a protocol type. The match below
//! has no wildcard arm on purpose. The protocol's entry set is closed, so a new
//! variant must be a deliberate decision here - a skip would make it a silent
//! hole in the transcript instead.

use openbutler_protocol::SessionEntry;
use openbutler_protocol::session::entry::{CompactionStatus, NoticeTone};

/// A statement's tone. The wire's own tone enum stops at this boundary, so the
/// drawing code never names a protocol type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Warn,
    Failure,
}

/// How far a tool call has got.
///
/// There is no `Failed` yet: the host's outcome vocabulary is not verified
/// against the daemon's source, and the tool's own output already carries the
/// failure text. Guessing a mapping here would paint a wrong word on real
/// runs, so the state stops at what the flags actually say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    Preparing,
    Running,
    Done,
}

/// One tool invocation, reduced to the row the surface paints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tool {
    /// The machine name, e.g. `execute_command`.
    pub name: String,
    /// The host's human label, when it sent one.
    pub title: Option<String>,
    /// The command line, for the one-line preview.
    pub command: Option<String>,
    /// What the tool produced, already redacted by the host.
    pub output: String,
    pub state: ToolState,
    pub duration_ms: Option<i64>,
}

/// Where a compaction got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compaction {
    Running,
    Done,
    Failed,
}

/// One transcript line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    User {
        text: String,
    },
    Assistant {
        text: String,
    },
    Notice {
        text: String,
        tone: Option<Tone>,
    },
    Divider {
        text: Option<String>,
    },
    Reasoning {
        text: String,
        duration_ms: Option<i64>,
    },
    Compaction {
        status: Compaction,
        before_tokens: Option<i64>,
        after_tokens: Option<i64>,
        duration_ms: Option<i64>,
    },
    Tool(Tool),
}

impl Entry {
    /// Reduces one wire entry into the line the surface draws.
    pub fn reduce(entry: &SessionEntry) -> Self {
        match entry {
            SessionEntry::User { text, .. } => Self::User { text: text.clone() },
            SessionEntry::Assistant { text, .. } => Self::Assistant { text: text.clone() },
            SessionEntry::Notice { text, tone, .. } => Self::Notice {
                text: text.clone(),
                tone: tone.map(tone_of),
            },
            SessionEntry::Divider { text, .. } => Self::Divider { text: text.clone() },
            SessionEntry::Reasoning {
                text, duration_ms, ..
            } => Self::Reasoning {
                text: text.clone(),
                duration_ms: *duration_ms,
            },
            SessionEntry::Compaction {
                status,
                before_tokens,
                after_tokens,
                duration_ms,
                ..
            } => Self::Compaction {
                status: compaction_of(*status),
                before_tokens: *before_tokens,
                after_tokens: *after_tokens,
                duration_ms: *duration_ms,
            },
            SessionEntry::Tool {
                command,
                result,
                running,
                preparing,
                tool,
                tool_title,
                duration_ms,
                ..
            } => Self::Tool(Tool {
                name: tool.clone().unwrap_or_else(|| "tool".to_owned()),
                title: tool_title.clone(),
                command: command.clone(),
                output: result.clone(),
                state: match (*preparing, *running) {
                    (Some(true), _) => ToolState::Preparing,
                    (_, Some(true)) => ToolState::Running,
                    _ => ToolState::Done,
                },
                duration_ms: *duration_ms,
            }),
        }
    }
}

fn tone_of(tone: NoticeTone) -> Tone {
    match tone {
        NoticeTone::Info => Tone::Info,
        NoticeTone::Warn => Tone::Warn,
        NoticeTone::Error => Tone::Failure,
    }
}

fn compaction_of(status: CompactionStatus) -> Compaction {
    match status {
        CompactionStatus::Running => Compaction::Running,
        CompactionStatus::Done => Compaction::Done,
        CompactionStatus::Failed => Compaction::Failed,
    }
}
