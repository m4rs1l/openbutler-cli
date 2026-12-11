//! The `/` menu: matching composer commands and running them.

use opentui::prelude::*;

use super::*;
use crate::session::{Command, Entry, Tone};
use crate::theme::{ACCENT, ON_ACCENT, THEMES, palette};

/// One command the composer understands.
pub(crate) struct CommandSpec {
    pub(crate) name: &'static str,
    pub(crate) about: &'static str,
}

/// Every command, in the order the menu lists them. A command exists here only
/// if it does something: the list is the promise, not a wish.
pub(crate) const COMMANDS: &[CommandSpec] = &[
    CommandSpec {
        name: "/help",
        about: "keys and commands",
    },
    CommandSpec {
        name: "/new",
        about: "start a fresh chat",
    },
    CommandSpec {
        name: "/clear",
        about: "clear this screen",
    },
    CommandSpec {
        name: "/stop",
        about: "stop the running turn",
    },
    CommandSpec {
        name: "/compact",
        about: "compact this chat",
    },
    CommandSpec {
        name: "/theme",
        about: "dark, light, or the terminal's own",
    },
    CommandSpec {
        name: "/exit",
        about: "close this chat",
    },
    CommandSpec {
        name: "/thinking",
        about: "show or hide the reasoning",
    },
    CommandSpec {
        name: "/search",
        about: "search the host's index",
    },
];

/// The `/` menu: what was typed, what it matches, and which row is chosen.
pub(crate) struct SlashState {
    pub(crate) matches: Vec<&'static CommandSpec>,
    pub(crate) selected: usize,
}

impl Board {
    /// Rebuilds the `/` menu from what the composer holds. A command is the
    /// first word, and only while it is being typed: a line with a space after
    /// the name is already text.
    pub(crate) fn sync_slash(&mut self, app: &App) {
        let text = self.input.text();
        if text == self.slash_seen {
            return;
        }
        self.slash_seen = text.clone();
        let trimmed = text.trim_start();
        let first = trimmed.split_whitespace().next().unwrap_or("");
        let typing = trimmed.starts_with('/') && !trimmed.contains(char::is_whitespace);
        self.slash = if typing && !first.is_empty() {
            let matches: Vec<&'static CommandSpec> = COMMANDS
                .iter()
                .filter(|spec| spec.name.starts_with(first))
                .collect();
            if matches.is_empty() {
                None
            } else {
                Some(SlashState {
                    matches,
                    selected: 0,
                })
            }
        } else {
            None
        };
        self.paint_slash(app);
    }

    /// The `/` menu, drawn as legacy draws it: one row per command on a panel
    /// as wide as the composer, the chosen row on the accent bar with the
    /// prompt in front, the rest dim.
    pub(crate) fn paint_slash(&self, app: &App) {
        self.slash_menu.clear();
        let Some(state) = &self.slash else {
            self.slash_menu.visible(false);
            return;
        };
        self.slash_menu.visible(true);
        for (index, spec) in state.matches.iter().enumerate() {
            let picked = index == state.selected;
            let row = View::new(app).row();
            if picked {
                row.bg(ACCENT);
            }
            let spans = if picked {
                vec![
                    Span::raw("› ").fg(ON_ACCENT),
                    Span::raw(format!("{:<10}", spec.name)).fg(ON_ACCENT).bold(),
                    Span::raw(format!(" {}", spec.about)).fg(ON_ACCENT),
                ]
            } else {
                vec![
                    Span::raw("  ").dim(),
                    Span::raw(format!("{:<10}", spec.name)).dim(),
                    Span::raw(format!(" {}", spec.about)).dim(),
                ]
            };
            row.child(&Text::new(app, Content::from(spans)));
            self.slash_menu.child(&row);
        }
    }

    /// Moves the `/` menu's cursor, wrapping at both ends.
    pub(crate) fn move_slash(&mut self, app: &App, step: isize) {
        let Some(state) = &mut self.slash else {
            return;
        };
        let count = state.matches.len() as isize;
        if count == 0 {
            return;
        }
        state.selected = (state.selected as isize + step).rem_euclid(count) as usize;
        self.paint_slash(app);
    }

    /// The command the menu points at.
    pub(crate) fn slash_choice(&self) -> Option<&'static str> {
        let state = self.slash.as_ref()?;
        state.matches.get(state.selected).map(|spec| spec.name)
    }

    /// A line that starts with a slash is a command for this client, not text
    /// for the host. `None` means it handled the line without asking the host.
    pub(crate) fn slash(&mut self, app: &App, line: &str) -> Option<Command> {
        if !line.trim_start().starts_with('/') {
            return None;
        }
        self.run_command(app, line)
    }

    /// Runs one command by name.
    pub(crate) fn run_command(&mut self, app: &App, line: &str) -> Option<Command> {
        let name = line
            .trim()
            .trim_start_matches('/')
            .split_whitespace()
            .next()
            .unwrap_or("");
        let command = match name {
            "help" => {
                if self.run.approval.is_some() || self.run.question.is_some() {
                    self.place_local(
                        app,
                        Entry::Notice {
                            text: "answer the tool call first".to_owned(),
                            tone: Some(Tone::Warn),
                        },
                    );
                } else {
                    self.help = !self.help;
                    self.picker = None;
                }
                None
            }
            "new" => {
                self.picker = None;
                self.help = false;
                Some(Command::Attach { session: None })
            }
            // Dark, light, then whatever the terminal itself is set to.
            "theme" => {
                let next = {
                    let current = self.theme_name.borrow();
                    let index = THEMES
                        .iter()
                        .position(|name| *name == current.as_str())
                        .unwrap_or(0);
                    THEMES[(index + 1) % THEMES.len()]
                };
                *self.theme_name.borrow_mut() = next.to_owned();
                app.set_theme(palette(next));
                self.apply_theme(app);
                if let Some(save) = &self.save_theme {
                    save(next);
                }
                app.request_redraw();
                None
            }
            "stop" => Some(Command::Stop),
            "compact" => Some(Command::Compact),
            // Closing the surface is the client's own business: the host keeps
            // the chat, the window goes away.
            "exit" | "quit" => {
                app.quit();
                None
            }
            // A view setting, not a request: the reasoning is already here, and
            // this decides whether its body is on screen.
            "thinking" => {
                self.expand = !self.expand;
                self.rebuild(app);
                None
            }
            "search" => {
                self.open_search(app);
                None
            }
            "clear" => {
                self.messages.clear();
                self.rows.clear();
                self.locals.clear();
                None
            }
            other => {
                self.place_local(
                    app,
                    Entry::Notice {
                        text: format!("/{other} is not a command; /help lists them"),
                        tone: Some(Tone::Failure),
                    },
                );
                None
            }
        };
        self.refresh_overlay(app);
        command
    }
}
