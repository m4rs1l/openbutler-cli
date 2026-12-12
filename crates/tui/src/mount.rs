//! Wiring: build the board, connect the composer, keys, pointer, paste
//! and tick to it, and run the app until the operator quits.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Instant;

use opentui::prelude::*;

use crate::input::{Key, esc_press, key_command, read_key, submit_command};
use crate::session::{Command, Next, Session, Tone};
use crate::theme::palette;
use crate::{Board, TICK, ThemeSaver, footer_for};

/// Opens the surface on the terminal and runs it until the operator quits.
/// What the surface starts with: the theme to draw, and where a change to it
/// is written for the next run.
#[derive(Default)]
pub struct Options {
    pub theme: Option<String>,
    pub save_theme: Option<ThemeSaver>,
}

pub fn run(session: Session) -> Result<(), String> {
    run_with(session, Options::default())
}

pub fn run_with(session: Session, options: Options) -> Result<(), String> {
    let name = options.theme.clone().unwrap_or_else(|| "dark".to_owned());
    let app = App::new(AppOptions::default().with_theme(palette(&name)))
        .map_err(|error| error.to_string())?;
    mount(&app, session, options);
    app.run().map_err(|error| error.to_string())
}

/// Builds the screen and wires the three ways it changes: a submitted line, a
/// key, and the tick that carries the host's frames.
/// Runs `f` against the board when nobody holds it mutably:
/// the single try-borrow behind every event wiring below. A held
/// board (mid-paint) drops the event, exactly as the inline
/// let-else guards did.
fn with_board<R>(board: &Rc<RefCell<Board>>, f: impl FnOnce(&mut Board) -> R) -> Option<R> {
    let Ok(mut board) = board.try_borrow_mut() else {
        return None;
    };
    Some(f(&mut board))
}

fn mount(app: &App, session: Session, options: Options) {
    let board = Rc::new(RefCell::new(Board::build(app)));
    {
        let mut board = board.borrow_mut();
        if let Some(name) = options.theme.clone() {
            *board.theme_name.borrow_mut() = name;
        }
        board.save_theme = options.save_theme;
        board.apply_theme(app);
    }
    let session = Rc::new(RefCell::new(session));

    let tell: Rc<dyn Fn(Command)> = {
        let session = Rc::clone(&session);
        Rc::new(move |command| {
            session.borrow().tell(command);
        })
    };

    // The composer: a message on the wire, or the answer to a question.
    {
        let input = board.borrow().input.clone();
        let board = Rc::clone(&board);
        let tell = Rc::clone(&tell);
        input.on_submit(move |cx, text| {
            with_board(&board, |mut board| {
                let line = text.trim().to_owned();
                if line.is_empty() {
                    return;
                }
                board.input.set_text("");
                // The `/` menu is a chooser: Enter takes the chosen command, even
                // when the composer holds only the prefix that found it.
                if let Some(chosen) = board.slash_choice() {
                    board.slash = None;
                    board.paint_slash(cx.app());
                    if let Some(command) = board.run_command(cx.app(), chosen) {
                        tell(command);
                    }
                    return;
                }
                // A leading slash is for this client; everything else is for the
                // host.
                if line.starts_with('/') {
                    if let Some(command) = board.slash(cx.app(), &line) {
                        tell(command);
                    }
                    return;
                }
                // Folded pastes go back to their text before the host sees the
                // line: the marker is the composer's, not the message's.
                let line = board.expand_pastes(&line);
                if let Some(command) = submit_command(&board.run, &line) {
                    // A turn written while the model is working waits its turn:
                    // the card names it.
                    if board.run.busy && board.run.question.is_none() {
                        board.note_queued(&line);
                    }
                    board.remember(&line);
                    tell(command);
                }
            });
        });
    }

    // The keys: quitting, stopping, and the two numbers an approval takes.
    {
        let board = Rc::clone(&board);
        let tell = Rc::clone(&tell);
        app.on_key_capture(move |cx, key| {
            with_board(&board, |mut board| {
                match read_key(key) {
                    // A selection is what Ctrl+C is for first: copying never
                    // quarrels with quitting or clearing the line.
                    Key::Copy => {
                        copy_selection(&mut board, cx.app(), false);
                    }
                    Key::CtrlC if cx.app().selected_text().is_some() => {
                        copy_selection(&mut board, cx.app(), true);
                    }
                    // An empty composer means quit; a line means "clear it", so a
                    // fat-fingered Ctrl+C never throws away a half-written turn.
                    Key::CtrlC if board.input.text().is_empty() => cx.quit(),
                    Key::CtrlC => {
                        board.input.set_text("");
                    }
                    Key::Escape if board.search.is_some() => {
                        board.close_search();
                        cx.app().request_redraw();
                    }
                    Key::Enter if board.search.is_some() => {
                        board.close_search();
                        cx.app().request_redraw();
                    }
                    // The modal owns the keyboard while it is up.
                    _ if board.search.is_some() => {}
                    Key::CtrlK => board.toggle_picker(cx.app()),
                    Key::CtrlO => {
                        board.expand = !board.expand;
                        board.rebuild(cx.app());
                    }
                    Key::Up if board.slash.is_some() => board.move_slash(cx.app(), -1),
                    Key::Down if board.slash.is_some() => board.move_slash(cx.app(), 1),
                    Key::Up if board.picker.is_some() => board.move_picker(cx.app(), -1),
                    Key::Down if board.picker.is_some() => board.move_picker(cx.app(), 1),
                    // A question takes the arrow keys while the composer is empty.
                    Key::Up if board.run.question.is_some() => {
                        board.answer_at = board.answer_at.saturating_sub(1);
                        board.refresh_overlay(cx.app());
                    }
                    Key::Down if board.run.question.is_some() => {
                        let count = board
                            .run
                            .question
                            .as_ref()
                            .map_or(1, |question| question.options.len());
                        if board.answer_at + 1 < count {
                            board.answer_at += 1;
                        }
                        board.refresh_overlay(cx.app());
                    }
                    // An approval takes left and right across its two answers.
                    Key::Left if board.run.approval.is_some() => {
                        board.approve_at = 0;
                        board.refresh_overlay(cx.app());
                    }
                    Key::Right if board.run.approval.is_some() => {
                        board.approve_at = 1;
                        board.refresh_overlay(cx.app());
                    }
                    Key::Enter if board.run.approval.is_some() => {
                        if let Some(approval) = board.run.approval.clone() {
                            tell(Command::Approve {
                                request_id: approval.id.clone(),
                                allow: board.approve_at == 0,
                            });
                        }
                    }
                    Key::Enter
                        if board.run.question.is_some() && board.input.text().trim().is_empty() =>
                    {
                        let answer =
                            board.run.question.as_ref().and_then(|question| {
                                question.options.get(board.answer_at).cloned()
                            });
                        if let (Some(question), Some(answer)) = (board.run.question.clone(), answer)
                        {
                            tell(Command::Answer {
                                question_id: question.id,
                                answer: Some(answer),
                            });
                        }
                    }
                    // With nothing open the arrows walk the lines already sent.
                    Key::Up => board.recall(cx.app(), 1),
                    Key::Down => board.recall(cx.app(), -1),
                    // Scrolling, as legacy binds it: one screen at a time, and both
                    // ends of the transcript on the keys that say so.
                    Key::PageUp => {
                        board.follow = false;
                        board.scroll.scroll_by(0.0, -10.0);
                    }
                    Key::PageDown => {
                        board.scroll.scroll_by(0.0, 10.0);
                    }
                    Key::Home => {
                        board.follow = false;
                        board.scroll.scroll_to(0.0, 0.0);
                    }
                    Key::End => {
                        board.follow = true;
                        board.scroll.scroll_to_bottom();
                    }
                    Key::Enter if board.picker.is_some() => {
                        let target = board.chosen().flatten();
                        board.picker = None;
                        board.refresh_overlay(cx.app());
                        tell(Command::Attach { session: target });
                    }
                    Key::Escape if board.picker.is_some() || board.help => {
                        board.picker = None;
                        board.help = false;
                        board.refresh_overlay(cx.app());
                    }
                    // Esc stops a turn only on the second press: legacy arms it
                    // first, so one stray key never kills a run.
                    Key::Escape if board.run.busy => {
                        let command = esc_press(&mut board.armed, Instant::now());
                        if command.is_some() {
                            board.footer_left.set_text(footer_for(&board.run));
                            tell(Command::Stop);
                        } else {
                            board.footer_left.set_text("esc again to stop".to_owned());
                            cx.app().request_redraw();
                        }
                    }
                    other => {
                        if let Some(command) = key_command(&board.run, other) {
                            tell(command);
                        }
                    }
                }
            });
        });
    }

    // The pointer: a click opens the row under it, the way legacy does.
    {
        let board = Rc::clone(&board);
        app.on_mouse(move |cx, event| {
            if !matches!(event.kind, MouseEventKind::Down(MouseButton::Left)) {
                return;
            }
            let Ok(board) = board.try_borrow() else {
                return;
            };
            board.click(cx.app(), f64::from(event.x), f64::from(event.y));
        });
    }

    // A paste: long ones fold to a marker, and the text is kept for the send.
    {
        let board = Rc::clone(&board);
        app.on_paste(move |cx, text| {
            with_board(&board, |mut board| {
                if board.search.is_some() {
                    board.search_input.insert(text);
                } else {
                    match board.fold_paste(text) {
                        Some(marker) => {
                            board.input.insert(marker);
                        }
                        None => {
                            board.input.insert(text);
                        }
                    }
                }
                cx.app().request_redraw();
            });
        });
    }

    // The tick: whatever the host said since the last paint. It also arms the
    // frame loop while a turn is open, because a timer alone does not keep
    // frames coming: an animation does, at the app's frame rate.
    {
        let shared = Rc::clone(&board);
        let shared_session = Rc::clone(&session);
        let tell = Rc::clone(&tell);
        let watching = Rc::new(Cell::new(false));
        app.set_interval(TICK, move |cx| {
            with_board(&shared, |mut board| {
                let app = cx.app();
                board.sync_slash(app);
                board.fit(app);
                board.pulse(app);
                board.ask_search(app);
                board.expire_notices();
                if let Some(query) = board.take_search() {
                    tell(Command::Search(query));
                }
                drain(app, &mut board, &shared_session);
                // A running turn streams, and a stream is only visible if frames
                // keep coming between keystrokes.
                if board.run.busy && !watching.replace(true) {
                    let board = Rc::clone(&shared);
                    let session = Rc::clone(&shared_session);
                    let watching = Rc::clone(&watching);
                    app.animate(move |cx, _since| {
                        with_board(&board, |mut board| {
                            let app = cx.app();
                            board.fit(app);
                            board.pulse(app);
                            drain(app, &mut board, &session);
                            if board.run.busy {
                                return true;
                            }
                            watching.set(false);
                            app.request_redraw();
                            false
                        })
                        .unwrap_or(true)
                    });
                }
            });
        });
    }
}

/// Applies every change the host has sent since the last call, and asks for a
/// frame when at least one landed.
fn drain(app: &App, board: &mut Board, session: &Rc<RefCell<Session>>) {
    let mut painted = false;
    loop {
        let next = session.borrow_mut().poll();
        match next {
            Next::Change(change) => {
                board.apply(app, change);
                painted = true;
            }
            Next::Idle | Next::Closed => break,
        }
    }
    if painted {
        app.request_redraw();
    }
}

/// word back leaves the operator wondering whether it took.
pub(crate) fn copy_selection(board: &mut Board, app: &App, quiet_when_empty: bool) {
    let Some(text) = app.selected_text() else {
        if !quiet_when_empty {
            board.notify(app, "nothing is selected", "", Tone::Warn);
            app.request_redraw();
        }
        return;
    };
    let copied = app.copy_to_clipboard(&text);
    let count = text.chars().count();
    if copied {
        board.notify(app, &format!("copied {count} chars"), "", Tone::Info);
    } else {
        board.notify(
            app,
            "the clipboard did not take it",
            &format!("the selection is {count} chars"),
            Tone::Warn,
        );
    }
    app.request_redraw();
}
