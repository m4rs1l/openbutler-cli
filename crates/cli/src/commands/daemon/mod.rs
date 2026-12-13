//! `openbutler daemon <subcommand>` — host lifecycle over the local pipe.
//!
//! `status` shares the render authority with `openbutler info` (one
//! report, two spellings). `stop` fires the host's own `stop` action —
//! it acks before shutting down — and then waits for the endpoint to go
//! away. Nothing here terminates a process: this build keeps no pid
//! record, so identity can never be verified, and the timeout answer is
//! the source's refusal sentence saying exactly that.

mod lifecycle;
mod spawn;
mod wire;

pub use lifecycle::{enable, restart, restart_with, status, stop, uninstall, update};
pub use spawn::{run_foreground, run_foreground_with, start, start_with};

pub(crate) use spawn::resolve_daemon_exe;
pub(crate) use wire::{call_fields, require_declared};
