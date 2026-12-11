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

mod reducer;
mod types;

pub use reducer::Surface;
pub use types::{Approval, Change, Found, Head, Indexed, Question, RunView, SavedSession, Stream};

#[cfg(test)]
mod tests;
