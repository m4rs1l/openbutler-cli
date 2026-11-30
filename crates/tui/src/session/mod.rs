//! The session core: protocol frames in, changes out, and the port the surface
//! drives.
//!
//! The layering, top to bottom, is the whole point of this module:
//!
//! ```text
//!   drawing (opentui)    reads Change, writes Command
//!          |
//!   surface::Surface     frame -> Change, pure, no I/O
//!          |
//!   port::Backend        the trait: socket, WebSocket, or a test double
//! ```
//!
//! Nothing below `Backend` knows a widget exists, and nothing above it knows a
//! socket does. A change is data, so every rule in the reducer has a test that
//! never opens a connection.

mod entry;
mod port;
mod surface;

pub use entry::{Compaction, Entry, Tone, Tool, ToolState};
pub use port::{Backend, Command, Effect, Next, Session};
pub use surface::{
    Approval, Change, Found, Head, Indexed, Question, RunView, SavedSession, Stream, Surface,
};
