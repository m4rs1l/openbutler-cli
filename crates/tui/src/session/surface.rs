//! Frames in, changes out.
//!
//! [`Surface`] is the session's reducer: it holds the little bookkeeping a
//! windowed stream needs (where the window starts, which absolute host index
//! comes next) and turns each protocol frame into the ordered [`Change`] list
//! the drawing layer applies. It draws nothing, owns no socket and holds no
//! widget, so its rules are tested by feeding it frames.
//!
//! Two rules are worth naming because they are the ones that go wrong:
//!
//! * Indices are the host's, absolute, and a window may start anywhere. An
//!   append therefore takes the next absolute index, never the list position.
//! * A text delta for an index that has not been received is a broken frame,
//!   not an empty append. It is refused ([`Reject::Index`]) instead of being
//!   silently dropped, because a dropped delta is a sentence that loses words.

use std::fmt;

use openbutler_protocol::session::patch::{SessionEntriesPatch, TextDeltaKind};
use openbutler_protocol::session::run::RunState;
use openbutler_protocol::session::view::SessionMeta;
use openbutler_protocol::{DAEMON_PROTOCOL_VERSION, DaemonEvent};

use super::entry::{Entry, Tone};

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

/// The reducer. One per connection.
#[derive(Debug, Default)]
pub struct Surface {
    /// Absolute index of the oldest entry this client holds.
    window_start: i64,
    /// Exclusive end of the window this client holds: the snapshot's
    /// received entries (or a replace-all list) run up to here. Indices
    /// from here to `append_base` were never received.
    window_end: i64,
    /// Absolute index the first append after a snapshot takes. Appended
    /// entries run from here to `next_index`.
    append_base: i64,
    /// Absolute index the next append takes.
    next_index: i64,
    /// What the bar already says, so a patch that changes nothing about it
    /// does not repaint it once per token.
    head: Option<Head>,
    /// What the run row last said. The host repeats the whole run state in
    /// every patch, so without this a streamed turn redraws the run view once
    /// per token - a live long turn measured 2645 run changes against 2639
    /// text deltas.
    run: Option<RunView>,
}

impl Surface {
    /// Applies one frame and returns the changes to draw, in order.
    pub fn apply(&mut self, event: &DaemonEvent) -> Result<Vec<Change>, Reject> {
        match event {
            DaemonEvent::Snapshot {
                version,
                snapshot,
                runtime,
            } => {
                self.check(*version)?;
                // The runtime view is the host's own status (providers, run
                // policy). It is not drawn yet, and inventing a place for it
                // before the surface needs it would be a widget nobody asked
                // for.
                let _ = runtime;

                let start = snapshot.entries_from.unwrap_or(0);
                let entries: Vec<Indexed> = snapshot
                    .session
                    .entries
                    .iter()
                    .enumerate()
                    .map(|(offset, entry)| Indexed {
                        index: start + offset as i64,
                        entry: Entry::reduce(entry),
                    })
                    .collect();
                self.window_start = start;
                self.window_end = start + entries.len() as i64;
                // A windowed snapshot carries the tail; `totalEntries` is the
                // full length, and that - not the window's end - is where the
                // host continues.
                self.next_index = snapshot
                    .total_entries
                    .unwrap_or(start + entries.len() as i64);
                self.append_base = self.next_index;

                let head = head_of(&snapshot.session.meta);
                self.head = Some(head.clone());
                let run = RunView::of(&snapshot.run);
                self.run = Some(run.clone());
                Ok(vec![
                    Change::Head(head),
                    Change::Reset(entries),
                    Change::Run(run),
                ])
            }
            DaemonEvent::Patch { version, patch } => {
                self.check(*version)?;
                let head = head_of(&patch.session);
                let mut changes = Vec::new();
                if self.head.as_ref() != Some(&head) {
                    self.head = Some(head.clone());
                    changes.push(Change::Head(head));
                }
                if let Some(entries) = &patch.entries_patch {
                    match entries {
                        SessionEntriesPatch::ReplaceAll { entries } => {
                            let list: Vec<Indexed> = entries
                                .iter()
                                .enumerate()
                                .map(|(index, entry)| Indexed {
                                    index: index as i64,
                                    entry: Entry::reduce(entry),
                                })
                                .collect();
                            self.window_start = 0;
                            self.window_end = list.len() as i64;
                            self.next_index = list.len() as i64;
                            self.append_base = self.next_index;
                            changes.push(Change::Reset(list));
                        }
                        SessionEntriesPatch::Delta {
                            append,
                            replace,
                            append_text,
                        } => {
                            // Rewrites first: the host sends a rewrite of an
                            // entry it already placed, so applying it before
                            // the appends keeps the two from racing.
                            for indexed in replace {
                                changes.push(Change::Replace {
                                    index: indexed.index,
                                    entry: Entry::reduce(&indexed.entry),
                                });
                            }
                            for entry in append {
                                changes.push(Change::Append {
                                    index: self.next_index,
                                    entry: Entry::reduce(entry),
                                });
                                self.next_index += 1;
                            }
                            for delta in append_text {
                                // Below the window: a real entry this client
                                // asked not to receive. Skipping is the
                                // contract, not a swallow.
                                if delta.index < self.window_start {
                                    continue;
                                }
                                // Received means held: inside the snapshot
                                // window, or appended since it. An index in
                                // the gap between the window's end and the
                                // first append was never received, even
                                // though it is below `next_index`.
                                let received = (delta.index >= self.window_start
                                    && delta.index < self.window_end)
                                    || (delta.index >= self.append_base
                                        && delta.index < self.next_index);
                                if !received {
                                    return Err(Reject::Index {
                                        index: delta.index,
                                        next: self.next_index,
                                    });
                                }
                                changes.push(Change::AppendText {
                                    index: delta.index,
                                    delta: delta.delta.clone(),
                                    stream: match delta.kind {
                                        TextDeltaKind::Text => Stream::Text,
                                        TextDeltaKind::Reasoning => Stream::Reasoning,
                                    },
                                });
                            }
                        }
                    }
                }
                let run = RunView::of(&patch.run);
                if self.run.as_ref() != Some(&run) {
                    self.run = Some(run.clone());
                    changes.push(Change::Run(run));
                }
                Ok(changes)
            }
            DaemonEvent::Notification {
                version,
                title,
                message,
            } => {
                self.check(*version)?;
                // The host's own rule: an untitled notification is owner text
                // bound for the transcript; a titled one is a transient notice.
                // Until the surface has a toast lane, both are shown as a line
                // so nothing the host said goes missing.
                let text = if title.trim().is_empty() {
                    message.clone()
                } else {
                    format!("{title}: {message}")
                };
                Ok(vec![Change::Local(Entry::Notice {
                    text,
                    tone: Some(Tone::Info),
                })])
            }
        }
    }

    fn check(&self, version: u32) -> Result<(), Reject> {
        if version == DAEMON_PROTOCOL_VERSION {
            Ok(())
        } else {
            Err(Reject::Version {
                expected: DAEMON_PROTOCOL_VERSION,
                got: version,
            })
        }
    }
}

fn head_of(meta: &SessionMeta) -> Head {
    Head {
        id: meta.id.clone(),
        title: meta.title.clone(),
        model: meta.model_id.clone(),
        provider: meta.provider_id.clone(),
        reasoning: meta.reasoning.clone(),
        context_tokens: meta.context_tokens.or(meta.context_estimate_tokens),
        context_window: meta.context_window_tokens,
    }
}

impl RunView {
    fn of(run: &RunState) -> Self {
        Self {
            busy: run.busy,
            queued: run.queued_message_count,
            approval: approval_of(run),
            question: question_of(run),
            save_error: run.session_save_error.clone(),
        }
    }
}

fn approval_of(run: &RunState) -> Option<Approval> {
    let request = run.pending_approval.as_ref()?;
    Some(Approval {
        id: run
            .pending_approval_id
            .clone()
            .unwrap_or_else(|| request.request_id.clone()),
        tool: request.name.clone(),
        title: request.title.clone(),
        // The tool's input is free-form by contract; `command` is the one
        // documented key the approval preview reads, and the whole input is
        // kept so the panel can show more than the command.
        command: request
            .input
            .get("command")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned),
        input: (!request.input.is_empty())
            .then(|| serde_json::Value::Object(request.input.clone())),
        reason: request.gate_reason.clone(),
    })
}

fn question_of(run: &RunState) -> Option<Question> {
    let pending = run.pending_question.as_ref()?;
    Some(Question {
        id: pending.id.clone(),
        text: pending.question.clone(),
        options: pending.options.clone().unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use crate::session::ToolState;

    /// The wire shape these tests pin. Hard-coded on purpose: if the protocol
    /// bumps its version or renames a field, these tests must fail and force a
    /// review, not silently follow along.
    const RUNTIME: &str = r#"{"workspaceRoot":"/tmp/workspace","modelName":"test-model",
        "providerId":"mock","modelId":"test-model","contextWindowTokens":null,
        "supportsVision":false,"reasoningVariants":[],"reasoningMetadataSource":null,
        "reasoningSupport":"available","reasoningDefault":"","reasoningPreference":"",
        "showReasoningDefault":false}"#;

    const META: &str = r#""version":2,"id":"ses-1","title":"cpu check",
        "createdAt":"2026-11-29T00:00:00.000Z","updatedAt":"2026-11-29T00:00:00.000Z",
        "providerId":"mock","modelId":"test-model""#;

    /// Every run field is required, nullable ones include their `null`.
    const RUN: &str = r#""busy":false,"runningTurnId":null,"pendingApproval":null,
        "pendingApprovalId":null,"pendingQuestion":null,"queuedMessageCount":0,
        "firstQueuedMessage":null,"queuedMessages":[],"sessionSaveError":null,
        "streamingAssistantIndex":null"#;

    fn frame(json: &str) -> DaemonEvent {
        serde_json::from_str(json).expect("the frame is valid JSON for the protocol")
    }

    fn snapshot(entries: &str, extra: &str) -> DaemonEvent {
        frame(&format!(
            r#"{{"event":"snapshot","version":2,"snapshot":{{"session":{{{META},"entries":[{entries}]}},{RUN}{extra}}},"runtime":{RUNTIME}}}"#
        ))
    }

    fn patch(entries_patch: &str, run: &str) -> DaemonEvent {
        frame(&format!(
            r#"{{"event":"patch","version":2,"patch":{{"session":{{{META}}},"entriesPatch":{entries_patch},"runtime":{RUNTIME},{run}}}}}"#
        ))
    }

    fn delta(append: &str, replace: &str, append_text: &str) -> String {
        format!(
            r#"{{"kind":"delta","append":[{append}],"replace":[{replace}],"appendText":[{append_text}]}}"#
        )
    }

    fn collect(surface: &mut Surface, event: &DaemonEvent) -> Vec<Change> {
        surface.apply(event).expect("the frame applies")
    }

    /// A snapshot lands in three steps - identity, transcript, run - and the
    /// order matters: the bar needs its name before the transcript replaces
    /// what is on screen.
    #[test]
    fn a_snapshot_lands_as_head_then_transcript_then_run() {
        let mut surface = Surface::default();
        let changes = collect(
            &mut surface,
            &snapshot(
                r#"{"kind":"user","text":"cpu disk ram"},{"kind":"assistant","text":"checking"}"#,
                "",
            ),
        );
        assert_eq!(changes.len(), 3, "{changes:#?}");
        match &changes[0] {
            Change::Head(head) => {
                assert_eq!(head.id, "ses-1");
                assert_eq!(head.title, "cpu check");
                assert_eq!(head.model, "test-model");
            }
            other => panic!("the first change names the session, got {other:?}"),
        }
        match &changes[1] {
            Change::Reset(list) => {
                assert_eq!(list.len(), 2, "{list:#?}");
                assert_eq!(list[0].index, 0);
                assert_eq!(
                    list[0].entry,
                    Entry::User {
                        text: "cpu disk ram".into()
                    }
                );
                assert_eq!(list[1].index, 1);
                assert_eq!(
                    list[1].entry,
                    Entry::Assistant {
                        text: "checking".into()
                    }
                );
            }
            other => panic!("the second change is the transcript, got {other:?}"),
        }
        assert!(
            matches!(&changes[2], Change::Run(run) if !run.busy),
            "{changes:#?}"
        );
    }

    /// A windowed snapshot hands out a tail. The next append continues at
    /// `totalEntries`, not after the window's last entry - the window is a
    /// view, the index is the transcript's.
    #[test]
    fn an_append_takes_the_next_host_index_not_the_list_position() {
        let mut surface = Surface::default();
        collect(
            &mut surface,
            &snapshot(
                r#"{"kind":"assistant","text":"old"}"#,
                r#","entriesFrom":100,"totalEntries":200"#,
            ),
        );
        let changes = collect(
            &mut surface,
            &patch(&delta(r#"{"kind":"user","text":"new"}"#, "", ""), RUN),
        );
        let appended = changes
            .iter()
            .find_map(|change| match change {
                Change::Append { index, .. } => Some(*index),
                _ => None,
            })
            .expect("the append is in the changes");
        assert_eq!(appended, 200, "{changes:#?}");
    }

    /// A rewrite lands on the entry it names, leaving the neighbours alone.
    #[test]
    fn a_rewrite_replaces_the_entry_in_place() {
        let mut surface = Surface::default();
        collect(
            &mut surface,
            &snapshot(
                r#"{"kind":"tool","tool":"execute_command","result":"running","running":true}"#,
                "",
            ),
        );
        let changes = collect(
            &mut surface,
            &patch(
                &delta(
                    "",
                    r#"{"index":0,"entry":{"kind":"tool","tool":"execute_command","result":"ok","running":false,"durationMs":40}}"#,
                    "",
                ),
                RUN,
            ),
        );
        let replaced = changes
            .iter()
            .find_map(|change| match change {
                Change::Replace { index, entry } => Some((*index, entry.clone())),
                _ => None,
            })
            .expect("the rewrite is in the changes");
        assert_eq!(replaced.0, 0);
        match replaced.1 {
            Entry::Tool(tool) => {
                assert_eq!(tool.output, "ok");
                assert_eq!(tool.state, ToolState::Done);
                assert_eq!(tool.duration_ms, Some(40));
            }
            other => panic!("the rewrite keeps the entry's kind, got {other:?}"),
        }
    }

    /// A text delta grows the entry the host names; the index is absolute, so
    /// it must not be read as a list position.
    #[test]
    fn a_text_delta_grows_the_entry_the_host_names() {
        let mut surface = Surface::default();
        collect(
            &mut surface,
            &snapshot(r#"{"kind":"assistant","text":"a"}"#, ""),
        );
        let changes = collect(
            &mut surface,
            &patch(&delta("", "", r#"{"index":0,"delta":"bc"}"#), RUN),
        );
        assert_eq!(
            changes
                .iter()
                .find(|change| matches!(change, Change::AppendText { .. })),
            Some(&Change::AppendText {
                index: 0,
                delta: "bc".into(),
                stream: Stream::Text
            }),
            "{changes:#?}"
        );
    }

    /// A reasoning delta is not the answer: a surface that appends it to the
    /// reply shows the model's thinking as its answer.
    #[test]
    fn a_reasoning_delta_stays_out_of_the_answer() {
        let mut surface = Surface::default();
        collect(
            &mut surface,
            &snapshot(r#"{"kind":"reasoning","text":"hmm"}"#, ""),
        );
        let changes = collect(
            &mut surface,
            &patch(
                &delta("", "", r#"{"index":0,"delta":"more","kind":"reasoning"}"#),
                RUN,
            ),
        );
        assert_eq!(
            changes
                .iter()
                .find(|change| matches!(change, Change::AppendText { .. })),
            Some(&Change::AppendText {
                index: 0,
                delta: "more".into(),
                stream: Stream::Reasoning
            }),
            "{changes:#?}"
        );
    }

    /// A delta below the window belongs to an entry this client asked not to
    /// receive. Skipping is the contract; refusing would kill a healthy
    /// connection over a frame that is doing exactly what it promised.
    #[test]
    fn a_delta_below_the_window_is_skipped_not_refused() {
        let mut surface = Surface::default();
        collect(
            &mut surface,
            &snapshot(
                r#"{"kind":"assistant","text":"tail"}"#,
                r#","entriesFrom":100,"totalEntries":101"#,
            ),
        );
        let changes = collect(
            &mut surface,
            &patch(&delta("", "", r#"{"index":3,"delta":"old text"}"#), RUN),
        );
        assert!(
            !changes
                .iter()
                .any(|change| matches!(change, Change::AppendText { .. })),
            "{changes:#?}"
        );
    }

    /// A delta for an index inside the snapshot window's gap (past the
    /// entries actually received, before the next append's index) names
    /// an entry this client never held. It is refused like any other
    /// unreceived delta, not emitted into a row that does not exist.
    #[test]
    fn a_delta_in_the_window_gap_is_refused_not_dropped() {
        let mut surface = Surface::default();
        collect(
            &mut surface,
            &snapshot(
                r#"{"kind":"assistant","text":"a"},{"kind":"assistant","text":"b"}"#,
                r#","entriesFrom":100,"totalEntries":200"#,
            ),
        );
        // Index 101 was received (the window holds 100 and 101).
        let changes = collect(
            &mut surface,
            &patch(&delta("", "", r#"{"index":101,"delta":"more"}"#), RUN),
        );
        assert!(
            changes
                .iter()
                .any(|change| matches!(change, Change::AppendText { index: 101, .. })),
            "{changes:#?}"
        );
        // Index 150 sits in the gap: never received, yet below the next
        // append index (200) the old guard accepted it.
        let refused = surface
            .apply(&patch(
                &delta("", "", r#"{"index":150,"delta":"lost"}"#),
                RUN,
            ))
            .expect_err("a delta in the unreceived gap is refused");
        assert_eq!(
            refused,
            Reject::Index {
                index: 150,
                next: 200
            }
        );
        // An append lands at 200, and a delta for it is received again.
        let changes = collect(
            &mut surface,
            &patch(
                &delta(
                    r#"{"kind":"user","text":"new"}"#,
                    "",
                    r#"{"index":200,"delta":"fresh"}"#,
                ),
                RUN,
            ),
        );
        assert!(
            changes
                .iter()
                .any(|change| matches!(change, Change::AppendText { index: 200, .. })),
            "{changes:#?}"
        );
    }

    /// A delta above the newest index names an entry that does not exist.
    /// Appending it anywhere would put a sentence in a line of its own.
    #[test]
    fn a_delta_for_an_entry_that_never_arrived_is_refused() {
        let mut surface = Surface::default();
        collect(
            &mut surface,
            &snapshot(r#"{"kind":"assistant","text":"a"}"#, ""),
        );
        let refused = surface
            .apply(&patch(&delta("", "", r#"{"index":9,"delta":"lost"}"#), RUN))
            .expect_err("a delta past the end is refused");
        assert_eq!(refused, Reject::Index { index: 9, next: 1 });
    }

    /// A compaction sends the whole transcript again: the surface starts over
    /// and the index space restarts with it.
    #[test]
    fn replace_all_clears_the_transcript_and_restarts_the_index() {
        let mut surface = Surface::default();
        collect(
            &mut surface,
            &snapshot(
                r#"{"kind":"user","text":"one"}"#,
                r#","entriesFrom":50,"totalEntries":51"#,
            ),
        );
        let changes = collect(
            &mut surface,
            &patch(
                r#"{"kind":"replace-all","entries":[{"kind":"user","text":"kept"}]}"#,
                RUN,
            ),
        );
        match changes
            .iter()
            .find(|change| matches!(change, Change::Reset(_)))
        {
            Some(Change::Reset(list)) => {
                assert_eq!(list.len(), 1);
                assert_eq!(list[0].index, 0, "the index space restarts at zero");
            }
            other => panic!("replace-all resets the transcript, got {other:?}"),
        }
        // The next append continues from the new transcript's length.
        let next = collect(
            &mut surface,
            &patch(&delta(r#"{"kind":"user","text":"two"}"#, "", ""), RUN),
        );
        assert_eq!(
            next.iter().find_map(|change| match change {
                Change::Append { index, .. } => Some(*index),
                _ => None,
            }),
            Some(1),
            "{next:#?}"
        );
    }

    /// A host that speaks another session protocol is refused rather than
    /// half-understood: a misread frame is worse than a closed connection.
    #[test]
    fn a_frame_from_another_protocol_version_is_refused() {
        let mut surface = Surface::default();
        let mut event = snapshot(r#"{"kind":"user","text":"x"}"#, "");
        if let DaemonEvent::Snapshot { version, .. } = &mut event {
            *version = 99;
        }
        let refused = surface.apply(&event).expect_err("the version is refused");
        assert_eq!(
            refused,
            Reject::Version {
                expected: DAEMON_PROTOCOL_VERSION,
                got: 99
            }
        );
        assert!(refused.to_string().contains("v99"), "{refused}");
    }

    /// An owner notification is promoted into the conversation, but it is not
    /// a host entry: giving it one of the host's indices would collide with
    /// the next real append.
    #[test]
    fn an_owner_notification_joins_without_taking_a_host_index() {
        let mut surface = Surface::default();
        collect(
            &mut surface,
            &snapshot(r#"{"kind":"assistant","text":"a"}"#, ""),
        );
        let changes = collect(
            &mut surface,
            &frame(r#"{"event":"notification","version":2,"title":"","message":"build is green"}"#),
        );
        assert_eq!(
            changes,
            vec![Change::Local(Entry::Notice {
                text: "build is green".into(),
                tone: Some(Tone::Info)
            })]
        );
        let next = collect(
            &mut surface,
            &patch(&delta(r#"{"kind":"user","text":"b"}"#, "", ""), RUN),
        );
        assert_eq!(
            next.iter().find_map(|change| match change {
                Change::Append { index, .. } => Some(*index),
                _ => None,
            }),
            Some(1),
            "the notification took no index: {next:#?}"
        );
    }

    /// The decision goes back with the id the host wrote, not the request's
    /// own id: the host keys its pending approvals by the former.
    #[test]
    fn an_approval_carries_the_id_the_host_expects() {
        let mut surface = Surface::default();
        let event = frame(&format!(
            r#"{{"event":"patch","version":2,"patch":{{"session":{{{META}}},"runtime":{RUNTIME},
            "busy":true,"runningTurnId":"t-1",
            "pendingApproval":{{"requestId":"req-1","providerId":"p","name":"execute_command",
              "input":{{"command":"rm -rf build/"}},"effect":{{"change":"delete","data":"local",
              "network":"none","reversible":"none","outbound":"none"}},"gateReason":"destructive command"}},
            "pendingApprovalId":"approval-7","pendingQuestion":null,"queuedMessageCount":2,
            "firstQueuedMessage":null,"queuedMessages":[],"sessionSaveError":null,
            "streamingAssistantIndex":null}}}}"#
        ));
        let changes = collect(&mut surface, &event);
        let run = changes
            .iter()
            .find_map(|change| match change {
                Change::Run(run) => Some(run),
                _ => None,
            })
            .expect("the run state is in the changes");
        assert!(run.busy);
        assert_eq!(run.queued, 2);
        let approval = run.approval.as_ref().expect("the approval is surfaced");
        assert_eq!(
            approval.id, "approval-7",
            "the host's id, not the request's"
        );
        assert_eq!(approval.tool, "execute_command");
        assert_eq!(approval.command.as_deref(), Some("rm -rf build/"));
        assert_eq!(approval.reason.as_deref(), Some("destructive command"));
    }

    /// A question keeps its options in order; the surface renders one key per
    /// option and the answer goes back as the option's text.
    #[test]
    fn a_question_carries_its_options() {
        let mut surface = Surface::default();
        let event = frame(&format!(
            r#"{{"event":"patch","version":2,"patch":{{"session":{{{META}}},"runtime":{RUNTIME},
            "busy":true,"runningTurnId":null,"pendingApproval":null,"pendingApprovalId":null,
            "pendingQuestion":{{"id":"q-1","question":"Which version?","options":["0.0.8","0.1.0"]}},
            "queuedMessageCount":0,"firstQueuedMessage":null,"queuedMessages":[],
            "sessionSaveError":null,"streamingAssistantIndex":null}}}}"#
        ));
        let changes = collect(&mut surface, &event);
        let run = changes
            .iter()
            .find_map(|change| match change {
                Change::Run(run) => Some(run),
                _ => None,
            })
            .expect("the run state is in the changes");
        let question = run.question.as_ref().expect("the question is surfaced");
        assert_eq!(question.id, "q-1");
        assert_eq!(
            question.options,
            vec!["0.0.8".to_owned(), "0.1.0".to_owned()]
        );
    }

    /// Every entry kind the protocol can send reaches the screen as a row. A
    /// new variant in the protocol must break this test, not vanish.
    #[test]
    fn every_entry_kind_reaches_the_screen() {
        let mut surface = Surface::default();
        let changes = collect(
            &mut surface,
            &snapshot(
                r#"{"kind":"user","text":"q"},
                   {"kind":"assistant","text":"a"},
                   {"kind":"notice","text":"careful","tone":"warn"},
                   {"kind":"divider","text":"turn 2"},
                   {"kind":"reasoning","text":"thinking","durationMs":1200},
                   {"kind":"compaction","status":"done","beforeTokens":90000,"afterTokens":12000},
                   {"kind":"tool","tool":"execute_command","command":"ls","result":"a b","running":false,"preparing":false,"durationMs":40}"#,
                "",
            ),
        );
        let list = match &changes[1] {
            Change::Reset(list) => list,
            other => panic!("the transcript is the second change, got {other:?}"),
        };
        let kinds: Vec<&str> = list
            .iter()
            .map(|one| match &one.entry {
                Entry::User { .. } => "user",
                Entry::Assistant { .. } => "assistant",
                Entry::Notice { .. } => "notice",
                Entry::Divider { .. } => "divider",
                Entry::Reasoning { .. } => "reasoning",
                Entry::Compaction { .. } => "compaction",
                Entry::Tool(_) => "tool",
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "user",
                "assistant",
                "notice",
                "divider",
                "reasoning",
                "compaction",
                "tool"
            ]
        );
        assert_eq!(
            list[2].entry,
            Entry::Notice {
                text: "careful".into(),
                tone: Some(Tone::Warn)
            }
        );
        match &list[6].entry {
            Entry::Tool(tool) => {
                assert_eq!(tool.name, "execute_command");
                assert_eq!(tool.command.as_deref(), Some("ls"));
                assert_eq!(tool.output, "a b");
            }
            other => panic!("the tool row keeps its parts, got {other:?}"),
        }
    }

    /// A tool that is still preparing says so: the row must not claim a
    /// finished call while the host is still getting ready.
    #[test]
    fn a_preparing_tool_is_not_a_finished_one() {
        let mut surface = Surface::default();
        let changes = collect(
            &mut surface,
            &snapshot(
                r#"{"kind":"tool","tool":"execute_command","result":"","preparing":true}"#,
                "",
            ),
        );
        match &changes[1] {
            Change::Reset(list) => match &list[0].entry {
                Entry::Tool(tool) => assert_eq!(tool.state, ToolState::Preparing),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    /// Every patch carries the session's metadata. Saying it again when nothing
    /// about it changed repaints the bar once per token; the reducer remembers
    /// what the bar already says.
    #[test]
    fn a_patch_that_says_nothing_new_about_the_head_does_not_repaint_it() {
        let mut surface = Surface::default();
        collect(&mut surface, &snapshot(r#"{"kind":"user","text":"a"}"#, ""));
        let changes = collect(
            &mut surface,
            &patch(&delta(r#"{"kind":"user","text":"b"}"#, "", ""), RUN),
        );
        assert!(
            !changes
                .iter()
                .any(|change| matches!(change, Change::Head(_))),
            "an unchanged head stays quiet: {changes:#?}"
        );
    }

    /// A rename still reaches the bar.
    #[test]
    fn a_renamed_session_reaches_the_bar() {
        let mut surface = Surface::default();
        collect(&mut surface, &snapshot(r#"{"kind":"user","text":"a"}"#, ""));
        let meta = META.replace("cpu check", "renamed");
        let event = frame(&format!(
            r#"{{"event":"patch","version":2,"patch":{{"session":{{{meta}}},"entriesPatch":{},"runtime":{RUNTIME},{RUN}}}}}"#,
            delta("", "", "")
        ));
        let changes = collect(&mut surface, &event);
        assert!(
            matches!(changes.first(), Some(Change::Head(head)) if head.title == "renamed"),
            "{changes:#?}"
        );
    }
    /// The host repeats the run state in every patch: one live long turn
    /// arrived as 2645 run changes next to 2639 text deltas. A patch that
    /// says nothing new about the run draws nothing new about it, and one
    /// that turns the run on still does.
    #[test]
    fn a_patch_that_leaves_the_run_alone_says_nothing_about_it() {
        let mut surface = Surface::default();
        collect(
            &mut surface,
            &snapshot(r#"{"kind":"user","text":"go"}"#, ""),
        );
        let quiet = collect(
            &mut surface,
            &patch(&delta("", "", r#"{"index":0,"delta":"partial"}"#), RUN),
        );
        assert!(
            !quiet.iter().any(|change| matches!(change, Change::Run(_))),
            "an unchanged run must not be redrawn: {quiet:#?}"
        );
        let busy = RUN.replace("\"busy\":false", "\"busy\":true");
        let loud = collect(
            &mut surface,
            &patch(&delta("", "", r#"{"index":0,"delta":" more"}"#), &busy),
        );
        assert!(
            loud.iter()
                .any(|change| matches!(change, Change::Run(run) if run.busy)),
            "a run that turns busy must be redrawn: {loud:#?}"
        );
    }
}
