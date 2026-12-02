//! Streams an answer through the real `Board` and the real frame loop, without
//! a terminal, and counts how often each word reaches the painted frames.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use openbutler_tui::Board;
use openbutler_tui::session::{Change, Entry, Stream};
use opentui::prelude::*;
use opentui::remote::{RemoteLink, RemoteOptions, RemoteTerminal};

fn main() {
    let bell = Arc::new((Mutex::new(()), Condvar::new()));
    let wake = {
        let bell = Arc::clone(&bell);
        move || {
            let (lock, signal) = &*bell;
            let _held = lock.lock().unwrap_or_else(|error| error.into_inner());
            signal.notify_all();
        }
    };
    let (terminal, link) = RemoteTerminal::new(RemoteOptions::default(), wake).expect("a terminal");
    let link = Arc::new(link);
    link.send_input(b"\x1b\x5b4;1R\x1b\x5b4;480;800t");
    let drain = {
        let link: Arc<RemoteLink> = Arc::clone(&link);
        std::thread::spawn(move || {
            let start = Instant::now();
            let mut seen = String::new();
            while start.elapsed() < Duration::from_secs(5) {
                let bytes: Vec<u8> = link.take_output(64 * 1024);
                if bytes.is_empty() {
                    std::thread::sleep(Duration::from_millis(5));
                } else {
                    seen.push_str(&String::from_utf8_lossy(&bytes));
                }
            }
            seen
        })
    };
    let app = App::remote(
        terminal,
        AppOptions::default().with_theme(Theme::terminal()),
    )
    .expect("app");
    let board = Rc::new(RefCell::new(Board::build(&app)));
    board.borrow_mut().apply(
        &app,
        Change::Append {
            index: 1,
            entry: Entry::Assistant {
                text: "alpha".to_owned(),
            },
        },
    );
    let words: Vec<String> = (1..=60).map(|n| format!("line{n:02}\n\n")).collect();
    let tick = Rc::new(RefCell::new(0usize));
    {
        let board = Rc::clone(&board);
        let tick = Rc::clone(&tick);
        app.set_interval(Duration::from_millis(40), move |cx| {
            let n = *tick.borrow();
            if n < words.len() {
                board.borrow_mut().apply(
                    cx.app(),
                    Change::AppendText {
                        index: 1,
                        delta: words[n].clone(),
                        stream: Stream::Text,
                    },
                );
                *tick.borrow_mut() += 1;
            }
            board.borrow().fit(cx.app());
        });
    }
    app.set_interval(Duration::from_millis(4000), |cx| cx.quit());
    app.run().expect("run");
    let out = drain.join().unwrap_or_default();
    let mut plain = String::new();
    let mut chars = out.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for next in chars.by_ref() {
                    if next.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            plain.push(ch);
        }
    }
    println!("frames {}", out.matches("\u{1b}[?2026h").count());
    let tail: String = plain
        .chars()
        .rev()
        .take(300)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    println!("tail: {tail:?}");
}
