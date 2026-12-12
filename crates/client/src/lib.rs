//! The client ring: one connection to a daemon, local or remote.
//!
//! Everything here is transport and correlation. What a request means, what a
//! frame looks like, and every validation rule come from `openbutler-protocol`;
//! what to draw and what a command does belong to the crates above this one.
//!
//! The adapter choice is data, not a code path: [`Client::connect`] uses the
//! stored backend when there is one and the local endpoint otherwise, and
//! [`Client::dial_remote`] takes an address. There is no silent fallback in
//! either direction - a backend that fails to authenticate is an error, never a
//! quiet question to the local socket.

mod client;
pub mod remote;

pub use client::{
    Client, ClientError, address_of, control_plane_address, format_address, parse_address,
    unreachable_sentence,
};
