//! The port the surface drives, and the task that drives it.
//!
//! The surface never names a socket. It hands [`Command`]s to a [`Backend`],
//! which is a trait: the local socket and the remote WebSocket are two
//! adapters behind it, and the test suite is a third. That is what keeps the
//! decision layer free of transport choice - the composition root picks the
//! adapter, not the conversation.
//!
//! The driver owns three things the surface should not: the blocking side of
//! the socket, the frame-to-change reduction, and the text batcher.
//!
//! * **Backpressure.** The change channel is bounded. When the painter falls
//!   behind, `send` waits and the reader stops reading, so a fast model costs a
//!   full channel instead of an unbounded queue of frames.
//! * **Batching.** Models stream one token per frame. Painting per token is
//!   both wasteful and visibly jittery, so consecutive text deltas for the same
//!   entry are merged and released after `FLUSH_AFTER`.
//! * **Shutdown.** Dropping the last command sender is the signal: the driver
//!   sees the channel close, leaves the loop and the connection closes with it.
//!   A quit does not stop the host's turn - that is a separate, explicit
//!   `session.stop`, because a turn that was started on purpose is not
//!   cancelled by closing a window.

mod api;
mod batcher;
mod driver;

pub use api::{Backend, Command, Next, Session};
pub use driver::Effect;

#[cfg(test)]
mod tests;
