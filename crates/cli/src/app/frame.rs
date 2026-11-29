//! Layout: the state in, a full screen of toned, styled lines out.
//!
//! A frame is a pure function of `(state, width, height)` and is exactly
//! `height` rows tall, so the preview, the tests and the terminal all look
//! at the same rectangle. Every row carries its own style hint: the shell
//! owns the palette, the layout only says what a row *is*.

use openbutler_protocol::screen::{ScreenLine, Tone};
use unicode_width::UnicodeWidthStr;

use super::model::{App, Entry, Overlay, Screen, ToolState};

/// How one row is painted. Layout decides; the shell translates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellStyle {
    /// Body text.
    Normal,
    /// Metadata: durations, previews, hints, borders.
    Dim,
    /// The user's own words.
    Cyan,
    /// A tool call that completed.
    Green,
    /// A top or bottom bar row.
    Bar,
}

/// Where the terminal cursor belongs, relative to the frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cursor {
    pub row: usize,
    pub column: usize,
}

/// One rendered screen: the lines, how they are painted, and the cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub lines: Vec<ScreenLine>,
    pub styles: Vec<CellStyle>,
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

/// One row on its way into the frame.
type Row = (ScreenLine, CellStyle);

fn width_of(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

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

fn row(tone: Tone, text: impl Into<String>, style: CellStyle) -> Row {
    (ScreenLine::with(tone, text), style)
}

fn blank_row() -> Row {
    (ScreenLine::plain(String::new()), CellStyle::Normal)
}

/// Lay the state out for a terminal `width` by `height` cells.
pub fn frame(app: &App, width: usize, height: usize) -> Frame {
    let (mut lines, mut styles) = match app.screen {
        Screen::Sessions => sessions_frame(app, width, height),
        Screen::Chat => chat_frame(app, width, height),
    };
    lines.truncate(height);
    styles.truncate(height);
    while lines.len() < height {
        lines.push(ScreenLine::plain(String::new()));
        styles.push(CellStyle::Normal);
    }
    Frame {
        lines,
        styles,
        cursor: match app.screen {
            Screen::Sessions => None,
            Screen::Chat => chat_cursor(app, width, height),
        },
    }
}

/// The top bar: who we are on the left, what we run on the right.
fn header_row(app: &App, width: usize) -> Row {
    let left = format!(" openbutler  {}", app.chat.id);
    let right = format!(
        " {}   {}   {} client{}   {} ",
        app.status.model,
        app.status.effort,
        app.status.clients,
        if app.status.clients == 1 { "" } else { "s" },
        app.status.version
    );
    row(Tone::Info, join_ends(&left, &right, width), CellStyle::Bar)
}

/// The bottom hint row: state on the left, the queue on the right.
fn hint_row(app: &App, width: usize) -> Row {
    let left = if app.status.busy {
        " ✻ Working…  esc to interrupt ".to_owned()
    } else {
        " ? help   / commands   Ctrl+K sessions   Ctrl+C exit ".to_owned()
    };
    let right = if app.status.queued > 0 {
        format!(" {} queued ", app.status.queued)
    } else {
        String::new()
    };
    row(Tone::Info, join_ends(&left, &right, width), CellStyle::Bar)
}

fn chat_frame(app: &App, width: usize, height: usize) -> (Vec<ScreenLine>, Vec<CellStyle>) {
    let (composer_rows, _composer_styles, _) = match &app.overlay {
        Some(_) => (Vec::new(), Vec::new(), None),
        None => {
            let (rows, styles, caret) = composer_box(app, width);
            (rows, styles, caret)
        }
    };

    let reserved = 1 + composer_rows.len() + 1;
    let body = height.saturating_sub(reserved).max(1);

    let content: Vec<Row> = match &app.overlay {
        Some(Overlay::Approval(approval)) => approval_box(approval, width),
        Some(Overlay::Question(question)) => question_box(question, width),
        None => {
            let mut content: Vec<Row> = Vec::new();
            if app.welcome {
                content.extend(welcome_box(app, width));
            }
            for entry in &app.chat.entries {
                content.extend(entry_lines(entry, width));
            }
            content
        }
    };

    // The newest content sits directly above the composer: a conversation
    // grows upward, so the empty part stays at the top where the terminal
    // already is, never between the text and the composer.
    let skip = content.len().saturating_sub(body);
    let kept: Vec<Row> = content.into_iter().skip(skip).take(body).collect();
    let mut rows: Vec<Row> = vec![header_row(app, width)];
    let mut padded: Vec<Row> = Vec::with_capacity(body);
    while padded.len() + kept.len() < body {
        padded.push(blank_row());
    }
    padded.extend(kept);
    rows.extend(padded);
    rows.extend(composer_rows);
    rows.push(hint_row(app, width));

    split(rows)
}

/// Cursor position for a live composer, relative to the whole frame.
fn chat_cursor(app: &App, width: usize, height: usize) -> Option<Cursor> {
    if app.overlay.is_some() {
        return None;
    }
    let (_, composer_rows, _) = composer_box(app, width);
    let reserved = 1 + composer_rows.len() + 1;
    let body = height.saturating_sub(reserved).max(1);
    let (_, _, caret) = composer_box(app, width);
    let (row, column) = caret?;
    Some(Cursor {
        row: 1 + body + row,
        column,
    })
}

fn split(rows: Vec<Row>) -> (Vec<ScreenLine>, Vec<CellStyle>) {
    let mut lines = Vec::with_capacity(rows.len());
    let mut styles = Vec::with_capacity(rows.len());
    for (line, style) in rows {
        lines.push(line);
        styles.push(style);
    }
    (lines, styles)
}

fn welcome_box(app: &App, width: usize) -> Vec<Row> {
    // A framed panel, never wider than the screen needs.
    let box_width = width.min(74);
    let inset = (width - box_width) / 2;
    let pad = " ".repeat(inset);
    let inner = box_width.saturating_sub(2);
    let mut rows = vec![row(
        Tone::Plain,
        format!("{pad}{}", box_top(None, box_width)),
        CellStyle::Dim,
    )];
    for text in [
        String::new(),
        center("✻  Welcome to OpenButler", inner),
        String::new(),
        center(
            &format!("openbutlerd {} · {}", app.status.version, app.status.model),
            inner,
        ),
        String::new(),
        center("/help for help · Ctrl+K sessions · Ctrl+C exit", inner),
    ] {
        rows.push(row(
            Tone::Plain,
            format!("{pad}{}", box_row(&text, box_width)),
            CellStyle::Dim,
        ));
    }
    rows.push(row(
        Tone::Plain,
        format!("{pad}{}", box_bottom(box_width)),
        CellStyle::Dim,
    ));
    rows
}

fn entry_lines(entry: &Entry, width: usize) -> Vec<Row> {
    let gutter = 2;
    let body = width.saturating_sub(gutter).max(8);
    match entry {
        Entry::User(text) => wrap(text, body.saturating_sub(2))
            .into_iter()
            .enumerate()
            .map(|(index, line)| {
                let prefix = if index == 0 { "› " } else { "  " };
                row(Tone::Plain, format!("{prefix}{line}"), CellStyle::Cyan)
            })
            .collect(),
        Entry::Assistant(text) => wrap(text, body)
            .into_iter()
            .map(|line| row(Tone::Plain, format!("  {line}"), CellStyle::Normal))
            .collect(),
        Entry::Tool {
            name,
            call,
            preview,
            state,
            duration,
        } => {
            let mut rows = Vec::new();
            let suffix = match state {
                ToolState::Running => "   running".to_owned(),
                ToolState::Done if !duration.is_empty() => format!("   {duration}"),
                ToolState::Done => String::new(),
                ToolState::Failed => "   failed".to_owned(),
            };
            let head = format!("●  {name}({call}){suffix}");
            for (index, line) in wrap(&head, width).into_iter().enumerate() {
                if index == 0 {
                    rows.push(row(Tone::Plain, line, CellStyle::Green));
                } else {
                    rows.push(row(Tone::Plain, format!("    {line}"), CellStyle::Green));
                }
            }
            if !preview.is_empty() {
                let branch = "    ⎿  ";
                let room = width.saturating_sub(branch.len());
                for (index, line) in wrap(preview, room).into_iter().enumerate() {
                    if index == 0 {
                        rows.push(row(Tone::Plain, format!("{branch}{line}"), CellStyle::Dim));
                    } else {
                        rows.push(row(Tone::Plain, format!("       {line}"), CellStyle::Dim));
                    }
                }
            }
            rows
        }
        Entry::Notice { tone, text } => wrap(text, body.saturating_sub(2))
            .into_iter()
            .enumerate()
            .map(|(index, line)| {
                let prefix = if index == 0 { "!  " } else { "   " };
                row(*tone, format!("{prefix}{line}"), CellStyle::Dim)
            })
            .collect(),
        Entry::Done { summary } => vec![row(
            Tone::Plain,
            format!("✻  Worked for {summary}"),
            CellStyle::Dim,
        )],
    }
}

/// The composer, boxed: rows, styles, and the caret's (row, column) with
/// the row 1-based inside the box (1 = first text row).
fn composer_box(app: &App, width: usize) -> (Vec<Row>, Vec<CellStyle>, Option<(usize, usize)>) {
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
        for line in wrap(segment, room) {
            rows.push(format!(" {prompt}{line}"));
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
    let mut out = vec![row(
        Tone::Plain,
        box_top(Some("input"), width),
        CellStyle::Dim,
    )];
    let mut styles = vec![CellStyle::Dim];
    for line in rows {
        out.push(row(Tone::Plain, box_row(&line, width), CellStyle::Normal));
        styles.push(CellStyle::Normal);
    }
    out.push(row(Tone::Plain, box_bottom(width), CellStyle::Dim));
    styles.push(CellStyle::Dim);
    (out, styles, Some((caret_row, caret_col)))
}

fn approval_box(approval: &super::model::Approval, width: usize) -> Vec<Row> {
    let inner = width.saturating_sub(2);
    let body = inner.saturating_sub(4);
    let mut rows = vec![row(
        Tone::Plain,
        box_top(Some(&approval.tool), width),
        CellStyle::Cyan,
    )];
    let mut push = |text: String, style: CellStyle| rows.push(row(Tone::Plain, text, style));
    for line in wrap(&format!("$ {}", approval.command), body) {
        push(format!("  {line}"), CellStyle::Normal);
    }
    push(String::new(), CellStyle::Normal);
    push("  Do you want to proceed?".to_owned(), CellStyle::Normal);
    push(format!("  scope  {}", approval.scope), CellStyle::Dim);
    push(format!("  reason {}", approval.reason), CellStyle::Dim);
    push(String::new(), CellStyle::Normal);
    push("  ❯ 1. Yes".to_owned(), CellStyle::Green);
    for line in wrap(
        "2. Yes, and don't ask again for this command in this session",
        body,
    ) {
        push(format!("    {line}"), CellStyle::Normal);
    }
    for line in wrap(
        "3. No, and tell OpenButler what to do differently (esc)",
        body,
    ) {
        push(format!("    {line}"), CellStyle::Normal);
    }
    push(box_bottom(width), CellStyle::Dim);
    rows
}

fn question_box(question: &super::model::Question, width: usize) -> Vec<Row> {
    let mut rows = vec![row(
        Tone::Plain,
        box_top(Some("question"), width),
        CellStyle::Cyan,
    )];
    let mut push = |text: String, style: CellStyle| rows.push(row(Tone::Plain, text, style));
    for line in wrap(&question.prompt, width.saturating_sub(6)) {
        push(format!("  {line}"), CellStyle::Normal);
    }
    for (index, option) in question.options.iter().enumerate() {
        let pointer = if index == question.selected {
            "❯"
        } else {
            " "
        };
        let style = if index == question.selected {
            CellStyle::Green
        } else {
            CellStyle::Normal
        };
        push(format!("  {pointer} {}. {option}", index + 1), style);
    }
    let free = if question.free.is_empty() {
        "Type something.".to_owned()
    } else {
        question.free.clone()
    };
    push(format!("    {free}"), CellStyle::Dim);
    push(box_bottom(width), CellStyle::Dim);
    rows
}

fn sessions_frame(app: &App, width: usize, _height: usize) -> (Vec<ScreenLine>, Vec<CellStyle>) {
    let mut rows: Vec<Row> = Vec::new();
    let title = " openbutler  sessions";
    let meta = format!(" {} saved ", app.sessions.len());
    rows.push(row(
        Tone::Info,
        join_ends(title, &meta, width),
        CellStyle::Bar,
    ));
    rows.push(row(Tone::Plain, rule(width), CellStyle::Dim));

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
        rows.push(row(
            Tone::Plain,
            format!("{marker} {title}  {age}  {count}"),
            if selected {
                CellStyle::Cyan
            } else {
                CellStyle::Normal
            },
        ));
    }

    let hint = match app.sessions.get(app.selected) {
        Some(session) => format!(
            " ↑↓ move   Enter open {}   / filter   Esc back ",
            session.id
        ),
        None => " ↑↓ move   / filter   Esc back ".to_owned(),
    };
    rows.push(row(Tone::Plain, rule(width), CellStyle::Dim));
    rows.push(row(Tone::Info, join_ends(&hint, "", width), CellStyle::Bar));
    split(rows)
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
                assert_eq!(built.styles.len(), h, "{name} at {w}x{h}");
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
    fn the_transcript_sits_right_above_the_composer() {
        // A conversation grows upward: the newest row must touch the
        // composer, never leave a hole between the text and the input.
        let built = frame(&mock::app(), W, H);
        let composer = built
            .lines
            .iter()
            .position(|line| line.text.starts_with("╭─ input"))
            .expect("the composer box is drawn");
        assert!(composer > 0);
        assert!(
            !built.lines[composer - 1].text.trim().is_empty(),
            "a void sits between the transcript and the composer"
        );
        assert_eq!(built.styles[0], CellStyle::Bar);
        assert_eq!(built.styles[H - 1], CellStyle::Bar);
    }

    #[test]
    fn the_tool_result_is_dim_and_hangs_from_the_connector() {
        let built = frame(&mock::app(), W, H);
        let preview = built
            .lines
            .iter()
            .position(|line| line.text.starts_with("    ⎿  "))
            .expect("the preview hangs from the branch");
        assert_eq!(built.styles[preview], CellStyle::Dim);
        let tool = built
            .lines
            .iter()
            .position(|line| line.text.starts_with("●  Bash("))
            .expect("the tool line is drawn");
        assert_eq!(built.styles[tool], CellStyle::Green);
        let user = built
            .lines
            .iter()
            .position(|line| line.text.starts_with("› "))
            .expect("the user line is drawn");
        assert_eq!(built.styles[user], CellStyle::Cyan);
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
        let text = built.plain();
        assert!(!text.contains("─ input "), "{text}");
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
