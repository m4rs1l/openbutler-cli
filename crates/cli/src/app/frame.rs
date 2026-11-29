//! Layout: the state in, toned lines out. Nothing here draws — the
//! terminal pass styles these lines, the preview joins them — so the look
//! is settled against plain text at a fixed width, and a frame is a pure
//! function of `(state, width)`.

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
    let mut out = text.to_owned();
    let used = width_of(text);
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

/// Word-wrap to `width` display columns, breaking on spaces and keeping
/// an over-long word whole.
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
    let clipped: String = {
        let mut out = String::new();
        let mut used = 0;
        for character in text.chars() {
            let w = unicode_width::UnicodeWidthChar::width(character).unwrap_or(0);
            if used + w > inner {
                break;
            }
            out.push(character);
            used += w;
        }
        out
    };
    format!("│{}│", pad_right(&clipped, inner))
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

/// Lay the state out for a terminal `width` columns wide.
pub fn frame(app: &App, width: usize) -> Frame {
    match app.screen {
        Screen::Sessions => sessions_frame(app, width),
        Screen::Chat => chat_frame(app, width),
    }
}

fn chat_frame(app: &App, width: usize) -> Frame {
    let mut lines: Vec<ScreenLine> = Vec::new();

    if app.welcome {
        lines.extend(welcome_box(app, width));
        lines.push(blank());
    }

    for entry in &app.chat.entries {
        lines.extend(entry_lines(entry, width));
    }
    lines.push(blank());

    let mut cursor = None;
    match &app.overlay {
        Some(Overlay::Approval(approval)) => {
            lines.extend(approval_box(app, approval, width));
        }
        Some(Overlay::Question(question)) => {
            lines.extend(question_box(question, width));
        }
        None => {
            let (rows, caret) = composer_box(app, width);
            let row = lines.len() + caret.0;
            lines.extend(rows);
            cursor = Some(Cursor {
                row,
                column: caret.1,
            });
        }
    }

    lines.push(status_row(app, width));
    Frame { lines, cursor }
}

fn welcome_box(app: &App, width: usize) -> Vec<ScreenLine> {
    let inner = width.saturating_sub(2);
    let mut rows = vec![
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
        center("host 100.64.0.6:45280", inner),
    ];
    let mut lines = vec![plain(box_top(None, width))];
    lines.push(plain(box_row("", width)));
    for row in rows.drain(..) {
        lines.push(plain(box_row(&row, width)));
    }
    lines.push(plain(box_row("", width)));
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
                lines.push(toned(Tone::Plain, format!("{prefix}{row}")));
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
            let marker = "●";
            let suffix = match state {
                ToolState::Running => "  (running)".to_owned(),
                ToolState::Done if !duration.is_empty() => format!("  {duration}"),
                ToolState::Done => String::new(),
                ToolState::Failed => "  (failed)".to_owned(),
            };
            let head = format!("{marker} {name}({call}){suffix}");
            for (index, row) in wrap(&head, width).into_iter().enumerate() {
                lines.push(if index == 0 {
                    plain(row)
                } else {
                    plain(format!("  {row}"))
                });
            }
            if !preview.is_empty() {
                let branch = "  ⎿  ";
                let body = width.saturating_sub(branch.len());
                for (index, row) in wrap(preview, body).into_iter().enumerate() {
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

/// The composer, boxed; returns the rows and the caret's (row, column)
/// inside them.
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
        rows.push("> ".to_owned());
    }
    let mut lines = vec![plain(box_top(Some("input"), width))];
    for row in &rows {
        lines.push(plain(box_row(row, width)));
    }
    lines.push(plain(box_bottom(width)));
    (lines, (caret_row, caret_col))
}

fn approval_box(app: &App, approval: &super::model::Approval, width: usize) -> Vec<ScreenLine> {
    let inner = width.saturating_sub(2);
    let body = inner.saturating_sub(2);
    let mut rows: Vec<ScreenLine> = Vec::new();
    rows.push(plain(box_top(Some(&approval.tool), width)));
    for row in wrap(&format!("$ {}", approval.command), body) {
        rows.push(plain(box_row(&row, width)));
    }
    rows.push(plain(box_row("", width)));
    rows.push(plain(box_row("Do you want to proceed?", width)));
    rows.push(plain(box_row(&format!("scope  {}", approval.scope), width)));
    rows.push(plain(box_row(
        &format!("reason {}", approval.reason),
        width,
    )));
    rows.push(plain(box_row("", width)));
    rows.push(plain(box_row("❯ 1. Yes", width)));
    rows.push(plain(box_row(
        "  2. Yes, and don't ask again for this command in this session",
        width,
    )));
    rows.push(plain(box_row(
        "  3. No, and tell OpenButler what to do differently (esc)",
        width,
    )));
    let _ = app;
    rows.push(plain(box_bottom(width)));
    rows
}

fn question_box(question: &super::model::Question, width: usize) -> Vec<ScreenLine> {
    let mut rows = vec![plain(box_top(Some("question"), width))];
    for row in wrap(&question.prompt, width.saturating_sub(4)) {
        rows.push(plain(box_row(&row, width)));
    }
    for (index, option) in question.options.iter().enumerate() {
        let pointer = if index == question.selected {
            "❯"
        } else {
            " "
        };
        rows.push(plain(box_row(
            &format!("{pointer} {}. {option}", index + 1),
            width,
        )));
    }
    let free = if question.free.is_empty() {
        "Type something.".to_owned()
    } else {
        question.free.clone()
    };
    rows.push(plain(box_row(&format!("  {free}"), width)));
    rows.push(plain(box_bottom(width)));
    rows
}

fn status_row(app: &App, width: usize) -> ScreenLine {
    let left = if app.status.busy {
        "✻ Working… (esc to interrupt)".to_owned()
    } else if app.status.hint {
        "? for shortcuts".to_owned()
    } else {
        String::new()
    };
    let mut right = format!(
        "{} · {} · {} client{}",
        app.status.model,
        app.status.effort,
        app.status.clients,
        if app.status.clients == 1 { "" } else { "s" }
    );
    if app.status.queued > 0 {
        right.push_str(&format!(" · {} queued", app.status.queued));
    }
    let gap = width.saturating_sub(width_of(&left) + width_of(&right));
    if gap == 0 {
        return plain(format!("{left}{right}"));
    }
    plain(format!("{left}{}{right}", " ".repeat(gap)))
}

fn sessions_frame(app: &App, width: usize) -> Frame {
    let mut lines: Vec<ScreenLine> = Vec::new();
    let title = "sessions";
    let meta = format!("{} saved", app.sessions.len());
    let gap = width.saturating_sub(width_of(title) + width_of(&meta));
    lines.push(plain(format!("{title}{}{meta}", " ".repeat(gap.max(1)))));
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
    lines.push(plain(rule(width)));
    let hint = match app.sessions.get(app.selected) {
        Some(session) => format!("↑↓ move · Enter open {} · / filter · Esc back", session.id),
        None => "↑↓ move · / filter · Esc back".to_owned(),
    };
    lines.push(plain(hint));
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

    fn lines_of(app: &App, width: usize) -> Vec<String> {
        frame(app, width)
            .lines
            .into_iter()
            .map(|line| line.text)
            .collect()
    }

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
    fn every_screen_fits_its_width() {
        for width in [60usize, 80, 100] {
            for (name, app) in scenarios() {
                for line in lines_of(&app, width) {
                    assert!(
                        width_of(&line) <= width,
                        "{name} at {width}: wide line {line:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_tool_result_hangs_from_the_connector() {
        let lines = lines_of(&mock::app(), 80);
        assert!(
            lines.iter().any(|line| line.starts_with("  ⎿  ")),
            "{lines:#?}"
        );
        assert!(lines.iter().any(|line| line.starts_with("● Bash(")));
    }

    #[test]
    fn the_cursor_sits_in_the_composer_row() {
        let mut app = mock::app();
        app.welcome = false;
        app.composer.insert('h');
        app.composer.insert('i');
        let built = frame(&app, 80);
        let cursor = built.cursor.expect("a live composer owns the cursor");
        let row = &built.lines[cursor.row].text;
        assert!(row.starts_with("│ > hi"), "{row:?}");
        assert_eq!(cursor.column, 1 + 1 + 2 + 2);
    }

    #[test]
    fn the_session_list_marks_the_selection() {
        let lines = lines_of(&mock::sessions_screen(), 80);
        assert!(
            lines.iter().any(|line| line.starts_with("❯ ")),
            "{lines:#?}"
        );
        assert!(lines.iter().any(|line| line == &rule(80)));
        assert!(
            lines
                .iter()
                .any(|line| line.contains("Enter open ses-DEADBEEF1")),
            "{lines:#?}"
        );
    }

    #[test]
    fn the_approval_box_offers_three_choices() {
        let lines = lines_of(&mock::with_approval(), 92);
        assert!(lines.iter().any(|line| line.contains("1. Yes")));
        assert!(
            lines
                .iter()
                .any(|line| line.contains("2. Yes, and don't ask again"))
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("3. No, and tell OpenButler"))
        );
        assert!(lines.iter().any(|line| line.contains("$ rm -rf build/")));
    }

    #[test]
    fn a_submitted_turn_answers_itself_while_mocked() {
        let mut app = mock::app();
        app.welcome = false;
        app.screen = Screen::Chat;
        app.composer.insert('h');
        app.apply(super::super::model::Intent::Submit);
        assert!(app.status.busy);
        mock::answer(&mut app);
        assert!(!app.status.busy);
        assert!(
            app.chat
                .entries
                .iter()
                .any(|entry| matches!(entry, Entry::User(text) if text == "h"))
        );
    }

    #[test]
    fn a_preview_of_every_screen() {
        for (name, app) in scenarios() {
            println!("\n=== {name} ===");
            println!("{}", frame(&app, 92).plain());
        }
    }
}
