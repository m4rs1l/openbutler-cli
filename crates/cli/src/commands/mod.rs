//! The S1 commands: one file per verb, each = envelope in, rendered text
//! out. Shared plumbing (dial, correlate, unwrap the success/failure union)
//! lives in [`ask`].

pub mod about;
pub mod agent_computer;
pub mod approve;
pub mod audit;
pub mod backup;
pub mod config;
pub mod connect;
pub mod daemon;
pub mod device;
pub mod executor;
pub mod info;
pub mod keys;
pub mod ledger;
pub mod local_mcp;
pub mod log;
pub mod login;
pub mod logout;
pub mod mcp;
pub mod models;
pub mod notifications;
pub mod policy;
pub mod prompt;
pub mod providers;
pub mod rpc;
pub mod rules;
pub mod run;
pub mod session;

pub mod sandbox;
pub mod sessions;
pub mod skills;
pub mod terminal;
pub mod usage;
pub mod user;
pub mod whoami;

pub use rpc::{ask, ask_with, whoami_line};
pub(crate) use rpc::{call_request, status_request};
