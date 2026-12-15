//! Drives the real stack against a live host, without a terminal.
//!
//! The surface itself needs a terminal, which is exactly what a headless
//! verification does not have. This example is the missing half: it connects
//! through the real adapter, binds a real chat, sends a real message and prints
//! every change the session core produces - so "does the adapter speak to a
//! daemon, and do the frames become changes?" is answered by a run, not by a
//! reading.
//!
//! With a host up on the same data directory:
//!
//! ```text
//! OPENBUTLER_DATA_DIR=/tmp/ob cargo run --example session_probe --features tui
//! ```
//!
//! It is not part of the product and must not be shipped.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use openbutler_cli::backend::ClientBackend;
use openbutler_tui::session::{Command, Next, Session};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The same resolution the product uses: the environment when it names a
    // directory, the platform default otherwise.
    let dir = match std::env::var_os("OPENBUTLER_DATA_DIR") {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => openbutler_cli::data_dir::data_dir(),
    };
    // `--open <id>` binds an existing chat instead of sending anything, which is
    // how a second attach on a live connection is checked.
    let mut args = std::env::args().skip(1);
    let mut open: Option<String> = None;
    let mut noop = false;
    let mut search: Option<String> = None;
    let mut prompt = String::from("say hello in one word");
    while let Some(arg) = args.next() {
        if arg == "--open" {
            open = args.next();
        } else if arg == "--search" {
            // Ask the host's index and print the lines it words for us.
            search = Some(args.next().unwrap_or_default());
        } else if arg == "--noop" {
            // Bind and say nothing: the check that an empty chat leaves no record.
            noop = true;
        } else {
            prompt = arg;
        }
    }

    let mut session =
        Session::open(move || async move { ClientBackend::connect(&dir, None).await })?;
    if noop {
        let until = Instant::now() + Duration::from_secs(4);
        while Instant::now() < until {
            match session.poll() {
                Next::Change(change) => println!("{change:?}"),
                Next::Idle => std::thread::sleep(Duration::from_millis(20)),
                Next::Closed => break,
            }
        }
        return Ok(());
    }
    if let Some(query) = search {
        println!("connected · searching {query:?}");
        if !session.tell(Command::Search(query)) {
            return Err("the session would not take the search".into());
        }
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            match session.poll() {
                Next::Change(change) => match &change {
                    openbutler_tui::session::Change::Search(found) => {
                        println!("total {} · {} lines", found.total, found.lines.len());
                        for line in &found.lines {
                            println!("  {line}");
                        }
                        return Ok(());
                    }
                    openbutler_tui::session::Change::Problem(text) => {
                        println!("problem: {text}");
                        return Ok(());
                    }
                    _ => {}
                },
                Next::Idle => std::thread::sleep(Duration::from_millis(20)),
                Next::Closed => {
                    println!("the session closed before the search answered");
                    return Ok(());
                }
            }
        }
        println!("the search timed out");
        return Ok(());
    }
    match &open {
        Some(id) => {
            println!("connected · binding chat {id}");
            if !session.tell(Command::Attach {
                session: Some(id.clone()),
            }) {
                return Err("the session would not take the binding".into());
            }
        }
        None => {
            println!("connected · sending {prompt:?}");
            if !session.tell(Command::Send(prompt)) {
                return Err("the session would not take the message".into());
            }
        }
    }

    let deadline = Instant::now() + Duration::from_secs(90);
    let started = Instant::now();
    let mut seen = 0usize;
    let mut running = false;
    while Instant::now() < deadline {
        match session.poll() {
            Next::Change(change) => {
                seen += 1;
                println!(
                    "{:>6.2}s {seen:>3} {change:?}",
                    started.elapsed().as_secs_f64()
                );
                if let openbutler_tui::session::Change::Run(run) = &change {
                    running |= run.busy;
                    // A turn that has started and then gone idle is a finished
                    // turn: that is the end this probe waits for.
                    if running && !run.busy {
                        println!("turn finished after {seen} changes");
                        return Ok(());
                    }
                }
            }
            Next::Idle => std::thread::sleep(Duration::from_millis(20)),
            Next::Closed => {
                println!("the session closed after {seen} changes");
                return Ok(());
            }
        }
    }
    println!("timed out after {seen} changes");
    Ok(())
}
