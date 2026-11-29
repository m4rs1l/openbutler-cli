//! The terminal loop: raw mode, the whole screen, keys in and frames out.
//! It owns the terminal; it holds no state of its own.

use std::io::{self, IsTerminal};
use std::time::Duration;

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use openbutler_protocol::screen::Tone;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::CliError;

use super::model::{App, Intent};
use super::{frame, mock};

/// The refusal when stdout is not a terminal: the bare command never
/// opens a terminal on a pipe or in CI.
pub const TTY_REFUSAL: &str =
    "openbutler needs an interactive terminal. Run it from a real terminal.";

/// Runs the interactive session until the user quits.
pub async fn run() -> Result<(), CliError> {
    if !std::io::stdout().is_terminal() {
        return Err(CliError::Answer(TTY_REFUSAL.to_owned()));
    }
    let mut app = mock::app();
    enable_raw_mode().map_err(io_fault)?;
    execute!(std::io::stdout(), EnterAlternateScreen).map_err(io_fault)?;
    let outcome = run_loop(&mut app).await;
    // The terminal is restored on every path, a failure included.
    let _ = disable_raw_mode();
    let _ = execute!(std::io::stdout(), LeaveAlternateScreen);
    outcome
}

fn io_fault(error: io::Error) -> CliError {
    CliError::Backend(format!("terminal: {error}"))
}

async fn run_loop(app: &mut App) -> Result<(), CliError> {
    let mut terminal = Terminal::new(CrosstermBackend::new(std::io::stdout())).map_err(io_fault)?;
    loop {
        terminal.draw(|frame| draw(frame, app)).map_err(io_fault)?;
        if app.quit {
            return Ok(());
        }
        // Keys first: a short poll keeps the surface responsive without a
        // busy loop; the daemon lane joins here later.
        if !event::poll(Duration::from_millis(120)).map_err(io_fault)? {
            continue;
        }
        let Event::Key(key) = event::read().map_err(io_fault)? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        let Some(intent) = map_key(key) else {
            continue;
        };
        let was_busy = app.status.busy;
        app.apply(intent);
        // While the surface is a mock, a submitted turn answers itself.
        if !was_busy && app.status.busy {
            mock::answer(app);
        }
    }
}

fn draw(term: &mut ratatui::Frame<'_>, app: &App) {
    let area = term.area();
    let built = frame::frame(app, area.width as usize, area.height as usize);
    let lines: Vec<Line<'_>> = built
        .lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let style = built
                .styles
                .get(index)
                .copied()
                .unwrap_or(frame::CellStyle::Normal);
            Line::from(Span::styled(line.text.clone(), paint(style, line.tone)))
        })
        .collect();
    term.render_widget(Paragraph::new(lines), area);
    if let Some(cursor) = built.cursor {
        let column = u16::try_from(cursor.column).unwrap_or(0);
        let row = u16::try_from(cursor.row).unwrap_or(0);
        if column < area.width && row < area.height {
            term.set_cursor_position((area.x + column, area.y + row));
        }
    }
}

/// One row's palette: the layout says what it is, the shell decides the
/// colours. A semantic tone wins over the row's base style.
fn paint(style: frame::CellStyle, tone: Tone) -> Style {
    let base = match style {
        frame::CellStyle::Normal => Style::default(),
        frame::CellStyle::Dim => Style::default().dim(),
        frame::CellStyle::Cyan => Style::default().fg(Color::Cyan),
        frame::CellStyle::Green => Style::default().fg(Color::Green),
        frame::CellStyle::Bar => Style::default().bg(Color::DarkGray).fg(Color::White),
    };
    if style == frame::CellStyle::Bar {
        return base;
    }
    match tone {
        Tone::Plain => base,
        Tone::Info => Style::default().fg(Color::Cyan),
        Tone::Success => Style::default().fg(Color::Green),
        Tone::Warn => Style::default().fg(Color::Yellow),
        Tone::Failure => Style::default().fg(Color::Red),
    }
}

fn map_key(key: KeyEvent) -> Option<Intent> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => Some(Intent::Newline),
        KeyCode::Enter => Some(Intent::Submit),
        KeyCode::Char('j') if ctrl => Some(Intent::Newline),
        KeyCode::Char('c') if ctrl => Some(Intent::Interrupt),
        KeyCode::Char('q') if ctrl => Some(Intent::Quit),
        KeyCode::Char('k') if ctrl => Some(Intent::Sessions),
        KeyCode::Char('o') if ctrl => Some(Intent::ToggleTools),
        KeyCode::Esc => Some(Intent::Cancel),
        KeyCode::Up => Some(Intent::Up),
        KeyCode::Down => Some(Intent::Down),
        KeyCode::Backspace => Some(Intent::Backspace),
        KeyCode::Char(character) if !ctrl => Some(Intent::Char(character)),
        _ => None,
    }
}
