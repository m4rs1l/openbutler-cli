//! The interactive surface: what `openbutler` opens on a terminal.
//!
//! The drawing is opentui's: it keeps a tree, lays it out with flexbox and
//! paints only the cells that changed. Nothing here measures text, wraps a line
//! or moves a column - an earlier version did, and that hand-written layout was
//! the source of every misalignment.
//!
//! The thinking is the session core's. This file has one job: turn a
//! [`Change`] into a widget, and a key or a submitted line into a
//! [`Command`]. It never reads a protocol type, never opens a socket, and never
//! decides what the host meant.
//!
//! [`Board`] is the whole screen minus the wiring, so the tests mount it on a
//! `TestApp` and read the very cells the terminal would receive.

pub mod session;

mod board;

pub use theme::ThemeSaver;

use render::*;

use std::time::Duration;

use opentui::prelude::*;

use session::Tone;

mod input;
mod mount;
mod render;
mod row;
mod theme;

pub use board::Board;
pub use mount::{Options, run, run_with};

/// How often the painted screen looks for new changes. Faster than a blink and
/// slower than a token, with the text itself batched by the session core.
const TICK: Duration = Duration::from_millis(16);

/// How long an armed Esc stays armed: legacy starts a timer on the first press.
const ARM_WINDOW: Duration = Duration::from_secs(5);
/// word back leaves the operator wondering whether it took.
fn copy_selection(board: &mut Board, app: &App, quiet_when_empty: bool) {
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
#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Instant;

    use super::*;
    use crate::input::{Key, esc_press, key_command, read_key, submit_command};
    use crate::theme::{ACCENT, THEMES, palette};
    use opentui::testing::TestApp;
    use session::Found;
    use session::{
        Approval, Change, Command, Entry, Head, Question, RunView, SavedSession, Stream, Tool,
        ToolState,
    };

    fn screen(app: &TestApp) -> String {
        app.text()
    }

    /// The composer's rule: the one row that is nothing but a line. The
    /// hairline is a rule with a label, so it does not count.
    fn frame_position(rows: &[&str]) -> usize {
        rows.iter()
            .rposition(|row| {
                let trimmed = row.trim();
                !trimmed.is_empty() && trimmed.chars().all(|cell| cell == '─')
            })
            .expect("the composer rule is drawn")
    }

    fn turn(index: i64, text: &str) -> Change {
        Change::Append {
            index,
            entry: Entry::User {
                text: text.to_owned(),
            },
        }
    }

    fn approval() -> RunView {
        RunView {
            busy: true,
            queued: 0,
            approval: Some(Approval {
                id: "approval-7".to_owned(),
                tool: "execute_command".to_owned(),
                title: None,
                command: Some("rm -rf build/".to_owned()),
                input: None,
                reason: Some("destructive command".to_owned()),
            }),
            question: None,
            save_error: None,
        }
    }

    /// The surface fills the window and the composer owns the bottom, with one
    /// empty row between it and the conversation.
    #[test]
    fn the_composer_sits_at_the_bottom_of_the_window() {
        let app = TestApp::new(60, 16);
        let _board = Board::build(&app);
        let text = screen(&app);
        let rows: Vec<&str> = text.lines().collect();
        // The screen's own bottom padding does not paint, so the text ends one
        // row short of the window.
        assert!(rows.len() >= 14, "the surface fills the window: {text}");

        let composer = frame_position(&rows);
        assert!(
            composer >= rows.len() / 2,
            "the composer belongs in the bottom half, found at {composer}: {text}"
        );
        assert_eq!(
            rows[composer - 1].trim(),
            "",
            "one row of air above the composer, found {:?}: {text}",
            rows[composer - 1]
        );
        let last = rows
            .iter()
            .rposition(|row| !row.trim().is_empty())
            .expect("something is painted");
        assert!(
            (composer + 1..=composer + 3).contains(&last),
            "the composer and its status row close the screen: {text}"
        );
    }

    /// A notification is a component in the top-right corner: a title, a
    /// description, and a rule over it in the tone's colour. It never takes a
    /// line of the conversation.
    #[test]
    fn a_notice_sits_in_the_top_right_corner() {
        let app = TestApp::new(90, 24);
        let mut board = Board::build(&app);
        board.notify(
            &app,
            "this chat is not being saved",
            "the disk said no",
            Tone::Failure,
        );
        let text = screen(&app);
        let rows: Vec<&str> = text.lines().collect();
        let title = rows
            .iter()
            .position(|row| row.contains("this chat is not being saved"))
            .expect("the notice is on screen");
        assert!(title <= 2, "the notice sits at the top: {title}");
        let column = rows[title].find("this chat").unwrap_or_default();
        assert!(column > 40, "and on the right: column {column}\n{text}");
        assert!(text.contains("the disk said no"), "{text}");
        // The rule over it is the tone's: a failure is red.
        let above = rows[title - 1];
        assert!(
            above.contains('─'),
            "the notice carries a rule over it: {text}"
        );
    }

    /// The host's save failure becomes that notice, once.
    #[test]
    fn a_save_error_becomes_one_notice() {
        let app = TestApp::new(90, 24);
        let mut board = Board::build(&app);
        let run = RunView {
            busy: false,
            save_error: Some("disk full".to_owned()),
            ..RunView::default()
        };
        board.apply(&app, Change::Run(run.clone()));
        board.apply(&app, Change::Run(run));
        let text = screen(&app);
        assert_eq!(
            text.matches("this chat is not being saved").count(),
            1,
            "one failure, one notice: {text}"
        );
    }

    /// The approval panel shows what the tool was asked to do, not only the
    /// command line: a write call's path is the thing being approved.
    #[test]
    fn the_approval_panel_shows_the_tool_input() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        let mut run = approval();
        if let Some(approval) = run.approval.as_mut() {
            approval.command = None;
            approval.input = Some(serde_json::json!({
                "path": "notes/todo.md",
                "content": "short",
            }));
        }
        board.apply(&app, Change::Run(run));
        let text = screen(&app);
        assert!(text.contains("\"path\""), "{text}");
        assert!(text.contains("notes/todo.md"), "{text}");
        assert!(text.contains("\"content\""), "{text}");

        board.expand = true;
        board.refresh_overlay(&app);
        let text = screen(&app);
        assert!(
            text.contains("\"path\""),
            "the input survives the open: {text}"
        );
    }

    /// A pasted log folds to one marker in the composer, and the host still
    /// receives the whole thing.
    #[test]
    fn a_long_paste_folds_and_comes_back_on_send() {
        let app = TestApp::new(80, 20);
        let mut board = Board::build(&app);
        let log = "line\n".repeat(400);
        assert!(
            board.fold_paste("short").is_none(),
            "a short paste stays whole"
        );
        let marker = board.fold_paste(&log).expect("the long paste folds");
        assert!(marker.contains("chars"), "{marker}");
        let line = format!("bak {marker}");
        let expanded = board.expand_pastes(&line);
        assert!(expanded.starts_with("bak line"), "{expanded}");
        assert_eq!(expanded.chars().count(), 4 + log.chars().count());
    }

    /// `/theme` walks dark, light, system and back, and tells the client where
    /// to remember the choice.
    #[test]
    fn theme_cycles_and_is_remembered() {
        let app = TestApp::new(80, 20);
        let mut board = Board::build(&app);
        let seen = Rc::new(RefCell::new(Vec::new()));
        {
            let seen = Rc::clone(&seen);
            board.save_theme = Some(Box::new(move |name| {
                seen.borrow_mut().push(name.to_owned())
            }));
        }
        assert_eq!(board.theme_name.borrow().as_str(), "dark");
        for expected in ["light", "system", "dark"] {
            assert_eq!(board.slash(&app, "/theme"), None, "a view setting");
            assert_eq!(board.theme_name.borrow().as_str(), expected);
        }
        assert_eq!(&*seen.borrow(), &["light", "system", "dark"]);
    }

    /// The rule over the transcript reaches its right edge, whether or not the
    /// host has named a model yet.
    #[test]
    fn the_hairline_spans_the_transcript() {
        let app = TestApp::new(80, 20);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Head(Head {
                id: "ses-1".to_owned(),
                title: "cpu disk ram".to_owned(),
                model: String::new(),
                provider: String::new(),
                reasoning: None,
                context_tokens: None,
                context_window: None,
            }),
        );
        board.apply(&app, turn(0, "hello"));
        let _ = screen(&app);
        board.fit(&app);
        let text = screen(&app);
        let rows: Vec<&str> = text.lines().collect();
        let hairline = rows
            .iter()
            .position(|row| row.trim_start().starts_with("──"))
            .expect("the rule is drawn");
        let rule = rows[hairline].trim();
        let composer = rows[frame_position(&rows)].trim();
        assert_eq!(
            rule.chars().count(),
            composer.chars().count(),
            "the rule spans the transcript: {text}"
        );
    }

    /// Markdown as the host's answers actually use it: headings, a list, a
    /// quote, inline code, a fenced block and a table.
    #[test]
    fn an_answer_renders_markdown_blocks() {
        let app = TestApp::new(90, 30);
        let mut board = Board::build(&app);
        let body = "# Heading\n\n- one\n- two\n\n> quote line\n\nKod: `df -h`\n\n```sh\ndf -h\n```\n\n| disk | usage |\n|---|---|\n| / | 55% |\n";
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Assistant {
                    text: body.to_owned(),
                },
            },
        );
        let text = screen(&app);
        println!("=== markdown ===\n{text}\n=== end ===");
        for needle in ["Heading", "one", "quote line", "df -h", "55%"] {
            assert!(text.contains(needle), "{needle} is rendered: {text}");
        }
        assert!(!text.contains("```"), "the fence is gone: {text}");
    }

    /// The status row carries the host's own numbers: the model, the effort it
    /// runs with, and where the context stands.
    #[test]
    fn the_status_row_names_the_model_and_the_context() {
        let app = TestApp::new(90, 20);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Head(Head {
                id: "ses-1".to_owned(),
                title: "cpu disk ram".to_owned(),
                model: "test-model".to_owned(),
                provider: "mock".to_owned(),
                reasoning: Some("medium".to_owned()),
                context_tokens: Some(12_400),
                context_window: Some(200_000),
            }),
        );
        let text = screen(&app);
        assert!(text.contains("test-model · medium"), "{text}");
        assert!(text.contains("%6 (12.4k)"), "{text}");
    }

    /// The greeting sits at the top and is centred across, well clear of the
    /// composer.
    #[test]
    fn the_greeting_sits_at_the_top_centred_across() {
        let app = TestApp::new(60, 20);
        let _board = Board::build(&app);
        let text = screen(&app);
        let rows: Vec<&str> = text.lines().collect();
        let greeting = format!("OpenButler {}", env!("CARGO_PKG_VERSION"));
        let index = rows
            .iter()
            .position(|row| row.contains(greeting.as_str()))
            .expect("the greeting is on screen");
        assert!(
            index <= 3,
            "the greeting belongs at the top, found at {index}: {text}"
        );

        let row = rows[index];
        let lead = row.chars().take_while(|cell| *cell == ' ').count();
        let visible = row.trim_end().chars().count();
        let length = visible - lead;
        let expected = (60 - length) / 2;
        assert!(
            lead.abs_diff(expected) <= 2,
            "the greeting is centred across, lead {lead} vs expected {expected}: {text}"
        );

        let composer = frame_position(&rows);
        assert!(
            composer - index >= 6,
            "the greeting keeps its distance from the composer: {text}"
        );
    }

    /// The theme is part of the design: nothing fills a background and the
    /// composer has no blue focus ring. Pinned at the source because colour
    /// does not survive a text snapshot.
    #[test]
    fn the_theme_fills_nothing_and_has_no_blue_focus() {
        // Every palette carries the same rules: the surface decides them, not
        // the palette.
        for name in THEMES {
            let theme = palette(name);
            assert_eq!(theme.input_bg, Color::TRANSPARENT, "{name}");
            assert_eq!(theme.input_focused_bg, Color::TRANSPARENT, "{name}");
            assert_eq!(theme.focus, Color::DEFAULT_FOREGROUND, "{name}");
            assert_eq!(theme.cursor, Color::DEFAULT_FOREGROUND, "{name}");
            assert_eq!(theme.accent, ACCENT, "{name}");
        }
        let theme = palette("dark");
        assert_eq!(theme.input_bg, Color::TRANSPARENT);
        assert_eq!(theme.input_focused_bg, Color::TRANSPARENT);
        assert_eq!(theme.focus, Color::DEFAULT_FOREGROUND);
        assert_eq!(theme.cursor, Color::DEFAULT_FOREGROUND);
    }

    /// The greeting welcomes; the first turn is what it welcomes you to, and it
    /// leaves the moment there is one.
    #[test]
    fn the_first_turn_takes_the_greeting_away() {
        let app = TestApp::new(60, 16);
        let mut board = Board::build(&app);
        let greeting = format!("OpenButler {}", env!("CARGO_PKG_VERSION"));
        assert!(
            screen(&app).contains(greeting.as_str()),
            "the greeting is there at the start: {}",
            screen(&app)
        );

        board.apply(&app, turn(0, "cpu disk ram"));
        let after = screen(&app);
        assert!(
            !after.contains("Type a message or /help"),
            "the empty state must leave on the first turn: {after}"
        );
        assert!(after.contains("› cpu disk ram"), "{after}");
    }

    /// A long conversation keeps the newest turn in view.
    #[test]
    fn a_long_conversation_keeps_the_newest_turn_in_view() {
        let app = TestApp::new(60, 16);
        let mut board = Board::build(&app);
        // Twenty turns against a twelve-row transcript area: the front has to
        // go, and the back has to stay.
        for index in 0..20 {
            board.apply(&app, turn(index, &format!("turn {index}")));
        }
        let text = screen(&app);
        assert!(
            text.contains("turn 19"),
            "the newest turn is visible: {text}"
        );
        assert!(!text.contains("turn 0"), "the oldest scrolled off: {text}");
    }

    /// Streaming text grows the row the host named. Without it the answer
    /// arrives all at once at the end, which is not what a reader calls live.
    #[test]
    fn a_text_delta_grows_the_answer_row() {
        let app = TestApp::new(60, 16);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 4,
                entry: Entry::Assistant {
                    text: "checking".to_owned(),
                },
            },
        );
        board.apply(
            &app,
            Change::AppendText {
                index: 4,
                delta: " the disks".to_owned(),
                stream: Stream::Text,
            },
        );
        let text = screen(&app);
        assert!(text.contains("checking the disks"), "{text}");
    }

    /// An approval is a box with the command, the reason and the two answers.
    #[test]
    fn an_approval_shows_the_command_and_the_keys() {
        let app = TestApp::new(70, 18);
        let mut board = Board::build(&app);
        board.apply(&app, Change::Run(approval()));
        let text = screen(&app);
        assert!(text.contains("$ rm -rf build/"), "{text}");
        assert!(text.contains("destructive command"), "{text}");
        assert!(text.contains("1. allow"), "{text}");
        assert!(text.contains("2. deny"), "{text}");
    }

    /// Without an approval the box is not on screen at all.
    #[test]
    fn an_idle_run_has_no_box() {
        let app = TestApp::new(70, 18);
        let mut board = Board::build(&app);
        board.apply(&app, Change::Run(approval()));
        board.apply(&app, Change::Run(RunView::default()));
        let text = screen(&app);
        assert!(!text.contains("1. allow"), "{text}");
    }

    /// A question lists its options in order, and the composer is still there
    /// to take a free answer.
    #[test]
    fn a_question_lists_its_options() {
        let app = TestApp::new(70, 18);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Run(RunView {
                busy: true,
                queued: 0,
                approval: None,
                question: Some(Question {
                    id: "q-1".to_owned(),
                    text: "Which version?".to_owned(),
                    options: vec!["0.0.8".to_owned(), "0.1.0".to_owned()],
                }),
                save_error: None,
            }),
        );
        let text = screen(&app);
        assert!(text.contains("Which version?"), "{text}");
        assert!(text.contains("1. 0.0.8"), "{text}");
        assert!(text.contains("2. 0.1.0"), "{text}");
        assert!(text.contains("Type a message"), "{text}");
    }

    /// A refusal or a lost connection is a notice in the corner, not a silent
    /// screen and not a turn in the conversation.
    #[test]
    fn a_problem_is_a_notice() {
        let app = TestApp::new(70, 18);
        let mut board = Board::build(&app);
        board.apply(&app, Change::Problem("the host is not running".to_owned()));
        let text = screen(&app);
        let rows: Vec<&str> = text.lines().collect();
        let line = rows
            .iter()
            .position(|row| row.contains("the host is not running"))
            .expect("the notice is on screen");
        let column = rows[line].find("the host").unwrap_or_default();
        assert!(column >= 20, "the notice sits in the corner: {text}");
        assert!(line <= 3, "and at the top: {text}");
    }

    /// A tool row carries the call, its duration and its output on the gutter.
    #[test]
    fn a_tool_row_carries_its_name_and_its_output() {
        let app = TestApp::new(70, 18);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Tool(Tool {
                    name: "execute_command".to_owned(),
                    title: None,
                    command: Some("uname -srm".to_owned()),
                    output: "Linux 6.8.0 aarch64".to_owned(),
                    state: ToolState::Done,
                    duration_ms: Some(400),
                }),
            },
        );
        let text = screen(&app);
        assert!(text.contains("● uname -srm"), "{text}");
        assert!(text.contains("0.4s"), "{text}");
        assert!(text.contains("└  Linux 6.8.0 aarch64"), "{text}");
    }

    /// The hint says what the surface is doing, so the operator never has to
    /// guess whether the host is working - and says nothing when it is not,
    /// because a word that only means "nothing" is noise.
    #[test]
    fn the_hint_says_what_the_surface_is_doing() {
        let app = TestApp::new(70, 18);
        let mut board = Board::build(&app);
        assert!(
            !screen(&app).contains("ready"),
            "an idle surface says nothing: {}",
            screen(&app)
        );

        board.apply(
            &app,
            Change::Run(RunView {
                busy: true,
                ..RunView::default()
            }),
        );
        assert!(
            screen(&app).contains("working (esc to stop)"),
            "{}",
            screen(&app)
        );
    }

    /// The number key answers with the id the host wrote, not one of our own:
    /// the host keys its pending approvals by that id.
    #[test]
    fn an_approval_key_answers_with_the_hosts_id() {
        let run = approval();
        assert_eq!(
            key_command(&run, Key::Digit(1)),
            Some(Command::Approve {
                request_id: "approval-7".to_owned(),
                allow: true
            })
        );
        assert_eq!(
            key_command(&run, Key::Digit(2)),
            Some(Command::Approve {
                request_id: "approval-7".to_owned(),
                allow: false
            })
        );
    }

    /// A digit with nothing pending is not a decision, and must not be sent as
    /// an empty one.
    #[test]
    fn a_digit_without_an_approval_does_nothing() {
        assert_eq!(key_command(&RunView::default(), Key::Digit(1)), None);
    }

    /// Escape arms the stop first and fires it on the second press, and does
    /// nothing when the host is idle.
    #[test]
    fn escape_arms_before_it_stops() {
        let start = Instant::now();
        let mut armed = None;
        assert_eq!(
            esc_press(&mut armed, start),
            None,
            "the first press only arms"
        );
        assert!(armed.is_some());
        assert_eq!(
            esc_press(&mut armed, start + Duration::from_millis(300)),
            Some(Command::Stop)
        );
        assert!(armed.is_none(), "the second press disarms");
        // A press after the window starts over instead of stopping.
        let late = start + ARM_WINDOW + Duration::from_secs(1);
        assert_eq!(esc_press(&mut armed, late), None, "a stale arm never stops");
    }

    /// A submitted line is a message, or the answer when the host is asking.
    /// An empty line is neither.
    #[test]
    fn a_submitted_line_is_a_message_or_an_answer() {
        let idle = RunView::default();
        assert_eq!(
            submit_command(&idle, "  disk free  "),
            Some(Command::Send("disk free".to_owned()))
        );
        assert_eq!(submit_command(&idle, "   "), None);

        let asking = RunView {
            question: Some(Question {
                id: "q-1".to_owned(),
                text: "Which version?".to_owned(),
                options: Vec::new(),
            }),
            ..RunView::default()
        };
        assert_eq!(
            submit_command(&asking, "0.0.8"),
            Some(Command::Answer {
                question_id: "q-1".to_owned(),
                answer: Some("0.0.8".to_owned())
            })
        );
    }

    /// The physical keys the surface listens for are the ones it names.
    #[test]
    fn read_key_names_the_keys_it_listens_for() {
        let key = |name: &str| KeyEvent::from_shortcut(name).expect("a known shortcut");
        assert_eq!(read_key(&key("ctrl+c")), Key::CtrlC);
        assert_eq!(read_key(&key("esc")), Key::Escape);
        assert_eq!(read_key(&key("ctrl+shift+c")), Key::Copy);
        assert_eq!(read_key(&key("1")), Key::Digit(1));
        assert_eq!(read_key(&key("2")), Key::Digit(2));
        assert_eq!(read_key(&key("a")), Key::Other);
    }

    /// A background on a view over text: does it hide the glyphs under it?
    #[test]
    fn a_covered_cell_is_blank() {
        let app = TestApp::new(20, 4);
        let text = Text::new(&app, "hello world")
            .absolute()
            .position(Edge::Top, 0)
            .position(Edge::Left, 0);
        app.root().add(&text);
        let cover = View::new(&app)
            .absolute()
            .position(Edge::Top, 0)
            .position(Edge::Left, 0)
            .width(10)
            .height(1)
            .bg(Color::hex(0x1e1e1e));
        app.root().add(&cover);
        let screen = app.text();
        println!("=== cover ===\n{screen}");
        assert!(
            !screen.contains("hello"),
            "a filled view must hide the text under it: {screen}"
        );
    }

    /// One user turn on its own: the first row of a conversation must draw.
    #[test]
    fn a_lone_user_turn_draws() {
        let app = TestApp::new(60, 16);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Head(Head {
                id: "ses-1".to_owned(),
                title: "cpu disk ram".to_owned(),
                model: "test-model".to_owned(),
                provider: "mock".to_owned(),
                reasoning: Some("medium".to_owned()),
                context_tokens: Some(12_400),
                context_window: Some(200_000),
            }),
        );
        board.apply(&app, turn(0, "cpu disk ram stats now"));
        let text = screen(&app);
        println!("=== lone ===\n{text}");
        assert!(text.contains("cpu disk ram stats now"), "{text}");
    }

    /// A short conversation sits on the composer, the way legacy's transcript
    /// does, instead of hanging from the top of an empty screen.
    #[test]
    fn a_short_conversation_sits_on_the_composer() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(&app, turn(0, "cpu disk ram"));
        let _ = screen(&app);
        board.fit(&app);
        let text = screen(&app);
        let rows: Vec<&str> = text.lines().collect();
        let user = rows
            .iter()
            .position(|row| row.contains("cpu disk ram"))
            .expect("the turn is on screen");
        let composer = frame_position(&rows);
        assert_eq!(
            composer - user,
            2,
            "the turn sits right above the composer: {text}"
        );
    }

    /// A thought is one header line: the chain of thought behind it is not
    /// dumped into the transcript the way a log would.
    #[test]
    fn a_thought_is_one_header_and_no_body() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 0,
                entry: Entry::Reasoning {
                    text: "secret chain of thought".to_owned(),
                    duration_ms: Some(1170),
                },
            },
        );
        let text = screen(&app);
        assert!(text.contains("Thought for 1.2s"), "{text}");
        assert!(
            !text.contains("secret chain"),
            "the body stays folded: {text}"
        );
    }

    /// An answer is rendered as markdown, not printed with its asterisks.
    #[test]
    fn an_answer_is_markdown() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 0,
                entry: Entry::Assistant {
                    text: "Specs **4 vCPU**.\n\n- RAM 8 GiB".to_owned(),
                },
            },
        );
        let text = screen(&app);
        assert!(text.contains("Specs 4 vCPU."), "{text}");
        assert!(text.contains("RAM 8 GiB"), "{text}");
        assert!(!text.contains("**"), "the markdown is rendered: {text}");
    }

    /// Up and down walk the lines already sent, and the draft comes back at the
    /// end, the way a shell recalls history.
    #[test]
    fn the_history_recalls_what_was_sent() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.remember("first");
        board.remember("second");
        board.input().set_text("half-written");

        board.recall(&app, 1);
        assert_eq!(board.input().text(), "second");
        board.recall(&app, 1);
        assert_eq!(board.input().text(), "first");
        board.recall(&app, -1);
        assert_eq!(board.input().text(), "second");
        board.recall(&app, -1);
        assert_eq!(board.input().text(), "half-written");
    }

    /// A turn written while the model is busy says so above the composer.
    #[test]
    fn a_queued_turn_is_on_screen() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Run(RunView {
                busy: true,
                queued: 2,
                ..RunView::default()
            }),
        );
        let text = screen(&app);
        assert!(text.contains("2 queued"), "{text}");
        assert!(text.contains("sends on the next gap"), "{text}");
    }

    /// Ctrl+O opens a tool's whole output and folds it back: the transcript
    /// carries one preview line until it is asked for more.
    #[test]
    fn ctrl_o_opens_a_tool_output() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 0,
                entry: Entry::Tool(Tool {
                    name: "execute_command".to_owned(),
                    title: None,
                    command: Some("df -h".to_owned()),
                    output: "line one\nline two".to_owned(),
                    state: ToolState::Done,
                    duration_ms: Some(10),
                }),
            },
        );
        let folded = screen(&app);
        assert!(!folded.contains("line two"), "folded: {folded}");

        board.expand = true;
        board.rebuild(&app);
        let open = screen(&app);
        assert!(open.contains("line two"), "opened: {open}");
    }

    /// `/search` opens the modal, empties the composer into it, and the host's
    /// answer lands in the modal - a query is not a turn.
    #[test]
    fn the_search_modal_shows_the_hosts_answer() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.input().set_text("quantum computing");
        assert_eq!(board.slash(&app, "/search"), None);
        assert!(board.search.is_some(), "the modal opens");
        assert_eq!(board.input().text(), "", "the composer is handed over");

        board.apply(
            &app,
            Change::Search(Found {
                lines: vec![
                    "Search \"quantum computing\" · 3 matches · relaxed · 2 ms".to_owned(),
                    "ses-1 entry 12 quantum computing".to_owned(),
                    "searched quantum, computing".to_owned(),
                ],
                total: 3,
            }),
        );
        let text = screen(&app);
        assert!(text.contains("ses-1 entry 12 quantum computing"), "{text}");
        assert!(text.contains("search"), "the title is on screen: {text}");
        // The host words a whole screen for its own pager. A modal has its own
        // title and its own count, so those two lines are not shown twice.
        assert!(
            !text.contains("relaxed · 2 ms"),
            "the host header is dropped: {text}"
        );
        assert!(
            !text.contains("searched quantum"),
            "the host footer is dropped: {text}"
        );
        assert!(text.contains("3 matches"), "the count is ours: {text}");
    }

    /// One keystroke burst makes one query: the modal waits for a quiet period
    /// before it asks again.
    #[test]
    fn the_search_waits_for_a_quiet_period() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.open_search(&app);
        board.search_input.set_value("disk");

        board.ask_search(&app);
        assert_eq!(board.take_search(), None, "the edit only starts the clock");
        board.ask_search(&app);
        assert_eq!(board.take_search(), None, "still inside the quiet period");
    }

    /// Esc closes the modal and gives the composer back.
    #[test]
    fn escape_closes_the_search_modal() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.open_search(&app);
        board.close_search();
        assert!(board.search.is_none());
        assert!(
            !screen(&app).contains("type to search"),
            "the modal is gone"
        );
    }

    /// The screen as the terminal receives it, for judging the look.
    #[test]
    fn a_preview_of_the_surface() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        println!("\n=== splash (80x24) ===");
        for (index, row) in screen(&app).lines().enumerate() {
            println!("{index:>2}|{row}");
        }
        board.apply(
            &app,
            Change::Head(Head {
                id: "ses-TEST12345".to_owned(),
                title: "cpu disk ram".to_owned(),
                model: "test-model".to_owned(),
                provider: "mock".to_owned(),
                reasoning: Some("medium".to_owned()),
                context_tokens: Some(12_400),
                context_window: Some(200_000),
            }),
        );
        board.apply(
            &app,
            Change::Append {
                index: 0,
                entry: Entry::User {
                    text: "cpu disk ram stats now".to_owned(),
                },
            },
        );
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Tool(Tool {
                    name: "execute_command".to_owned(),
                    title: None,
                    command: Some("uname -srm && uptime".to_owned()),
                    output: "Linux 6.8.0-generic aarch64".to_owned(),
                    state: ToolState::Done,
                    duration_ms: Some(412),
                }),
            },
        );
        board.apply(
            &app,
            Change::Append {
                index: 2,
                entry: Entry::Reasoning {
                    text: "The user asks about the machine.".to_owned(),
                    duration_ms: Some(1170),
                },
            },
        );
        board.apply(
            &app,
            Change::Append {
                index: 3,
                entry: Entry::Assistant {
                    text: "The build agent has **4 vCPU** and 8 GiB RAM.\n\n- Disk usage at 55%\n\nChecked with `uptime`.".to_owned(),
                },
            },
        );
        board.fit(&app);
        let _ = screen(&app);
        board.fit(&app);
        println!("\n=== conversation (80x24) ===");
        for (index, row) in screen(&app).lines().enumerate() {
            println!("{index:>2}|{row}");
        }
        board.input().set_text("/");
        board.sync_slash(&app);
        println!("\n=== slash menu (80x24) ===");
        for (index, row) in screen(&app).lines().enumerate() {
            println!("{index:>2}|{row}");
        }
        board.input().set_text("");
        board.sync_slash(&app);
        board.apply(&app, Change::Run(approval()));
        println!("\n=== approval (80x24) ===");
        for (index, row) in screen(&app).lines().enumerate() {
            println!("{index:>2}|{row}");
        }
        // A popup over a live conversation: the chat stays behind it. The
        // tool call is cleared first because a pending call owns the screen.
        board.apply(&app, Change::Run(RunView::default()));
        board.apply(
            &app,
            Change::Sessions(vec![
                SavedSession {
                    id: "ses-1".to_owned(),
                    title: "quantum computing subtitles".to_owned(),
                    model: "test-model".to_owned(),
                    preview: "found 3 matches".to_owned(),
                    updated_at: "2026-11-30T07:00:00.000Z".to_owned(),
                    running: false,
                },
                SavedSession {
                    id: "ses-2".to_owned(),
                    title: "cpu disk ram".to_owned(),
                    model: "test-model".to_owned(),
                    preview: String::new(),
                    updated_at: "2026-11-29T20:00:00.000Z".to_owned(),
                    running: true,
                },
            ]),
        );
        board.toggle_picker(&app);
        println!("\n=== chats (80x20) ===");
        for (index, row) in screen(&app).lines().enumerate() {
            println!("{index:>2}|{row}");
        }
    }

    fn chats() -> Vec<SavedSession> {
        vec![
            SavedSession {
                id: "ses-1".to_owned(),
                title: "quantum computing subtitles".to_owned(),
                model: "test-model".to_owned(),
                preview: "found 3 matches".to_owned(),
                updated_at: "2026-11-30T07:00:00.000Z".to_owned(),
                running: false,
            },
            SavedSession {
                id: "ses-2".to_owned(),
                title: "cpu disk ram".to_owned(),
                model: "test-model".to_owned(),
                preview: String::new(),
                updated_at: "2026-11-29T20:00:00.000Z".to_owned(),
                running: true,
            },
        ]
    }

    /// The picker lists what the host already holds, with the selection marked.
    #[test]
    fn the_picker_lists_the_saved_chats() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        board.apply(&app, Change::Sessions(chats()));
        assert!(
            !screen(&app).contains("quantum computing subtitles"),
            "the list waits for the key: {}",
            screen(&app)
        );

        board.toggle_picker(&app);
        let text = screen(&app);
        assert!(text.contains("quantum computing subtitles"), "{text}");
        assert!(text.contains("cpu disk ram"), "{text}");
        assert!(text.contains("running"), "a live chat is marked: {text}");
        assert!(
            text.contains("› New chat"),
            "the list opens on a fresh chat, marked: {text}"
        );

        board.move_picker(&app, 1);
        let marked = screen(&app);
        assert!(
            marked.contains("› quantum computing subtitles"),
            "the selection moves to the first chat: {marked}"
        );
    }

    /// The cursor wraps at both ends, so a held key never walks off the list.
    #[test]
    fn the_picker_wraps_at_both_ends() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        board.apply(&app, Change::Sessions(chats()));
        board.toggle_picker(&app);
        assert_eq!(board.chosen(), Some(None), "the list opens on a new chat");

        board.move_picker(&app, -1);
        assert_eq!(board.chosen(), Some(Some("ses-2".to_owned())));
        board.move_picker(&app, 1);
        assert_eq!(board.chosen(), Some(None));
        board.move_picker(&app, 1);
        assert_eq!(board.chosen(), Some(Some("ses-1".to_owned())));
    }

    /// A line starting with a slash is for this client: `/help` opens the key
    /// list, `/new` asks the host for a fresh chat, and anything else is said
    /// out loud instead of being sent as a message.
    #[test]
    fn a_slash_line_is_a_command_not_a_message() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);

        assert_eq!(board.slash(&app, "/help"), None);
        assert!(board.help, "/help opens the list");
        assert!(
            screen(&app).contains("Ctrl+K"),
            "the list names the keys: {}",
            screen(&app)
        );

        assert_eq!(board.slash(&app, "/help"), None);
        assert!(!board.help, "/help closes it again");

        assert_eq!(
            board.slash(&app, "/new"),
            Some(Command::Attach { session: None })
        );

        assert_eq!(board.slash(&app, "/nope"), None);
        assert!(
            screen(&app).contains("/nope is not a command"),
            "an unknown command is named, not sent: {}",
            screen(&app)
        );
    }

    /// A line that does not start with a slash is not a command.
    #[test]
    fn a_plain_line_is_not_a_command() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        assert_eq!(board.slash(&app, "cpu disk ram"), None);
        assert!(!board.help);
    }

    /// Typing a slash opens the menu above the composer, filtered as the word
    /// grows, and the transcript stays where it is.
    #[test]
    fn typing_a_slash_opens_the_menu_above_the_composer() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        board.apply(&app, turn(0, "cpu disk ram"));

        board.input().set_text("/");
        board.sync_slash(&app);
        let text = screen(&app);
        assert!(text.contains("/help"), "{text}");
        assert!(text.contains("/new"), "{text}");
        assert!(
            text.contains("/exit"),
            "closing the chat is a command: {text}"
        );
        assert!(text.contains("keys and commands"), "{text}");
        assert!(text.contains("› cpu disk ram"), "the chat stays: {text}");

        // The menu is not somewhere on the page: it sits above the composer,
        // where the person typing is looking.
        let rows: Vec<&str> = text.lines().collect();
        let menu = rows
            .iter()
            .position(|row| row.contains("/help"))
            .expect("the menu is on screen");
        let composer = frame_position(&rows);
        assert!(
            menu < composer && composer - menu <= 12,
            "the menu belongs just above the composer: menu {menu}, composer {composer}\n{text}"
        );

        board.input().set_text("/n");
        board.sync_slash(&app);
        let filtered = screen(&app);
        assert!(filtered.contains("/new"), "{filtered}");
        assert!(
            !filtered.contains("/help"),
            "the filter narrows: {filtered}"
        );

        board.input().set_text("/nope");
        board.sync_slash(&app);
        assert!(!screen(&app).contains("/new"), "no match, no menu");
    }

    /// The cursor wraps, and the chosen command is the one Enter runs.
    #[test]
    fn the_slash_menu_wraps_and_reports_its_choice() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        board.input().set_text("/");
        board.sync_slash(&app);
        assert_eq!(board.slash_choice(), Some("/help"));

        board.move_slash(&app, -1);
        assert_eq!(board.slash_choice(), Some("/search"));
        board.move_slash(&app, 1);
        assert_eq!(board.slash_choice(), Some("/help"));
    }

    /// A popup is a flat panel, as legacy draws it: the chat behind it, the list
    /// on the panel, no border. A boxed popup is what made the old one read as
    /// a page instead of a popup.
    #[test]
    fn the_popup_is_a_flat_panel_with_no_border() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        board.apply(&app, turn(0, "cpu disk ram stats"));
        board.apply(&app, Change::Sessions(chats()));
        board.toggle_picker(&app);

        let text = screen(&app);
        assert!(
            text.contains("cpu disk ram stats"),
            "the chat stays behind it: {text}"
        );
        assert!(!text.contains('┌'), "the popup has no frame: {text}");
        assert!(!text.contains('│'), "the popup has no frame: {text}");
        let rows: Vec<&str> = text.lines().collect();
        let title = rows
            .iter()
            .position(|row| row.contains("chats ·"))
            .expect("the title is on screen");
        let first = rows
            .iter()
            .position(|row| row.contains("New chat"))
            .expect("the list is on screen");
        assert!(
            first - title == 2,
            "the title, one blank row, then the list: {text}"
        );
    }

    /// A pending tool call owns the screen until it is answered: no popup opens
    /// over it, because the popup would cover the one thing that needs a key.
    #[test]
    fn a_pending_tool_call_keeps_the_picker_shut() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        board.apply(&app, Change::Run(approval()));
        board.apply(&app, Change::Sessions(chats()));
        board.toggle_picker(&app);

        let text = screen(&app);
        assert!(board.picker.is_none(), "the picker does not open");
        assert!(
            !text.contains("quantum computing subtitles"),
            "the list is not drawn: {text}"
        );
        assert!(
            text.contains("! approval required"),
            "the tool call stays: {text}"
        );
    }

    /// `/thinking` is a view setting, not a request: the reasoning is already
    /// on the screen as a header, and this decides whether its body shows.
    #[test]
    fn thinking_toggles_the_reasoning_body() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Reasoning {
                    text: "the plan is seven steps".to_owned(),
                    duration_ms: Some(1200),
                },
            },
        );
        let text = screen(&app);
        assert!(text.contains("Thought for 1.2s"), "{text}");
        assert!(
            !text.contains("seven steps"),
            "the body starts folded: {text}"
        );

        assert_eq!(board.slash(&app, "/thinking"), None);
        let text = screen(&app);
        assert!(
            text.contains("seven steps"),
            "/thinking opens the body: {text}"
        );

        assert_eq!(board.slash(&app, "/thinking"), None);
        let text = screen(&app);
        assert!(
            !text.contains("seven steps"),
            "/thinking folds it again: {text}"
        );
    }

    /// One Esc never stops a turn: the key handler arms it first. A second
    /// path here is what made a single press kill the run.
    #[test]
    fn one_escape_does_not_stop_the_turn() {
        let busy = RunView {
            busy: true,
            ..RunView::default()
        };
        assert_eq!(key_command(&busy, Key::Escape), None);
        let now = Instant::now();
        let mut armed = None;
        assert_eq!(
            esc_press(&mut armed, now),
            None,
            "the first press only arms"
        );
        assert_eq!(
            esc_press(&mut armed, now + Duration::from_millis(200)),
            Some(Command::Stop)
        );
    }

    /// A click opens the row under it: legacy's gesture for a thought or a
    /// tool call, and the one the pointer reaches for first.
    #[test]
    fn a_click_opens_the_row_under_it() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Reasoning {
                    text: "the plan is seven steps".to_owned(),
                    duration_ms: Some(1200),
                },
            },
        );
        let text = screen(&app);
        assert!(text.contains("Thought for 1.2s"), "{text}");
        assert!(
            !text.contains("seven steps"),
            "folded to begin with: {text}"
        );

        let (x, y) = {
            let row = board.rows.get(&1).expect("the row is placed");
            let rect = row.view.rect();
            (rect.screen_x + 1.0, rect.screen_y + 0.5)
        };
        assert!(board.click(&app, x, y), "the click lands on the row");
        let text = screen(&app);
        assert!(
            text.contains("seven steps"),
            "the click opens the body: {text}"
        );
    }

    /// The queue card names what is waiting, not just how many: a count alone
    /// tells the operator nothing about what they already said.
    #[test]
    fn the_queue_card_names_what_is_waiting() {
        let app = TestApp::new(80, 20);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Run(RunView {
                busy: true,
                queued: 1,
                ..RunView::default()
            }),
        );
        board.note_queued("check the disk next");
        board.refresh_overlay(&app);
        let text = screen(&app);
        assert!(text.contains("check the disk next"), "{text}");
        assert!(text.contains("1 queued"), "{text}");

        // The turn left the queue: its preview goes with it.
        board.apply(
            &app,
            Change::Run(RunView {
                busy: true,
                queued: 0,
                ..RunView::default()
            }),
        );
        let text = screen(&app);
        assert!(!text.contains("check the disk next"), "{text}");
    }

    /// The welcome is not a header: it stays until the first turn, and binding
    /// to the host is not a turn. An empty reset used to wipe it before the
    /// operator had typed a word.
    #[test]
    fn the_welcome_stays_until_the_first_turn() {
        let app = TestApp::new(80, 20);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Head(Head {
                id: "ses-1".to_owned(),
                title: "New session".to_owned(),
                model: "test-model".to_owned(),
                provider: "mock".to_owned(),
                reasoning: Some("medium".to_owned()),
                context_tokens: Some(12_400),
                context_window: Some(200_000),
            }),
        );
        board.apply(&app, Change::Reset(Vec::new()));
        board.apply(&app, Change::Run(RunView::default()));
        let text = screen(&app);
        assert!(
            text.contains("OpenButler"),
            "the welcome survives the handshake: {text}"
        );

        board.apply(
            &app,
            Change::Append {
                index: 0,
                entry: Entry::User {
                    text: "hello".to_owned(),
                },
            },
        );
        let text = screen(&app);
        assert!(
            !text.contains("OpenButler 0."),
            "the first turn takes it away: {text}"
        );
    }

    /// `Ctrl+O` and `/thinking` redraw from the entry, so it has to hold what
    /// streamed in: a rebuild kept only the first fragment.
    #[test]
    fn a_rebuild_keeps_the_streamed_text() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Assistant {
                    text: "Hello".to_owned(),
                },
            },
        );
        for delta in [" world", ", how are you", "?"] {
            board.apply(
                &app,
                Change::AppendText {
                    index: 1,
                    delta: delta.to_owned(),
                    stream: Stream::Text,
                },
            );
        }
        board.expand = !board.expand;
        board.rebuild(&app);
        let text = screen(&app);
        assert!(
            text.contains("Hello world, how are you?"),
            "the rebuild keeps what streamed in: {text}"
        );
    }

    /// An answer that arrives token by token must keep growing on screen: the
    /// host sends every delta, so the row has to show the newest one without
    /// waiting for another turn to force a relayout.
    #[test]
    fn a_streamed_answer_follows_its_tail() {
        let app = TestApp::new(60, 12);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 0,
                entry: Entry::User {
                    text: "say a lot".to_owned(),
                },
            },
        );
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Assistant {
                    text: String::new(),
                },
            },
        );
        // Twenty lines of answer, one word at a time, exactly as the host
        // streams them.
        for line in 0..20 {
            for word in ["line", " ", &line.to_string(), "\n"] {
                board.apply(
                    &app,
                    Change::AppendText {
                        index: 1,
                        delta: word.to_owned(),
                        stream: Stream::Text,
                    },
                );
                // A frame is painted after every batch, as the real loop does:
                // the view must already have followed the text by then.
                app.render();
            }
        }
        let text = screen(&app);
        assert!(
            text.contains("line 19"),
            "the newest streamed line is on screen without another turn: {text}"
        );
    }

    #[test]
    fn a_streamed_answer_grows_on_screen() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Assistant {
                    text: String::new(),
                },
            },
        );
        let words = [
            "First",
            " sentence",
            " ends",
            " here.",
            " Second",
            " sentence",
            " follows",
            ".",
        ];
        for word in words {
            board.apply(
                &app,
                Change::AppendText {
                    index: 1,
                    delta: word.to_owned(),
                    stream: Stream::Text,
                },
            );
            let text = screen(&app);
            assert!(
                text.contains(word.trim()),
                "the delta {word:?} is on screen right after it arrives: {text}"
            );
        }
        let text = screen(&app);
        assert!(
            text.contains("follows."),
            "the finished answer is whole: {text}"
        );
    }
}
