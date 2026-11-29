//! Layout: the state in, a full screen of toned lines out.
//!
//! A frame is a pure function of `(state, width, height)` and is exactly
//! `height` rows tall, so the preview, the tests and the terminal all look
//! at the same rectangle. Nothing here draws: the shell styles the lines.

use openbutler_protocol::screen::{ScreenLine, Tone};
use unicode_width::UnicodeWidthStr;

use super::model::{App, Entry, Overlay, Screen, ToolState};

/// Where the terminal cursor belongs, relative to the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub row: usize,
    pub column: usize,
}

/// One rendered screen: the lines plus the cursor, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub lines: Vec<ScreenLine>,
    pub cursor: Option<Cursor>,
}

impl Frame {
    /// The frame as plain text, one line per row (tests and previews).
    pub fn plain(&self) -> String {
        self.lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn width_of(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn pad_right(text: &str, width: usize) -> String {
    let mut out = clip(text, width);
    let used = width_of(&out);
    if used < width {
        out.push_str(&" ".repeat(width - used));
    }
    out
}

fn pad_left(text: &str, width: usize) -> String {
    let used = width_of(text);
    if used >= width {
        return text.to_owned();
    }
    format!("{}{}", " ".repeat(width - used), text)
}

fn center(text: &str, width: usize) -> String {
    let used = width_of(text);
    if used >= width {
        return text.to_owned();
    }
    let left = (width - used) / 2;
    format!("{}{}", " ".repeat(left), text)
}

/// Truncate to `width` display columns, never mid-character.
fn clip(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    for character in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
        if used + w > width {
            break;
        }
        out.push(character);
        used += w;
    }
    out
}

/// Word-wrap to `width` display columns; an over-long word stays whole.
fn wrap(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut current = String::new();
        let mut used = 0;
        for word in paragraph.split(' ') {
            let word_width = width_of(word);
            if used == 0 {
                current.push_str(word);
                used = word_width;
                continue;
            }
            if used + 1 + word_width <= width {
                current.push(' ');
                current.push_str(word);
                used += 1 + word_width;
            } else {
                lines.push(std::mem::take(&mut current));
                current.push_str(word);
                used = word_width;
            }
        }
        lines.push(current);
    }
    lines
}

fn join_ends(left: &str, right: &str, width: usize) -> String {
    let lw = width_of(left);
    let rw = width_of(right);
    if lw + rw < width {
        return format!("{left}{}{right}", " ".repeat(width - lw - rw));
    }
    if lw < width {
        return pad_right(left, width);
    }
    clip(left, width)
}

fn rule(width: usize) -> String {
    "─".repeat(width)
}

fn box_top(title: Option<&str>, width: usize) -> String {
    let inner = width.saturating_sub(2);
    match title {
        None => format!("╭{}╮", rule(inner)),
        Some(title) => {
            let label = format!("─ {title} ");
            let used = width_of(&label);
            if used >= inner {
                return format!("╭{}╮", rule(inner));
            }
            format!("╭{}{}╮", label, rule(inner - used))
        }
    }
}

fn box_bottom(width: usize) -> String {
    format!("╰{}╯", rule(width.saturating_sub(2)))
}

fn box_row(text: &str, width: usize) -> String {
    let inner = width.saturating_sub(2);
    format!("│{}│", pad_right(text, inner))
}

fn plain(text: impl Into<String>) -> ScreenLine {
    ScreenLine::plain(text)
}

fn toned(tone: Tone, text: impl Into<String>) -> ScreenLine {
    ScreenLine::with(tone, text)
}

fn blank() -> ScreenLine {
    ScreenLine::plain(String::new())
}

/// Lay the state out for a terminal `width` by `height` cells.
pub fn frame(app: &App, width: usize, height: usize) -> Frame {
    let mut built = match app.screen {
        Screen::Sessions => sessions_frame(app, width, height),
        Screen::Chat => chat_frame(app, width, height),
    };
    built.lines.truncate(height);
    while built.lines.len() < height {
        built.lines.push(blank());
    }
    built
}

/// The top bar: who we are on the left, what we run on the right.
fn header_row(app: &App, width: usize) -> ScreenLine {
    let left = format!(" openbutler · {}", app.chat.id);
    let right = format!(
        "{} · {} · {} client{} · {} ",
        app.status.model,
        app.status.effort,
        app.status.clients,
        if app.status.clients == 1 { "" } else { "s" },
        app.status.version
    );
    toned(Tone::Info, join_ends(&left, &right, width))
}

/// The bottom hint row: state on the left, the queue on the right.
fn hint_row(app: &App, width: usize) -> ScreenLine {
    let left = if app.status.busy {
        " ✻ Working… (esc to interrupt)".to_owned()
    } else {
        " ? for shortcuts · /help · Ctrl+K sessions · Ctrl+C to exit".to_owned()
    };
    let right = if app.status.queued > 0 {
        format!("{} queued ", app.status.queued)
    } else {
        String::new()
    };
    plain(join_ends(&left, &right, width))
}

fn chat_frame(app: &App, width: usize, height: usize) -> Frame {
    let header = header_row(app, width);
    let hint = hint_row(app, width);

    let (composer_rows, caret) = match &app.overlay {
        Some(_) => (Vec::new(), None),
        None => {
            let (rows, caret) = composer_box(app, width);
            (rows, Some(caret))
        }
    };

    let reserved = 1 + composer_rows.len() + 1;
    let body = height.saturating_sub(reserved).max(1);

    let content: Vec<ScreenLine> = match &app.overlay {
        Some(Overlay::Approval(approval)) => approval_box(approval, width),
        Some(Overlay::Question(question)) => question_box(question, width),
        None => {
            let mut content = Vec::new();
            if app.welcome {
                content.extend(welcome_box(app, width));
            }
            for entry in &app.chat.entries {
                content.extend(entry_lines(entry, width));
            }
            content
        }
    };

    let mut lines = vec![header];
    lines.extend(fit_bottom(content, body));
    lines.extend(composer_rows);
    lines.push(hint);

    let cursor = caret.map(|(row, column)| Cursor {
        row: 1 + body + row,
        column,
    });
    Frame { lines, cursor }
}

/// Keep the newest ows lines, padding the top when there are fewer.
fn fit_bottom(content: Vec<ScreenLine>, rows: usize) -> Vec<ScreenLine> {
    let skip = content.len().saturating_sub(rows);
    let mut out: Vec<ScreenLine> = content.into_iter().skip(skip).collect();
    while out.len() < rows {
        out.insert(0, blank());
    }
    out
}

fn welcome_box(app: &App, width: usize) -> Vec<ScreenLine> {
    let inner = width.saturating_sub(2);
    let mut lines = vec![plain(box_top(None, width))];
    for row in [
        String::new(),
        center("✻  Welcome to OpenButler", inner),
        String::new(),
        center(
            &format!("openbutlerd {} · {}", app.status.version, app.status.model),
            inner,
        ),
        String::new(),
        center(
            "/help for help · /status for host state · Ctrl+K sessions",
            inner,
        ),
        String::new(),
    ] {
        lines.push(plain(box_row(&row, width)));
    }
    lines.push(plain(box_bottom(width)));
    lines
}

fn entry_lines(entry: &Entry, width: usize) -> Vec<ScreenLine> {
    let gutter = 2;
    let body = width.saturating_sub(gutter).max(8);
    match entry {
        Entry::User(text) => {
            let mut lines = Vec::new();
            for (index, row) in wrap(text, body.saturating_sub(2)).into_iter().enumerate() {
                let prefix = if index == 0 { "› " } else { "  " };
                lines.push(plain(format!("{prefix}{row}")));
            }
            lines
        }
        Entry::Assistant(text) => wrap(text, body)
            .into_iter()
            .map(|row| plain(format!("  {row}")))
            .collect(),
        Entry::Tool {
            name,
            call,
            preview,
            state,
            duration,
        } => {
            let mut lines = Vec::new();
            let suffix = match state {
                ToolState::Running => "  (running)".to_owned(),
                ToolState::Done if !duration.is_empty() => format!("  {duration}"),
                ToolState::Done => String::new(),
                ToolState::Failed => "  (failed)".to_owned(),
            };
            let head = format!("● {name}({call}){suffix}");
            for (index, row) in wrap(&head, width).into_iter().enumerate() {
                lines.push(if index == 0 {
                    plain(row)
                } else {
                    plain(format!("  {row}"))
                });
            }
            if !preview.is_empty() {
                let branch = "  ⎿  ";
                let room = width.saturating_sub(branch.len());
                for (index, row) in wrap(preview, room).into_iter().enumerate() {
                    if index == 0 {
                        lines.push(plain(format!("{branch}{row}")));
                    } else {
                        lines.push(plain(format!("     {row}")));
                    }
                }
            }
            lines
        }
        Entry::Notice { tone, text } => wrap(text, body.saturating_sub(2))
            .into_iter()
            .enumerate()
            .map(|(index, row)| {
                let prefix = if index == 0 { "!  " } else { "   " };
                toned(*tone, format!("{prefix}{row}"))
            })
            .collect(),
        Entry::Done { summary } => vec![plain(format!("✻ Worked for {summary}"))],
    }
}

/// The composer, boxed; returns the box rows and the caret's (row, column)
/// inside them, the row being 1-based within the box (1 = first text row).
fn composer_box(app: &App, width: usize) -> (Vec<ScreenLine>, (usize, usize)) {
    let inner = width.saturating_sub(2);
    let text = &app.composer.text;
    let segments: Vec<&str> = text.split('\n').collect();
    let mut rows: Vec<String> = Vec::new();
    let mut caret_row = 1usize;
    let mut caret_col = 4usize;
    let mut offset = 0usize;
    for (index, segment) in segments.iter().enumerate() {
        let prompt = if index == 0 { "> " } else { "  " };
        let room = inner.saturating_sub(prompt.len() + 2);
        for row in wrap(segment, room) {
            rows.push(format!(" {prompt}{row}"));
        }
        let end = offset + segment.len();
        if index + 1 == segments.len() && app.composer.cursor <= end {
            let before = &text[offset..app.composer.cursor];
            let row_text = wrap(before, room).pop().unwrap_or_default();
            caret_row = rows.len();
            caret_col = 1 + 1 + prompt.len() + width_of(&row_text);
        }
        offset = end + 1;
    }
    if rows.is_empty() {
        rows.push(" > ".to_owned());
    }
    let mut lines = vec![plain(box_top(Some("input"), width))];
    for row in &rows {
        lines.push(plain(box_row(row, width)));
    }
    lines.push(plain(box_bottom(width)));
    (lines, (caret_row, caret_col))
}

fn approval_box(approval: &super::model::Approval, width: usize) -> Vec<ScreenLine> {
    let inner = width.saturating_sub(2);
    let body = inner.saturating_sub(2);
    let mut rows = vec![plain(box_top(Some(&approval.tool), width))];
    for row in wrap(&format!("$ {}", approval.command), body) {
        rows.push(plain(box_row(&format!(" {row}"), width)));
    }
    rows.push(plain(box_row("", width)));
    rows.push(plain(box_row(" Do you want to proceed?", width)));
    rows.push(plain(box_row(
        &format!(" scope  {}", approval.scope),
        width,
    )));
    rows.push(plain(box_row(
        &format!(" reason {}", approval.reason),
        width,
    )));
    rows.push(plain(box_row("", width)));
    rows.push(plain(box_row(" ❯ 1. Yes", width)));
    rows.push(plain(box_row(
        "   2. Yes, and don't ask again for this command in this session",
        width,
    )));
    rows.push(plain(box_row(
        "   3. No, and tell OpenButler what to do differently (esc)",
        width,
    )));
    rows.push(plain(box_bottom(width)));
    rows
}

fn question_box(question: &super::model::Question, width: usize) -> Vec<ScreenLine> {
    let mut rows = vec![plain(box_top(Some("question"), width))];
    for row in wrap(&question.prompt, width.saturating_sub(4)) {
        rows.push(plain(box_row(&format!(" {row}"), width)));
    }
    for (index, option) in question.options.iter().enumerate() {
        let pointer = if index == question.selected {
            "❯"
        } else {
            " "
        };
        rows.push(plain(box_row(
            &format!(" {pointer} {}. {option}", index + 1),
            width,
        )));
    }
    let free = if question.free.is_empty() {
        "Type something.".to_owned()
    } else {
        question.free.clone()
    };
    rows.push(plain(box_row(&format!("   {free}"), width)));
    rows.push(plain(box_bottom(width)));
    rows
}

fn sessions_frame(app: &App, width: usize, _height: usize) -> Frame {
    let mut lines: Vec<ScreenLine> = Vec::new();
    let title = " openbutler · sessions";
    let meta = format!("{} saved ", app.sessions.len());
    lines.push(toned(Tone::Info, join_ends(title, &meta, width)));
    lines.push(plain(rule(width)));

    let age_width = 10usize;
    let count_width = 5usize;
    let title_width = width
        .saturating_sub(2 + 2 + age_width + 2 + count_width)
        .max(10);
    for (index, session) in app.sessions.iter().enumerate() {
        let selected = index == app.selected;
        let marker = if selected { "❯" } else { " " };
        let title = pad_right(&clip(&session.title, title_width), title_width);
        let age = pad_left(&session.age, age_width);
        let count = pad_left(&session.entries.to_string(), count_width);
        lines.push(toned(
            if selected { Tone::Info } else { Tone::Plain },
            format!("{marker} {title}  {age}  {count}"),
        ));
    }

    let hint = match app.sessions.get(app.selected) {
        Some(session) => format!(" ↑↓ move · Enter open {} · / filter · Esc back", session.id),
        None => " ↑↓ move · / filter · Esc back".to_owned(),
    };
    lines.push(plain(rule(width)));
    lines.push(plain(clip(&hint, width)));
    Frame {
        lines,
        cursor: None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use crate::app::mock;
    use crate::app::model::Intent;

    const W: usize = 92;
    const H: usize = 24;

    fn scenarios() -> Vec<(&'static str, App)> {
        vec![
            ("chat", mock::app()),
            ("sessions", mock::sessions_screen()),
            ("running", mock::running()),
            ("notice", mock::with_notice()),
            ("approval", mock::with_approval()),
            ("question", mock::with_question()),
        ]
    }

    #[test]
    fn every_screen_is_exactly_the_window_size() {
        for (w, h) in [(W, H), (60, 18), (120, 40)] {
            for (name, app) in scenarios() {
                let built = frame(&app, w, h);
                assert_eq!(built.lines.len(), h, "{name} at {w}x{h}");
                for line in &built.lines {
                    assert!(
                        width_of(&line.text) <= w,
                        "{name} at {w}x{h}: wide line {:?}",
                        line.text
                    );
                }
            }
        }
    }

    #[test]
    fn the_header_and_hint_frame_the_screen() {
        let built = frame(&mock::app(), W, H);
        assert!(built.lines[0].text.contains("openbutler · ses-DEADBEEF1"));
        assert!(built.lines[0].text.contains("gpt-4o"));
        let hint = &built.lines[H - 1].text;
        assert!(hint.contains("? for shortcuts"), "{hint:?}");
    }

    #[test]
    fn the_tool_result_hangs_from_the_connector() {
        let built = frame(&mock::app(), W, H);
        assert!(
            built
                .lines
                .iter()
                .any(|line| line.text.starts_with("  ⎿  ")),
            "{:#?}",
            built.lines
        );
        assert!(
            built
                .lines
                .iter()
                .any(|line| line.text.starts_with("● Bash("))
        );
    }

    #[test]
    fn the_composer_owns_the_cursor() {
        let mut app = mock::app();
        app.welcome = false;
        app.composer.insert('h');
        app.composer.insert('i');
        let built = frame(&app, W, H);
        let cursor = built.cursor.expect("a live composer owns the cursor");
        let row = &built.lines[cursor.row].text;
        assert!(row.starts_with("│ > hi"), "{row:?}");
        assert_eq!(cursor.column, 6);
    }

    #[test]
    fn an_overlay_replaces_the_composer() {
        let built = frame(&mock::with_approval(), W, H);
        assert!(built.cursor.is_none(), "the composer is not live");
        assert!(
            !built
                .lines
                .iter()
                .any(|line| line.text.contains("─ input ")),
            "the input box must give way to the approval"
        );
        let text = built.plain();
        assert!(text.contains("1. Yes"));
        assert!(text.contains("2. Yes, and don't ask again"));
        assert!(text.contains("3. No, and tell OpenButler"));
        assert!(text.contains("$ rm -rf build/"));
    }

    #[test]
    fn the_welcome_box_leaves_after_the_first_turn() {
        let mut app = mock::app();
        assert!(frame(&app, W, H).plain().contains("Welcome to OpenButler"));
        app.welcome = false;
        app.composer.insert('h');
        app.apply(Intent::Submit);
        assert!(!frame(&app, W, H).plain().contains("Welcome to OpenButler"));
    }

    #[test]
    fn the_session_list_marks_the_selection() {
        let built = frame(&mock::sessions_screen(), W, H);
        let text = built.plain();
        assert!(text.lines().any(|line| line.starts_with("❯ ")), "{text}");
        assert!(text.lines().any(|line| line == rule(W)));
        assert!(text.contains("Enter open ses-DEADBEEF1"));
    }

    #[test]
    fn a_preview_of_every_screen() {
        for (name, app) in scenarios() {
            println!("\n=== {name} ===");
            println!("{}", frame(&app, W, H).plain());
        }
    }
}
