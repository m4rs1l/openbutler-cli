//! The text batcher: consecutive deltas for one entry merge into
//! the fewest changes that mean the same thing.

use std::time::{Duration, Instant};

use crate::session::surface::{Change, Stream};

use super::api::{BATCH_BYTES, FLUSH_AFTER, IDLE};

/// Merges a stream of text deltas into the fewest changes that mean the same
/// thing. Pure, so the merge rule is tested without a socket or a clock.
#[derive(Debug, Default)]
pub(crate) struct Batcher {
    open: Option<Open>,
}

#[derive(Debug)]
struct Open {
    index: i64,
    stream: Stream,
    text: String,
    /// When this run must be painted, fixed when the run opened: a later
    /// delta joining the run never moves it, or a steady stream would
    /// postpone the flush forever.
    deadline: Instant,
}

impl Batcher {
    /// Files one change and returns whatever may be painted now. `now`
    /// is the caller's clock: a run's deadline is set from it when the
    /// run opens and never moves while the run stays open.
    pub(crate) fn take(&mut self, change: Change, now: Instant) -> Vec<Change> {
        match change {
            Change::AppendText {
                index,
                delta,
                stream,
            } => match &mut self.open {
                Some(open) if open.index == index && open.stream == stream => {
                    open.text.push_str(&delta);
                    if open.text.len() >= BATCH_BYTES || now >= open.deadline {
                        self.drain()
                    } else {
                        Vec::new()
                    }
                }
                _ => {
                    // A different entry means the open run belongs to a line
                    // that is no longer the newest one: release it first, so
                    // the transcript never reorders.
                    let mut ready = self.drain();
                    self.open = Some(Open {
                        index,
                        stream,
                        text: delta,
                        deadline: now + FLUSH_AFTER,
                    });
                    ready.shrink_to_fit();
                    ready
                }
            },
            other => {
                let mut ready = self.drain();
                ready.push(other);
                ready
            }
        }
    }

    /// Releases the open run, if any.
    pub(crate) fn drain(&mut self) -> Vec<Change> {
        match self.open.take() {
            Some(open) => vec![Change::AppendText {
                index: open.index,
                delta: open.text,
                stream: open.stream,
            }],
            None => Vec::new(),
        }
    }

    /// How long the loop may wait before it must flush again: the time
    /// left until the open run's deadline, or the idle timer.
    pub(crate) fn wait(&self, now: Instant) -> Duration {
        match &self.open {
            Some(open) => open.deadline.saturating_duration_since(now),
            None => IDLE,
        }
    }
}
