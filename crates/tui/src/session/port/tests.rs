#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::api::{BATCH_BYTES, FLUSH_AFTER, IDLE};
use super::batcher::Batcher;
use super::*;
use crate::session::{Change, Entry, Found, RunView, SavedSession, Stream, Tone};
use openbutler_protocol::DaemonEvent;
use tokio::sync::mpsc;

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

    async fn attach(&mut self, session: Option<&str>) -> Result<Vec<SavedSession>, Self::Error> {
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

    async fn answer(&mut self, question_id: &str, answer: Option<&str>) -> Result<(), Self::Error> {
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
    let mut session =
        Session::open(move || async move { Ok::<_, Refused>(backend) }).expect("the chat binds");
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

/// A delta that arrives at or after the deadline is painted with
/// the run it joins, not held for another cycle: the bound is a
/// bound even when the flush timer loses every select race.
#[test]
fn a_delta_arriving_at_the_deadline_flushes_the_run() {
    let mut batcher = Batcher::default();
    let opened = Instant::now();
    batcher.take(append_text(0, "a"), opened);
    let ready = batcher.take(append_text(0, "b"), opened + FLUSH_AFTER);
    assert_eq!(ready.len(), 1, "{ready:#?}");
    assert!(
        matches!(&ready[0], Change::AppendText { delta, .. } if delta == "ab"),
        "{ready:#?}"
    );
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
