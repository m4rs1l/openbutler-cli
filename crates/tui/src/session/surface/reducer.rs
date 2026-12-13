//! The reducer: protocol frames in, changes out.

use openbutler_protocol::session::patch::{SessionEntriesPatch, TextDeltaKind};
use openbutler_protocol::session::run::RunState;
use openbutler_protocol::session::view::SessionMeta;
use openbutler_protocol::{DAEMON_PROTOCOL_VERSION, DaemonEvent};

use crate::session::entry::{Entry, Tone};

use super::types::{Approval, Change, Head, Indexed, Question, Reject, RunView, Stream};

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
                // Validate the delta indices against the state this
                // patch would produce, before anything mutates: a
                // refused patch must leave the surface exactly as it
                // was (head included), or the appends it carried would
                // consume indices the board never received.
                if let Some(SessionEntriesPatch::Delta {
                    append,
                    append_text,
                    ..
                }) = &patch.entries_patch
                {
                    let projected_next = self.next_index + append.len() as i64;
                    for delta in append_text {
                        if delta.index < self.window_start {
                            continue;
                        }
                        let received = (delta.index >= self.window_start
                            && delta.index < self.window_end)
                            || (delta.index >= self.append_base && delta.index < projected_next);
                        if !received {
                            return Err(Reject::Index {
                                index: delta.index,
                                next: projected_next,
                            });
                        }
                    }
                }
                let mut changes = Vec::new();
                if !self
                    .head
                    .as_ref()
                    .is_some_and(|cached| head_matches(cached, &patch.session))
                {
                    let head = head_of(&patch.session);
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
                if !self
                    .run
                    .as_ref()
                    .is_some_and(|cached| run_matches(cached, &patch.run))
                {
                    let run = RunView::of(&patch.run);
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

/// Whether `meta` still describes `head`, field for field, without
/// building the clone `head_of` would allocate. The host repeats the
/// whole session meta in every patch, so this is the common case.
fn head_matches(head: &Head, meta: &SessionMeta) -> bool {
    head.id == meta.id
        && head.title == meta.title
        && head.model == meta.model_id
        && head.provider == meta.provider_id
        && head.reasoning == meta.reasoning
        && head.context_tokens == meta.context_tokens.or(meta.context_estimate_tokens)
        && head.context_window == meta.context_window_tokens
}

/// Whether `run` still describes `cached`, without building the
/// clone `RunView::of` would allocate (the approval input map and the
/// question options included). The host repeats the whole run state
/// in every patch, so this is the common case.
fn run_matches(cached: &RunView, run: &RunState) -> bool {
    if cached.busy != run.busy
        || cached.queued != run.queued_message_count
        || cached.save_error != run.session_save_error
    {
        return false;
    }
    let approval_matches = match (&cached.approval, &run.pending_approval) {
        (None, None) => true,
        (Some(approval), Some(request)) => {
            approval.id
                == run
                    .pending_approval_id
                    .as_deref()
                    .unwrap_or(&request.request_id)
                && approval.tool == request.name
                && approval.title == request.title
                && approval.command.as_deref()
                    == request
                        .input
                        .get("command")
                        .and_then(serde_json::Value::as_str)
                && approval.reason == request.gate_reason
                && if request.input.is_empty() {
                    approval.input.is_none()
                } else {
                    matches!(&approval.input, Some(serde_json::Value::Object(map)) if *map == request.input)
                }
        }
        _ => false,
    };
    let question_matches = match (&cached.question, &run.pending_question) {
        (None, None) => true,
        (Some(question), Some(pending)) => {
            question.id == pending.id
                && question.text == pending.question
                && question.options.as_slice() == pending.options.as_deref().unwrap_or_default()
        }
        _ => false,
    };
    approval_matches && question_matches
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
