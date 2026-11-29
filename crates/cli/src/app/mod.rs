//! The interactive surface: the bare `openbutler` command.
//!
//! Three parts, one job each: [`model`] is the state machine (pure),
//! [`frame`] lays that state out as toned lines (pure, testable at any
//! width), and [`run`] owns the terminal. The layout never reaches back
//! into the daemon: the shell applies tone → style and nothing else.

pub mod frame;
pub mod mock;
pub mod model;
mod run;

pub use run::{TTY_REFUSAL, run};
