//! Reproduces a rendering defect in opentui 0.9.9 and 0.9.10, without a terminal.
//!
//! Two strategies both change what the screen should show, one second apart:
//!
//! - `set_text` on the text already on screen: the native node holds the new
//!   text (the probe prints it), frames are painted, and none of them carries
//!   the change.
//! - appending a new child: 17 of 19 frames carry it.
//!
//! So a content update to an existing node never reaches the frame; only adding
//! a node does. That is why a streamed answer shows its first sentence and then
//! stops: the row exists, and the rest of the text lands in it.
//!
//! The terminal's opening answers are sent before the loop starts, as opentui's
//! own host tests do; without them the app keeps its first frame and nothing is
//! measurable.
//!
//! ```text
//! cargo run -p openbutler-tui --example frames
//! ```

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use opentui::prelude::*;
use opentui::remote::{RemoteLink, RemoteOptions, RemoteTerminal};

fn measure(name: &str, strategy: impl Fn(&App, Text, Arc<AtomicUsize>) + 'static) {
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
            while start.elapsed() < Duration::from_secs(2) {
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
    .expect("a remote app");
    let text = Text::new(&app, "before");
    app.root().child(&text);
    let ticks = Arc::new(AtomicUsize::new(0));
    strategy(&app, text.clone(), Arc::clone(&ticks));
    let probe = text.clone();
    app.set_interval(Duration::from_millis(900), move |cx| {
        println!("  the native node holds: {:?}", probe.text());
        cx.quit();
    });
    app.run().expect("the app runs");
    let output = drain.join().unwrap_or_default();
    println!(
        "{name}: ticks {}, frames {}, frames carrying the change {}",
        ticks.load(Ordering::SeqCst),
        output.matches("\x1b\x5b?2026h").count(),
        output.matches("after").count()
    );
}

fn main() {
    measure("set_text on the node already there", |app, text, ticks| {
        app.set_interval(Duration::from_millis(50), move |cx| {
            let tick = ticks.fetch_add(1, Ordering::SeqCst) + 1;
            text.set_text(format!("after {tick}"));
            cx.app().request_redraw();
        });
    });
    measure("a new child each time", |app, _text, ticks| {
        let root = app.root();
        app.set_interval(Duration::from_millis(50), move |cx| {
            let tick = ticks.fetch_add(1, Ordering::SeqCst) + 1;
            root.child(&Text::new(cx.app(), format!("after {tick}")));
            cx.app().request_redraw();
        });
    });
    measure("replace the node each time", |app, text, ticks| {
        let root = app.root();
        root.child(&text);
        let current = std::cell::RefCell::new(text);
        app.set_interval(Duration::from_millis(50), move |cx| {
            let tick = ticks.fetch_add(1, Ordering::SeqCst) + 1;
            let fresh = Text::new(cx.app(), format!("after {tick}"));
            let old = current.replace(fresh.clone());
            old.set_text("");
            root.child(&fresh);
            cx.app().request_redraw();
        });
    });
}
