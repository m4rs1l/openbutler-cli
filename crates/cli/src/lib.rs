//! OpenButler command-line client.
//!
//! The CLI is a thin consumer: it derives the daemon endpoint, sends
//! envelopes from `openbutler-protocol`, and renders the state the daemon
//! computed. No rule, filter, or count is produced here.

//! the daemon through the same code these commands do, and neither crate owns the
// other.
pub use openbutler_client as client;
pub use openbutler_client::remote;
pub mod catalog;
pub mod commands;
pub mod data_dir;
pub mod machine_id;
pub mod settings;
pub mod ui;
pub mod uninstall;
pub mod visibility;

/// The surface's adapter over the client ring. Only a build that carries the
/// surface has anything to adapt.
#[cfg(feature = "tui")]
pub mod backend;

mod app;
mod args;
mod dispatch;
mod error;

pub use app::main_entry;
pub use args::{
    ActionsCommand, BackupCommand, ConfigCommand, DaemonCommand, DeviceCommand, EventsCommand,
    ExecutorCommand, KeysCommand, NotificationsCommand, OnOff, SessionsCommand, UserCommand,
};
pub use args::{Cli, Command, VERSION_IDENTITY, identity};
pub use dispatch::execute;
pub use error::CliError;
