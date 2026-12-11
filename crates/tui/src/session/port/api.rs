//! The port's public API: what the surface asks for, the backend
//! trait behind it, and the session handle that runs a driver thread.

use std::time::Duration;

use openbutler_protocol::DaemonEvent;
use tokio::sync::mpsc;

use super::driver::drive;
use crate::session::surface::{Change, Found, SavedSession};

/// How many commands may wait before the surface is told the host is behind.
pub(crate) const COMMAND_CAPACITY: usize = 32;

/// How many changes may wait before the reader stops reading.
pub(crate) const CHANGE_CAPACITY: usize = 256;

/// The longest a text run is held before it is painted, even mid-stream.
pub(crate) const FLUSH_AFTER: Duration = Duration::from_millis(24);

/// How long a command may wait for the host's acknowledgement.
///
/// A control call that never answers is not a slow host, it is a host that will
/// never answer this one: the request and its response are correlated by id, so
/// a late answer would arrive as a stray frame on a connection nobody can trust
/// any more. The deadline turns that into a sentence and a closed session
/// instead of a screen that stops moving while the operator waits.
pub(crate) const COMMAND_DEADLINE: Duration = Duration::from_secs(15);

/// The longest a text run may grow before it is released immediately.
pub(crate) const BATCH_BYTES: usize = 8 * 1024;

/// The timer's value while no text run is open. The timer is armed
/// unconditionally so the loop has one shape; with nothing pending it wakes to
/// an empty flush and goes back to waiting on the socket.
pub(crate) const IDLE: Duration = Duration::from_secs(3600);

/// What the surface asks the host to do. Nothing here is wire-shaped: the
/// adapter owns request ids, field names and the binding key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Put a message on the host's queue.
    Send(String),
    /// Answer a pending approval.
    Approve { request_id: String, allow: bool },
    /// Answer a pending question; `None` dismisses it.
    Answer {
        question_id: String,
        answer: Option<String>,
    },
    /// Stop the running turn.
    Stop,
    /// Compact this chat's transcript on the host.
    Compact,
    /// Ask the host's index what it holds for these words.
    Search(String),
    /// Bind this connection to a chat: the named one, or a fresh one.
    Attach { session: Option<String> },
}

/// The host, as the surface needs it.
///
/// `async fn` in a trait is deliberate: the port exists for one composition
/// root, so it is used through a generic parameter and never boxed. Adding
/// `+ Send` bounds would buy object safety this design does not want.
#[allow(async_fn_in_trait)]
pub trait Backend {
    type Error: std::error::Error;

    /// Binds this connection to a chat - the named one when `session` is given,
    /// a fresh one otherwise - and returns the host's list of saved chats.
    /// Everything after this is scoped to the binding the adapter now holds.
    async fn attach(&mut self, session: Option<&str>) -> Result<Vec<SavedSession>, Self::Error>;
    async fn send(&mut self, text: &str) -> Result<(), Self::Error>;
    async fn approve(&mut self, request_id: &str, allow: bool) -> Result<(), Self::Error>;
    async fn answer(&mut self, question_id: &str, answer: Option<&str>) -> Result<(), Self::Error>;
    async fn stop(&mut self) -> Result<(), Self::Error>;
    /// Asks the host to compact this chat's transcript.
    async fn compact(&mut self) -> Result<(), Self::Error>;
    /// Asks the host's index about a query; the answer is already worded.
    async fn search(&mut self, query: &str) -> Result<Found, Self::Error>;
    /// The next frame from the host, whenever it arrives.
    async fn next(&mut self) -> Result<DaemonEvent, Self::Error>;
}

/// What a surface found in its inbox.
// A frame is carried once and read once; boxing it would trade a copy for an
// allocation on every change the host sends.
#[expect(
    clippy::large_enum_variant,
    reason = "the change is moved, not stored: boxing costs an allocation per frame"
)]
#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    Change(Change),
    /// Nothing has arrived yet.
    Idle,
    /// The session thread has stopped; nothing more will arrive.
    Closed,
}

/// A running session: commands in, changes out, and the thread between them.
pub struct Session {
    commands: mpsc::Sender<Command>,
    changes: mpsc::Receiver<Change>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Session {
    /// Dials the host, binds a chat, and only then hands back a session.
    ///
    /// A surface with no host is not a state this design draws. Nothing has
    /// been said yet, and a transcript whose only line is a connection error
    /// belongs on stderr, not in a window the terminal had to be taken over
    /// for. So the handshake happens here - before any screen exists - and its
    /// refusal is returned for the caller to print and exit on.
    pub fn open<B, F, Fut>(connect: F) -> Result<Self, String>
    where
        B: Backend + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<B, B::Error>>,
    {
        Self::open_with(connect, COMMAND_DEADLINE)
    }

    /// The same, with the command deadline named. Tests use it to watch a host
    /// that never answers without waiting the production deadline out.
    pub(crate) fn open_with<B, F, Fut>(connect: F, deadline: Duration) -> Result<Self, String>
    where
        B: Backend + 'static,
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<B, B::Error>>,
    {
        let (commands, command_rx) = mpsc::channel(COMMAND_CAPACITY);
        let (change_tx, changes) = mpsc::channel(CHANGE_CAPACITY);
        let (ready, bound) = std::sync::mpsc::channel::<Result<(), String>>();
        let worker = std::thread::Builder::new()
            .name("openbutler-session".to_owned())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    let _ = ready.send(Err("the session runtime could not start".to_owned()));
                    return;
                };
                runtime.block_on(drive(connect, ready, deadline, command_rx, change_tx));
            })
            .map_err(|error| format!("the session thread could not start: {error}"))?;
        match bound.recv() {
            Ok(Ok(())) => Ok(Self {
                commands,
                changes,
                worker: Some(worker),
            }),
            Ok(Err(error)) => Err(error),
            Err(_) => Err("the session ended before it bound a chat".to_owned()),
        }
    }

    /// Hands one command to the host without blocking the painter.
    ///
    /// `false` means the queue is full or the session is gone; the caller says
    /// so on screen. Waiting here would freeze the terminal, and dropping the
    /// command silently would lose what the owner typed.
    pub fn tell(&self, command: Command) -> bool {
        self.commands.try_send(command).is_ok()
    }

    /// Takes the next change, if one is ready.
    pub fn poll(&mut self) -> Next {
        match self.changes.try_recv() {
            Ok(change) => Next::Change(change),
            Err(mpsc::error::TryRecvError::Empty) => Next::Idle,
            Err(mpsc::error::TryRecvError::Disconnected) => Next::Closed,
        }
    }

    /// Stops the driver and waits for it. Called on quit, so the socket closes
    /// before the terminal is restored and no thread outlives the screen.
    pub fn close(mut self) {
        self.hang_up();
    }

    fn hang_up(&mut self) {
        // Replacing the sender drops the real one, which is the shutdown
        // signal: the driver's `recv` returns `None` at its next poll.
        let (dead, keep) = mpsc::channel(1);
        drop(std::mem::replace(&mut self.commands, dead));
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        drop(keep);
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.hang_up();
    }
}
