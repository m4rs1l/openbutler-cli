//! Key decoding and the pure command decisions: what a key or a
//! submitted line means, and how a tool's input preview renders.

use std::time::Instant;

use opentui::prelude::*;

use crate::ARM_WINDOW;
use crate::session::{Command, RunView};

/// A key, reduced to the decisions the surface makes about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Key {
    CtrlC,
    CtrlK,
    CtrlO,
    Enter,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    Copy,
    PageDown,
    Home,
    End,
    Escape,
    Digit(u8),
    Other,
}

pub(crate) fn read_key(key: &KeyEvent) -> Key {
    // The names are opentui's: modifiers join with `+`, and Escape is `esc`.
    // `ctrl-c` and `escape` parse as nothing at all, which is how a key handler
    // ends up installed and never firing.
    if key.matches("ctrl+c") {
        Key::CtrlC
    } else if key.matches("ctrl+shift+c") {
        Key::Copy
    } else if key.matches("ctrl+k") {
        Key::CtrlK
    } else if key.matches("ctrl+o") {
        Key::CtrlO
    } else if key.matches("enter") {
        Key::Enter
    } else if key.matches("up") {
        Key::Up
    } else if key.matches("down") {
        Key::Down
    } else if key.matches("left") {
        Key::Left
    } else if key.matches("right") {
        Key::Right
    } else if key.matches("esc") {
        Key::Escape
    } else if key.matches("pageup") {
        Key::PageUp
    } else if key.matches("pagedown") {
        Key::PageDown
    } else if key.matches("home") {
        Key::Home
    } else if key.matches("end") {
        Key::End
    } else if key.matches("1") {
        Key::Digit(1)
    } else if key.matches("2") {
        Key::Digit(2)
    } else {
        Key::Other
    }
}

/// What a key asks the host to do. Quitting is not here: it needs the screen,
/// not the session.
/// How many entries and how many characters one approval preview shows.
pub(crate) const INPUT_ITEMS: usize = 6;
pub(crate) const INPUT_ITEMS_OPEN: usize = 40;
pub(crate) const INPUT_STRING: usize = 160;
pub(crate) const INPUT_STRING_OPEN: usize = 1_200;

/// A tool's input as one line, or as the tree it is when opened: legacy's own
/// `formatApprovalInput`, with the same fold points.
pub(crate) fn input_preview(value: &serde_json::Value, expanded: bool) -> String {
    render_input(value, 0, expanded)
}

pub(crate) fn render_input(value: &serde_json::Value, depth: usize, expanded: bool) -> String {
    let max_items = if expanded {
        INPUT_ITEMS_OPEN
    } else {
        INPUT_ITEMS
    };
    let max_string = if expanded {
        INPUT_STRING_OPEN
    } else {
        INPUT_STRING
    };
    match value {
        serde_json::Value::String(text) => {
            let chars = text.chars().count();
            let snippet = if chars > max_string {
                let head: String = text.chars().take(max_string).collect();
                format!("{head} [{chars} chars]")
            } else {
                text.clone()
            };
            serde_json::Value::String(snippet).to_string()
        }
        serde_json::Value::Array(items) => {
            let mut shown: Vec<String> = items
                .iter()
                .take(max_items)
                .map(|item| render_input(item, depth + 1, expanded))
                .collect();
            if items.len() > max_items {
                shown.push(format!("{} more", items.len() - max_items));
            }
            format!("[{}]", shown.join(", "))
        }
        serde_json::Value::Object(map) => {
            if map.is_empty() {
                return "{}".to_owned();
            }
            let mut shown: Vec<String> = map
                .iter()
                .take(max_items)
                .map(|(key, item)| {
                    format!(
                        "{}: {}",
                        serde_json::Value::String(key.clone()),
                        render_input(item, depth + 1, expanded)
                    )
                })
                .collect();
            if map.len() > max_items {
                shown.push(format!("{} more", map.len() - max_items));
            }
            if expanded {
                let indent = "  ".repeat(depth + 1);
                let close = "  ".repeat(depth);
                format!(
                    "{{\n{indent}{}\n{close}}}",
                    shown.join(&format!(",\n{indent}"))
                )
            } else {
                format!("{{{}}}", shown.join(", "))
            }
        }
        other => other.to_string(),
    }
}

/// What one Esc press does: the first arms the stop, the second fires it.
///
/// Legacy arms before it stops (`Esc×2`), so a stray keypress in a running turn
/// never kills it. The flag is the whole state machine, and it lives here so a
/// test can pin both presses.
pub(crate) fn esc_press(armed: &mut Option<Instant>, now: Instant) -> Option<Command> {
    match *armed {
        Some(at) if now.duration_since(at) < ARM_WINDOW => {
            *armed = None;
            Some(Command::Stop)
        }
        // A press that arrives after the window starts over: legacy's timer
        // forgets the first one, so a stray key twenty seconds ago never turns
        // the next press into a stop.
        _ => {
            *armed = Some(now);
            None
        }
    }
}

pub(crate) fn key_command(run: &RunView, key: Key) -> Option<Command> {
    match key {
        // Esc never stops a turn on its own: the key handler arms it, so the
        // first press only says so. A second path here would make one press
        // kill the turn, which is what legacy's Esc twice exists to prevent.
        Key::Digit(number) => run.approval.as_ref().and_then(|approval| match number {
            1 => Some(Command::Approve {
                request_id: approval.id.clone(),
                allow: true,
            }),
            2 => Some(Command::Approve {
                request_id: approval.id.clone(),
                allow: false,
            }),
            _ => None,
        }),
        _ => None,
    }
}

/// What a submitted line means: the answer when the host is asking, a message
/// otherwise. An empty line is not a command.
pub(crate) fn submit_command(run: &RunView, text: &str) -> Option<Command> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(match &run.question {
        Some(question) => Command::Answer {
            question_id: question.id.clone(),
            answer: Some(text.to_owned()),
        },
        None => Command::Send(text.to_owned()),
    })
}
