//! The driver loop: commands in, frames reduced and batched,
//! changes out.

use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::session::surface::{Change, Found, SavedSession, Surface};

use super::api::{Backend, Command};
use super::batcher::Batcher;

pub(crate) async fn drive<B, F, Fut>(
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
