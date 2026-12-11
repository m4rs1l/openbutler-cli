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
//!   entry are merged and released after [`FLUSH_AFTER`].
//! * **Shutdown.** Dropping the last command sender is the signal: the driver
//!   sees the channel close, leaves the loop and the connection closes with it.
//!   A quit does not stop the host's turn - that is a separate, explicit
//!   `session.stop`, because a turn that was started on purpose is not
//!   cancelled by closing a window.

use std::time::{Duration, Instant};

use openbutler_protocol::DaemonEvent;
use tokio::sync::mpsc;

use super::surface::{Change, Found, SavedSession, Stream, Surface};

/// How many commands may wait before the surface is told the host is behind.
const COMMAND_CAPACITY: usize = 32;

/// How many changes may wait before the reader stops reading.
const CHANGE_CAPACITY: usize = 256;

/// The longest a text run is held before it is painted, even mid-stream.
const FLUSH_AFTER: Duration = Duration::from_millis(24);

/// How long a command may wait for the host's acknowledgement.
///
/// A control call that never answers is not a slow host, it is a host that will
/// never answer this one: the request and its response are correlated by id, so
/// a late answer would arrive as a stray frame on a connection nobody can trust
/// any more. The deadline turns that into a sentence and a closed session
/// instead of a screen that stops moving while the operator waits.
const COMMAND_DEADLINE: Duration = Duration::from_secs(15);

/// The longest a text run may grow before it is released immediately.
const BATCH_BYTES: usize = 8 * 1024;

/// The timer's value while no text run is open. The timer is armed
/// unconditionally so the loop has one shape; with nothing pending it wakes to
/// an empty flush and goes back to waiting on the socket.
const IDLE: Duration = Duration::from_secs(3600);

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
    fn open_with<B, F, Fut>(connect: F, deadline: Duration) -> Result<Self, String>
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

async fn drive<B, F, Fut>(
    connect: F,
    ready: std::sync::mpsc::Sender<Result<(), String>>,
    deadline: Duration,
    mut commands: mpsc::Receiver<Command>,
    changes: mpsc::Sender<Change>,
) where
    B: Backend,
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<B, B::Error>>,
{
    let mut surface = Surface::default();
    let mut batcher = Batcher::default();

    let mut backend = match connect().await {
        Ok(backend) => backend,
        Err(error) => {
            let _ = ready.send(Err(error.to_string()));
            return;
        }
    };
    let saved = match backend.attach(None).await {
        Ok(saved) => saved,
        Err(error) => {
            let _ = ready.send(Err(error.to_string()));
            return;
        }
    };
    if ready.send(Ok(())).is_err() {
        // The caller stopped waiting; there is nobody to serve.
        return;
    }
    if send(&changes, Change::Sessions(saved)).await.is_err() {
        return;
    }

    loop {
        // Armed every pass: a text run that just opened gets its deadline, and
        // an idle loop gets a timer that will not fire.
        let flush = tokio::time::sleep(batcher.wait(Instant::now()));
        tokio::pin!(flush);

        tokio::select! {
            // The read future is cancelled when a command wins the race. That
            // is safe with this client: the decoder, the buffer and the queue
            // of complete frames all live on the connection, not on the
            // future, and the frame that was popped is returned without an
            // await between the pop and the return.
            command = commands.recv() => {
                let Some(command) = command else { return };
                let failure = match tokio::time::timeout(deadline, perform(&mut backend, command)).await {
                    Ok(Ok(Effect::Sessions(saved))) => {
                        // A binding answers with the host's list of chats; the
                        // picker is redrawn from it, and the snapshot the host
                        // pushes next replaces the transcript.
                        if send(&changes, Change::Sessions(saved)).await.is_err() {
                            return;
                        }
                        None
                    }
                    Ok(Ok(Effect::Found(found))) => {
                        if send(&changes, Change::Search(found)).await.is_err() {
                            return;
                        }
                        None
                    }
                    Ok(Ok(Effect::None)) => None,
                    Ok(Err(error)) => Some(error.to_string()),
                    Err(_) => Some(format!(
                        "The host did not answer within {} seconds, so this session is over. \
                         Check the daemon, then open a new one.",
                        deadline.as_secs()
                    )),
                };
                if let Some(text) = failure {
                    let _ = send(&changes, Change::Problem(text)).await;
                    return;
                }
            }
            frame = backend.next() => {
                let frame = match frame {
                    Ok(frame) => frame,
                    Err(error) => {
                        let _ = send(&changes, Change::Problem(format!("The connection to the host ended: {error}"))).await;
                        return;
                    }
                };
                match surface.apply(&frame) {
                    Ok(list) => {
                        for change in list {
                            for ready in batcher.take(change, Instant::now()) {
                                if send(&changes, ready).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                    Err(reject) => {
                        if send(&changes, Change::Problem(reject.to_string())).await.is_err() {
                            return;
                        }
                    }
                }
            }
            () = &mut flush => {
                for ready in batcher.drain() {
                    if send(&changes, ready).await.is_err() {
                        return;
                    }
                }
            }
        }
    }
}

/// What a command produced, when it produced anything the screen must see.
pub enum Effect {
    /// Nothing beyond the frames the host pushes by itself.
    None,
    /// The host's list of chats, answered by a binding.
    Sessions(Vec<SavedSession>),
    /// The host's answer to a search.
    Found(Found),
}

/// Runs one command.
async fn perform<B: Backend>(backend: &mut B, command: Command) -> Result<Effect, B::Error> {
    match command {
        Command::Send(text) => {
            backend.send(&text).await?;
            Ok(Effect::None)
        }
        Command::Approve { request_id, allow } => {
            backend.approve(&request_id, allow).await?;
            Ok(Effect::None)
        }
        Command::Answer {
            question_id,
            answer,
        } => {
            backend.answer(&question_id, answer.as_deref()).await?;
            Ok(Effect::None)
        }
        Command::Stop => {
            backend.stop().await?;
            Ok(Effect::None)
        }
        Command::Compact => {
            backend.compact().await?;
            Ok(Effect::None)
        }
        Command::Search(query) => Ok(Effect::Found(backend.search(&query).await?)),
        Command::Attach { session } => {
            Ok(Effect::Sessions(backend.attach(session.as_deref()).await?))
        }
    }
}

async fn send(changes: &mpsc::Sender<Change>, change: Change) -> Result<(), ()> {
    changes.send(change).await.map_err(|_| ())
}

/// Merges a stream of text deltas into the fewest changes that mean the same
/// thing. Pure, so the merge rule is tested without a socket or a clock.
#[derive(Debug, Default)]
struct Batcher {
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
    fn take(&mut self, change: Change, now: Instant) -> Vec<Change> {
        match change {
            Change::AppendText {
                index,
                delta,
                stream,
            } => match &mut self.open {
                Some(open) if open.index == index && open.stream == stream => {
                    open.text.push_str(&delta);
                    if open.text.len() >= BATCH_BYTES {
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
    fn drain(&mut self) -> Vec<Change> {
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
    fn wait(&self, now: Instant) -> Duration {
        match &self.open {
            Some(open) => open.deadline.saturating_duration_since(now),
            None => IDLE,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use super::*;
    use crate::session::{Entry, RunView, Tone};

    /// A refused call, as a host that is not there reports it.
    #[derive(Debug)]
    struct Refused(String);

    impl std::fmt::Display for Refused {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "{}", self.0)
        }
    }

    impl std::error::Error for Refused {}

    #[derive(Default)]
    struct Log {
        calls: Vec<String>,
    }

    /// The third adapter: a host made of a channel.
    ///
    /// It exists so the whole loop - bind, read, act, shut down - runs with no
    /// socket, no daemon and no network. If this test ever needs a real
    /// connection, the port has stopped being a seam.
    struct Fake {
        log: Arc<Mutex<Log>>,
        frames: mpsc::UnboundedReceiver<DaemonEvent>,
        refuse: Option<String>,
        mute: bool,
    }

    fn fake() -> (Fake, mpsc::UnboundedSender<DaemonEvent>, Arc<Mutex<Log>>) {
        let (host, frames) = mpsc::unbounded_channel();
        let log = Arc::new(Mutex::new(Log::default()));
        let fake = Fake {
            log: Arc::clone(&log),
            frames,
            refuse: None,
            mute: false,
        };
        (fake, host, log)
    }

    impl Fake {
        fn note(&self, call: String) {
            if let Ok(mut log) = self.log.lock() {
                log.calls.push(call);
            }
        }
    }

    impl Backend for Fake {
        type Error = Refused;

        async fn attach(
            &mut self,
            session: Option<&str>,
        ) -> Result<Vec<SavedSession>, Self::Error> {
            self.note(match session {
                Some(id) => format!("attach {id}"),
                None => "attach new".to_owned(),
            });
            match self.refuse.take() {
                Some(reason) => Err(Refused(reason)),
                None => Ok(Vec::new()),
            }
        }

        async fn send(&mut self, text: &str) -> Result<(), Self::Error> {
            self.note(format!("send {text}"));
            if self.mute {
                // A host that takes the request and never answers it.
                std::future::pending::<()>().await;
            }
            Ok(())
        }

        async fn approve(&mut self, request_id: &str, allow: bool) -> Result<(), Self::Error> {
            self.note(format!("approve {request_id} {allow}"));
            Ok(())
        }

        async fn answer(
            &mut self,
            question_id: &str,
            answer: Option<&str>,
        ) -> Result<(), Self::Error> {
            self.note(format!("answer {question_id} {answer:?}"));
            Ok(())
        }

        async fn stop(&mut self) -> Result<(), Self::Error> {
            self.note("stop".to_owned());
            Ok(())
        }

        async fn compact(&mut self) -> Result<(), Self::Error> {
            self.note("compact".to_owned());
            Ok(())
        }

        async fn search(&mut self, query: &str) -> Result<Found, Self::Error> {
            self.note(format!("search {query}"));
            Ok(Found {
                lines: vec![format!("hit for {query}")],
                total: 1,
            })
        }

        async fn next(&mut self) -> Result<DaemonEvent, Self::Error> {
            match self.frames.recv().await {
                Some(frame) => Ok(frame),
                None => Err(Refused("the test closed the lane".to_owned())),
            }
        }
    }

    const LIMIT: Duration = Duration::from_secs(5);

    fn until<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
        let deadline = Instant::now() + LIMIT;
        loop {
            if let Some(value) = check() {
                return value;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Polls until one change satisfies `wanted`, skipping the rest.
    fn until_change(session: &mut Session, mut wanted: impl FnMut(&Change) -> bool) -> Change {
        until("a matching change", || {
            loop {
                match session.poll() {
                    Next::Change(change) => {
                        if wanted(&change) {
                            return Some(change);
                        }
                    }
                    Next::Idle | Next::Closed => return None,
                }
            }
        })
    }

    fn frame(json: &str) -> DaemonEvent {
        serde_json::from_str(json).expect("the frame is valid JSON for the protocol")
    }

    fn notification(message: &str) -> DaemonEvent {
        frame(&format!(
            r#"{{"event":"notification","version":2,"title":"","message":"{message}"}}"#
        ))
    }

    fn append_text(index: i64, delta: &str) -> Change {
        Change::AppendText {
            index,
            delta: delta.to_owned(),
            stream: Stream::Text,
        }
    }

    /// The whole loop runs on the port alone: bind, take a frame, act on a
    /// command, and shut down without waiting for a socket that is not there.
    #[test]
    fn the_conversation_runs_on_a_host_made_of_a_channel() {
        let (backend, host, log) = fake();
        let mut session = Session::open(move || async move { Ok::<_, Refused>(backend) })
            .expect("the session thread starts");
        host.send(notification("build is green"))
            .expect("the host is up");

        let seen = until_change(&mut session, |change| matches!(change, Change::Local(_)));
        assert_eq!(
            seen,
            Change::Local(Entry::Notice {
                text: "build is green".to_owned(),
                tone: Some(Tone::Info)
            })
        );

        assert!(
            session.tell(Command::Send("cpu disk ram".to_owned())),
            "the command fits in the channel"
        );
        until("the send reaching the host", || {
            let locked = log.lock().ok()?;
            (locked.calls.iter().any(|call| call == "send cpu disk ram")).then_some(())
        });

        // Shutting down is the surface's last act: it must return, not hang on
        // a read that will never complete.
        let started = Instant::now();
        session.close();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "closing waits for the driver: {:?}",
            started.elapsed()
        );
    }

    /// Every command reaches the host with the arguments it was given. A
    /// dropped or swapped argument here is a wrong decision sent back.
    #[test]
    fn a_command_carries_its_arguments_to_the_host() {
        let (backend, _host, log) = fake();
        let session = Session::open(move || async move { Ok::<_, Refused>(backend) })
            .expect("the session thread starts");

        assert!(session.tell(Command::Approve {
            request_id: "approval-7".to_owned(),
            allow: true
        }));
        assert!(session.tell(Command::Answer {
            question_id: "q-1".to_owned(),
            answer: Some("0.0.8".to_owned())
        }));
        assert!(session.tell(Command::Stop));

        until("the three calls", || {
            let locked = log.lock().ok()?;
            (locked.calls.len() >= 4).then_some(())
        });
        let calls = log.lock().expect("the log").calls.clone();
        assert_eq!(
            calls,
            vec![
                "attach new",
                "approve approval-7 true",
                "answer q-1 Some(\"0.0.8\")",
                "stop"
            ]
        );
    }

    /// A host that will not bind is said out loud, once, and the session ends
    /// instead of retrying in the dark.
    #[test]
    fn a_refused_attach_is_an_error_before_any_screen() {
        let (mut backend, _host, _log) = fake();
        backend.refuse = Some("the chat would not bind".to_owned());
        let Err(refused) = Session::open(move || async move { Ok::<_, Refused>(backend) }) else {
            panic!("a refusal is an error, not a screen");
        };
        assert!(refused.contains("the chat would not bind"), "{refused}");
    }

    /// A host that cannot be dialled at all is the same class of answer: an
    /// error the caller prints and exits on, never a window.
    #[test]
    fn a_host_that_cannot_be_dialled_is_an_error() {
        let Err(refused) = Session::open(|| async {
            Err::<Fake, _>(Refused(
                "cannot connect to the daemon at pipe - is it running?".to_owned(),
            ))
        }) else {
            panic!("a dial failure is an error");
        };
        assert!(refused.contains("is it running?"), "{refused}");
    }

    /// A host that dies after the chat was bound is a different thing: the
    /// conversation exists, so its loss is said on the transcript.
    #[test]
    fn a_host_that_dies_mid_session_is_a_line() {
        let (backend, host, _log) = fake();
        let mut session = Session::open(move || async move { Ok::<_, Refused>(backend) })
            .expect("the chat binds");
        drop(host);

        let seen = until_change(&mut session, |change| matches!(change, Change::Problem(_)));
        assert!(
            matches!(&seen, Change::Problem(text) if text.contains("connection to the host ended")),
            "{seen:#?}"
        );
    }

    /// Two hundred tokens arrive as one change, not two hundred: the painter
    /// gets one write per deadline instead of one per token.
    #[test]
    fn a_text_run_is_released_as_one_change() {
        let mut batcher = Batcher::default();
        let mut ready = Vec::new();
        for _ in 0..200 {
            ready.extend(batcher.take(append_text(0, "a"), Instant::now()));
        }
        assert!(ready.is_empty(), "a run waits for its deadline: {ready:#?}");

        let released = batcher.drain();
        assert_eq!(released.len(), 1, "{released:#?}");
        match &released[0] {
            Change::AppendText {
                index,
                delta,
                stream,
            } => {
                assert_eq!(delta.chars().count(), 200);
                assert_eq!(*index, 0);
                assert_eq!(*stream, Stream::Text);
            }
            other => panic!("{other:?}"),
        }
    }

    /// A state change must not overtake the text it follows: the turn's
    /// "done" line would land above the answer's last words.
    #[test]
    fn a_state_change_flushes_the_open_run_first() {
        let mut batcher = Batcher::default();
        assert!(
            batcher
                .take(append_text(0, "half a sen"), Instant::now())
                .is_empty()
        );
        let ready = batcher.take(Change::Run(RunView::default()), Instant::now());
        assert_eq!(ready.len(), 2, "{ready:#?}");
        assert!(
            matches!(&ready[0], Change::AppendText { delta, .. } if delta == "half a sen"),
            "{ready:#?}"
        );
        assert!(matches!(&ready[1], Change::Run(_)), "{ready:#?}");
    }

    /// Text for a newer entry releases the older entry's run first, so the
    /// transcript can never be assembled out of order.
    #[test]
    fn a_delta_for_another_entry_does_not_reorder_the_transcript() {
        let mut batcher = Batcher::default();
        assert!(
            batcher
                .take(append_text(0, "one"), Instant::now())
                .is_empty()
        );
        let ready = batcher.take(append_text(1, "two"), Instant::now());
        assert_eq!(ready.len(), 1, "the first entry goes first: {ready:#?}");
        assert!(
            matches!(&ready[0], Change::AppendText { index, delta, .. } if *index == 0 && delta == "one"),
            "{ready:#?}"
        );
        let last = batcher.drain();
        assert!(
            matches!(&last[0], Change::AppendText { index, delta, .. } if *index == 1 && delta == "two"),
            "{last:#?}"
        );
    }

    /// The timer is armed only while something is held; an idle conversation
    /// must not wake the painter every frame.
    #[test]
    fn the_flush_deadline_is_only_armed_while_a_run_is_open() {
        let mut batcher = Batcher::default();
        let opened = Instant::now();
        assert_eq!(batcher.wait(opened), IDLE, "an idle loop waits on the host");
        batcher.take(append_text(0, "a"), opened);
        assert_eq!(
            batcher.wait(opened),
            FLUSH_AFTER,
            "a held run gets a deadline"
        );
    }

    /// The deadline is fixed when a run opens: a later delta joining the
    /// same run must not push the flush out, or a steady stream would
    /// never be painted until the byte cap or a pause.
    #[test]
    fn a_later_delta_does_not_postpone_the_flush_deadline() {
        let mut batcher = Batcher::default();
        let opened = Instant::now();
        batcher.take(append_text(0, "a"), opened);
        let joined = opened + Duration::from_millis(10);
        batcher.take(append_text(0, "b"), joined);
        assert_eq!(
            batcher.wait(joined),
            FLUSH_AFTER - Duration::from_millis(10),
            "the deadline counts from the run's first delta"
        );
        assert_eq!(batcher.wait(opened + FLUSH_AFTER), Duration::ZERO);
    }

    /// A run that grows past the cap is released without waiting for the
    /// deadline, so a burst of tokens cannot grow the buffer without bound.
    #[test]
    fn a_run_past_the_cap_is_released_at_once() {
        let mut batcher = Batcher::default();
        assert!(
            batcher
                .take(append_text(0, &"x".repeat(16)), Instant::now())
                .is_empty()
        );
        let ready = batcher.take(append_text(0, &"x".repeat(BATCH_BYTES)), Instant::now());
        assert_eq!(ready.len(), 1, "{ready:#?}");
    }
    /// A host that takes a command and never answers must not freeze the
    /// screen. The request and its answer are correlated by id, so a late
    /// answer would arrive on a connection nobody can trust: the deadline says
    /// so and ends the session.
    #[test]
    fn a_host_that_never_answers_is_said_out_loud() {
        let (mut backend, _host, _log) = fake();
        backend.mute = true;
        let mut session = Session::open_with(
            move || async move { Ok::<_, Refused>(backend) },
            Duration::from_millis(50),
        )
        .expect("the chat binds");

        assert!(session.tell(Command::Send("hi".to_owned())));
        let seen = until_change(&mut session, |change| matches!(change, Change::Problem(_)));
        assert!(
            matches!(&seen, Change::Problem(text) if text.contains("did not answer")),
            "{seen:#?}"
        );
        until("the session to close", || {
            matches!(session.poll(), Next::Closed).then_some(())
        });
    }

    /// The surface's whole command set stays inside the member's keys.
    ///
    /// One row per `Command` variant, paired with the action its adapters
    /// send; the action's capability comes from the protocol catalog, so
    /// the seed assertion reads the same table the dispatch gate does.
    /// The mapping `match` is exhaustive: a new variant does not compile
    /// here until its action row is written, which is the moment this
    /// assertion has to decide what it means for a member.
    #[test]
    fn every_surface_command_stays_within_the_member_keys() {
        let member = [
            "sessions.read",
            "sessions.write",
            "catalog.read",
            "status.read",
            "notifications",
        ];
        let pairs = [
            (Command::Send(String::new()), "session.send"),
            (
                Command::Approve {
                    request_id: String::new(),
                    allow: true,
                },
                "session.approve",
            ),
            (
                Command::Answer {
                    question_id: String::new(),
                    answer: None,
                },
                "session.answer",
            ),
            (Command::Stop, "session.stop"),
            (Command::Compact, "session.compact"),
            (Command::Search(String::new()), "session.search"),
            (Command::Attach { session: None }, "attach"),
        ];
        for (command, action) in pairs {
            // Exhaustive over the enum: adding a variant without a row
            // here fails the build (E0004), not the host's live gate.
            fn wire_action(command: &Command) -> &'static str {
                match command {
                    Command::Send(_) => "session.send",
                    Command::Approve { .. } => "session.approve",
                    Command::Answer { .. } => "session.answer",
                    Command::Stop => "session.stop",
                    Command::Compact => "session.compact",
                    Command::Search(_) => "session.search",
                    Command::Attach { .. } => "attach",
                }
            }
            assert_eq!(wire_action(&command), action, "row drift for {command:?}");
            let entry = openbutler_protocol::find(action)
                .unwrap_or_else(|| panic!("{action} must be catalogued"));
            let key = entry.capability.as_str();
            assert!(
                member.contains(&key),
                "{command:?} reaches `{action}` which needs `{key}` - outside the member seed"
            );
        }
    }
}
