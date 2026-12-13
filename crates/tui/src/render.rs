//! Row and chrome text: the free formatting helpers that turn a
//! session entry or run view into the strings the board draws.

use opentui::prelude::*;

use crate::session::{self, Entry, Head, RunView, Tone, Tool, ToolState};
use crate::theme::ACCENT;

/// What the empty state says under the product name: what the host is and
/// which chat is open.
pub(crate) fn headline_for(head: Option<&Head>) -> String {
    match head {
        Some(head) => {
            let model = head.model.trim();
            let name = if head.title.trim().is_empty() {
                head.id.as_str()
            } else {
                head.title.trim()
            };
            if model.is_empty() {
                name.to_owned()
            } else {
                format!("{model} · {name}")
            }
        }
        None => "connecting".to_owned(),
    }
}

/// The hairline that replaces the greeting once the chat has entries: the chat
/// on the left, the model on the right, one dim rule between them.
pub(crate) fn hairline_for(head: Option<&Head>, width: usize) -> String {
    let width = width.max(24);
    let title = head
        .map(|head| head.title.trim())
        .filter(|title| !title.is_empty())
        .or_else(|| head.map(|head| head.id.as_str()))
        .unwrap_or("chat");
    let model = head.map(|head| head.model.trim()).unwrap_or("");
    let left = clip_to(title, (width / 2).saturating_sub(2));
    let right = clip_to(model, width / 3);
    // The rule has to reach the transcript's right edge: a fill guessed while
    // the right-hand text was missing left the line short of it.
    let left_width = left.chars().count();
    let right_width = right.chars().count();
    if right.is_empty() {
        let fill = width.saturating_sub(left_width + 7).max(1);
        format!("── {left} {} ──", "─".repeat(fill))
    } else {
        let fill = width.saturating_sub(left_width + right_width + 9).max(1);
        format!("── {left} {} {right} ──", "─".repeat(fill))
    }
}

/// Cuts a string to `max` columns, marking the cut.
pub(crate) fn clip_to(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max || max == 0 {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(max.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// The single line under the composer that says what the surface is doing.
/// The pulse of the marker while a turn runs, one frame per tick.
pub(crate) const PULSE: [&str; 4] = ["❖", "✦", "✧", "✦"];

/// The single line under the composer that says what the surface is doing.
pub(crate) fn footer_for(run: &RunView) -> String {
    if run.busy {
        format!("{} working (esc to stop)", PULSE[0])
    } else if run.queued > 0 {
        format!("{} queued", run.queued)
    } else {
        // Legacy leaves the left side empty when nothing is happening: a word
        // that only says "nothing" is noise, not status.
        String::new()
    }
}

/// The right-hand side of the status row, as legacy words it: the model, the
/// effort it runs with, and where the context stands.
pub(crate) fn meta_for(head: Option<&Head>) -> String {
    let Some(head) = head else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    let model = head.model.trim();
    if !model.is_empty() {
        parts.push(model.to_owned());
    }
    if let Some(reasoning) = head.reasoning.as_deref().map(str::trim)
        && !reasoning.is_empty()
    {
        parts.push(reasoning.to_owned());
    }
    if let Some(context) = context_of(head.context_tokens, head.context_window) {
        parts.push(context);
    }
    parts.join(" · ")
}

/// `%47 (12.4k)`, or `Context 12.4k` when the host has no window to compare
/// against - legacy's own wording.
pub(crate) fn context_of(tokens: Option<i64>, window: Option<i64>) -> Option<String> {
    let tokens = tokens?;
    let amount = if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    };
    Some(match window {
        Some(window) if window > 0 => {
            format!(
                "%{} ({amount})",
                (tokens as f64 / window as f64 * 100.0).round() as i64
            )
        }
        _ => format!("Context {amount}"),
    })
}

/// `2026-11-30T07:00:00.000Z` -> `2026-11-30 07:00`: no clock crate, and a
/// chat list only needs enough to tell two rows apart.
pub(crate) fn when_of(updated_at: &str) -> String {
    match updated_at.split_once('T') {
        Some((date, time)) => {
            let minutes = time.get(..5).unwrap_or(time);
            format!("{date} {minutes}")
        }
        None => updated_at.to_owned(),
    }
}

/// The raw text an entry holds, used for markdown and for streamed appends.
pub(crate) fn text_of_entry(entry: &Entry) -> String {
    match entry {
        Entry::User { text } | Entry::Assistant { text } => text.clone(),
        Entry::Notice { text, .. } => text.clone(),
        Entry::Reasoning { text, .. } => text.clone(),
        Entry::Divider { text } => text.clone().unwrap_or_default(),
        Entry::Compaction { .. } => String::new(),
        Entry::Tool(tool) => tool
            .title
            .clone()
            .or_else(|| tool.command.clone())
            .unwrap_or_else(|| tool.name.clone()),
    }
}

/// A transcript row, with the gutter legacy uses: the prompt in the accent for
/// a turn the operator wrote, the bullet for a tool, the corner for its output.
pub(crate) fn content_of(entry: &Entry, expanded: bool) -> Content {
    match entry {
        Entry::User { text } => vec![Span::raw("› ").fg(ACCENT), Span::raw(text.clone())].into(),
        Entry::Assistant { text } => text.clone().into(),
        Entry::Notice { text, tone } => match tone {
            Some(Tone::Failure) => {
                vec![Span::raw("✗ ").fg(Color::RED), Span::raw(text.clone())].into()
            }
            Some(Tone::Warn) => {
                vec![Span::raw("! ").fg(Color::YELLOW), Span::raw(text.clone())].into()
            }
            _ => vec![Span::raw("· ").dim(), Span::raw(text.clone())].into(),
        },
        // Legacy draws a divider as a label inside a rule, centred.
        Entry::Divider { text } => match text {
            Some(text) => format!("── {text} ──").dim().into(),
            None => "──".dim().into(),
        },
        // A thought is a header, not a wall of text: legacy folds the body and
        // leaves "Thought for 1.2s", with the marker in the accent.
        Entry::Reasoning { text, duration_ms } => {
            let header = match duration_ms {
                Some(ms) => format!("Thought for {}", duration(*ms)),
                None => "Thinking…".to_owned(),
            };
            let mut spans = vec![Span::raw("❖ ").fg(ACCENT), Span::raw(header).dim()];
            // Ctrl+O opens the chain of thought, the way legacy unfolds it.
            if expanded && !text.trim().is_empty() {
                for line in text.lines().take(40) {
                    spans.push(Span::raw(format!("\n  {line}")).dim());
                }
            }
            spans.into()
        }
        Entry::Compaction {
            status,
            before_tokens,
            after_tokens,
            ..
        } => format!(
            "── compaction {} · {} → {} ──",
            match status {
                session::Compaction::Running => "running",
                session::Compaction::Done => "done",
                session::Compaction::Failed => "failed",
            },
            before_tokens.map_or_else(|| "?".to_owned(), tokens),
            after_tokens.map_or_else(|| "?".to_owned(), tokens),
        )
        .dim()
        .into(),
        Entry::Tool(tool) => tool_content(tool, expanded),
    }
}

/// A tool call and what it printed, on the legacy gutter.
pub(crate) fn tool_content(tool: &Tool, expanded: bool) -> Content {
    let running = tool.state == ToolState::Running;
    let command = match (&tool.title, &tool.command) {
        (Some(title), _) => title.clone(),
        (None, Some(command)) => preview(command),
        (None, None) => tool.name.clone(),
    };
    let mut spans = vec![
        // The marker is the one place the accent moves: a call in flight.
        Span::raw("● ").fg(if running {
            ACCENT
        } else {
            Color::DEFAULT_FOREGROUND
        }),
        Span::raw(command),
    ];
    if let Some(ms) = tool.duration_ms {
        spans.push(Span::raw(format!("  {}", duration(ms))).dim());
    }
    if running {
        spans.push(Span::raw("  running").fg(ACCENT));
    } else if tool.state == ToolState::Preparing {
        spans.push(Span::raw("  preparing").dim());
    }
    let result = tool.output.trim_end();
    if !running && !result.is_empty() {
        if expanded {
            // Ctrl+O: the whole output, on the legacy gutter.
            for (position, line) in result.lines().take(40).enumerate() {
                let gutter = if position == 0 { "\n └  " } else { "\n    " };
                spans.push(Span::raw(gutter).dim());
                spans.push(Span::raw(line.to_owned()).dim());
            }
        } else {
            // One preview line: the full output is a detail view, not a
            // transcript row.
            let first = result.lines().next().unwrap_or("");
            let more = result.lines().count() > 1;
            spans.push(Span::raw("\n └  ").dim());
            spans.push(Span::raw(clip_to(first, 220)).dim());
            if more {
                spans.push(Span::raw(" …").dim());
            }
        }
    }
    spans.into()
}

/// `1.2s` under a minute, `2m 3s` over it, as legacy formats a thought.
pub(crate) fn duration(ms: i64) -> String {
    let seconds = (ms.max(0) as f64) / 1000.0;
    if seconds < 60.0 {
        format!("{seconds:.1}s")
    } else {
        let minutes = (seconds / 60.0).floor() as i64;
        format!("{minutes}m {:.0}s", seconds - (minutes as f64) * 60.0)
    }
}

pub(crate) fn preview(command: &str) -> String {
    let first = command.lines().next().unwrap_or("");
    clipped(first, 1).into_iter().next().unwrap_or_default()
}

/// The first `limit` lines, with a marker when something was left out. A tool
/// that printed ten thousand lines must not push the conversation off screen.
pub(crate) fn clipped(text: &str, limit: usize) -> Vec<String> {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    if lines.len() > limit {
        lines.truncate(limit);
        lines.push("…".to_owned());
    }
    lines
}

pub(crate) fn tokens(count: i64) -> String {
    if count >= 1000 {
        format!("{:.1}k", count as f64 / 1000.0)
    } else {
        count.to_string()
    }
}

/// Whether a row is background noise: a notice, a thought, a marker.
pub(crate) fn is_dim(entry: &Entry) -> bool {
    match entry {
        Entry::User { .. } | Entry::Assistant { .. } => false,
        Entry::Notice { tone, .. } => *tone != Some(Tone::Failure),
        Entry::Divider { .. } | Entry::Reasoning { .. } | Entry::Compaction { .. } => true,
        Entry::Tool(tool) => tool.state != ToolState::Running,
    }
}
