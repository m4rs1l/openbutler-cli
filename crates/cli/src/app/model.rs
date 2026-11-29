//! The interactive state machine: what the screen is, what the composer
//! holds, which overlay is open. Every transition is a pure function of
//! `(state, intent)` so it can be driven without a terminal.

use openbutler_protocol::screen::Tone;

/// Which screen owns the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Sessions,
    Chat,
}

/// One saved session, as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    pub id: String,
    pub title: String,
    pub age: String,
    pub entries: usize,
}

/// One line of the transcript, as the chat shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// What the user asked.
    User(String),
    /// What the model answered (markdown arrives later).
    Assistant(String),
    /// A tool call: one line collapsed, a preview under it.
    Tool {
        name: String,
        call: String,
        preview: String,
        state: ToolState,
        duration: String,
    },
    /// A notice from the host.
    Notice { tone: Tone, text: String },
    /// The end of a turn.
    Done { summary: String },
}

/// Where a tool call stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    Running,
    Done,
    Failed,
}

/// The open conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chat {
    pub id: String,
    pub model: String,
    pub entries: Vec<Entry>,
}

/// The one-line composer under the transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Composer {
    pub text: String,
    pub cursor: usize,
}

impl Composer {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            cursor: 0,
        }
    }

    /// Insert one character at the cursor.
    pub fn insert(&mut self, character: char) {
        let at = self.cursor.min(self.text.len());
        self.text.insert(at, character);
        self.cursor = at + character.len_utf8();
    }

    /// Delete the character before the cursor.
    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let mut start = self.cursor - 1;
        while start > 0 && !self.text.is_char_boundary(start) {
            start -= 1;
        }
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    /// Take the text out, leaving an empty composer.
    pub fn take(&mut self) -> String {
        self.cursor = 0;
        std::mem::take(&mut self.text)
    }

    pub fn is_empty(&self) -> bool {
        self.text.trim().is_empty()
    }
}

impl Default for Composer {
    fn default() -> Self {
        Self::new()
    }
}

/// The status strip under the composer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub model: String,
    pub effort: String,
    pub clients: usize,
    pub queued: usize,
    pub busy: bool,
    pub version: String,
    /// `? for shortcuts` is printed only when nothing else owns the row.
    pub hint: bool,
}

/// A modal that takes the keyboard until it closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Overlay {
    Approval(Approval),
    Question(Question),
}

/// A tool call waiting for a decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    pub tool: String,
    pub command: String,
    pub scope: String,
    pub reason: String,
}

/// A question the agent asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub prompt: String,
    pub options: Vec<String>,
    pub selected: usize,
    pub free: String,
}

/// One keyboard intent; the terminal maps keys to these and nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    Up,
    Down,
    Submit,
    Newline,
    Cancel,
    Char(char),
    Backspace,
    Interrupt,
    ToggleTools,
    Sessions,
    Digit(usize),
    Quit,
}

/// The whole interactive state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    pub screen: Screen,
    pub sessions: Vec<SessionRow>,
    pub selected: usize,
    pub chat: Chat,
    pub composer: Composer,
    pub status: Status,
    pub overlay: Option<Overlay>,
    pub quit: bool,
    /// Welcome box: shown until the first turn starts.
    pub welcome: bool,
}

impl App {
    /// The state the interactive command starts in.
    pub fn new(sessions: Vec<SessionRow>, chat: Chat, status: Status) -> Self {
        Self {
            screen: Screen::Chat,
            sessions,
            selected: 0,
            chat,
            composer: Composer::new(),
            status,
            overlay: None,
            quit: false,
            welcome: true,
        }
    }

    /// Apply one intent. Pure: no I/O, no clock, no terminal.
    pub fn apply(&mut self, intent: Intent) {
        if self.overlay.is_some() {
            self.apply_overlay(intent);
            return;
        }
        match intent {
            Intent::Quit => self.quit = true,
            Intent::Interrupt => {
                if self.status.busy {
                    self.status.busy = false;
                } else if self.composer.is_empty() {
                    self.quit = true;
                } else {
                    self.composer = Composer::new();
                }
            }
            Intent::Char(character) => match self.screen {
                Screen::Chat => self.composer.insert(character),
                Screen::Sessions => {}
            },
            Intent::Backspace => {
                if self.screen == Screen::Chat {
                    self.composer.backspace();
                }
            }
            Intent::Newline => {
                if self.screen == Screen::Chat {
                    self.composer.insert('\n');
                }
            }
            Intent::Up => self.move_selection(-1),
            Intent::Down => self.move_selection(1),
            Intent::Submit => self.submit(),
            Intent::Sessions => {
                self.screen = match self.screen {
                    Screen::Chat => Screen::Sessions,
                    Screen::Sessions => Screen::Chat,
                };
            }
            Intent::ToggleTools => {}
            Intent::Cancel => {
                if self.screen == Screen::Sessions {
                    self.screen = Screen::Chat;
                }
            }
            Intent::Digit(_) => {}
        }
    }

    fn apply_overlay(&mut self, intent: Intent) {
        match (&mut self.overlay, intent) {
            (_, Intent::Cancel) | (_, Intent::Quit) => self.overlay = None,
            (Some(Overlay::Question(question)), Intent::Up) => {
                question.selected = question.selected.saturating_sub(1);
            }
            (Some(Overlay::Question(question)), Intent::Down) => {
                if question.selected + 1 < question.options.len() {
                    question.selected += 1;
                }
            }
            (Some(Overlay::Question(question)), Intent::Char(character)) => {
                question.free.push(character);
            }
            (Some(Overlay::Question(question)), Intent::Backspace) => {
                question.free.pop();
            }
            (Some(Overlay::Question(_)), Intent::Digit(index)) => {
                self.overlay = None;
                self.chat.entries.push(Entry::Notice {
                    tone: Tone::Info,
                    text: format!("answer {index}"),
                });
            }
            (Some(Overlay::Question(_)), Intent::Submit) => self.overlay = None,
            (Some(Overlay::Approval(_)), Intent::Char(character)) => {
                let decision = match character {
                    'y' | 'Y' | '1' => Some("allowed once"),
                    'a' | 'A' | '2' => Some("allowed for this turn"),
                    'n' | 'N' | '3' => Some("denied"),
                    _ => None,
                };
                if let Some(decision) = decision {
                    self.overlay = None;
                    self.chat.entries.push(Entry::Notice {
                        tone: Tone::Info,
                        text: decision.to_owned(),
                    });
                }
            }
            _ => {}
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if self.screen != Screen::Sessions {
            return;
        }
        let last = self.sessions.len().saturating_sub(1);
        let next = self.selected as isize + delta;
        self.selected = next.clamp(0, last as isize) as usize;
    }

    fn submit(&mut self) {
        match self.screen {
            Screen::Sessions => {
                self.screen = Screen::Chat;
            }
            Screen::Chat => {
                if self.composer.is_empty() || self.status.busy {
                    return;
                }
                let text = self.composer.take();
                self.welcome = false;
                self.chat.entries.push(Entry::User(text));
                self.status.busy = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> App {
        App::new(
            Vec::new(),
            Chat {
                id: "ses-TESTTESTA".to_owned(),
                model: "gpt-4o".to_owned(),
                entries: Vec::new(),
            },
            Status {
                model: "gpt-4o".to_owned(),
                effort: "medium".to_owned(),
                clients: 1,
                queued: 0,
                busy: false,
                version: "0.0.9".to_owned(),
                hint: true,
            },
        )
    }

    #[test]
    fn ctrl_c_on_an_empty_composer_quits() {
        let mut app = app();
        app.apply(Intent::Interrupt);
        assert!(app.quit);
    }

    #[test]
    fn ctrl_c_with_text_clears_the_composer_first() {
        let mut app = app();
        app.apply(Intent::Char('h'));
        app.apply(Intent::Interrupt);
        assert!(!app.quit);
        assert!(app.composer.is_empty());
        app.apply(Intent::Interrupt);
        assert!(app.quit);
    }

    #[test]
    fn ctrl_c_during_a_turn_stops_it_without_quitting() {
        let mut app = app();
        app.apply(Intent::Char('h'));
        app.apply(Intent::Submit);
        assert!(app.status.busy);
        app.apply(Intent::Interrupt);
        assert!(!app.quit);
        assert!(!app.status.busy);
    }

    #[test]
    fn typing_moves_the_byte_cursor() {
        let mut app = app();
        for character in "abc".chars() {
            app.apply(Intent::Char(character));
        }
        assert_eq!(app.composer.text, "abc");
        assert_eq!(app.composer.cursor, 3);
        app.apply(Intent::Backspace);
        assert_eq!(app.composer.text, "ab");
        assert_eq!(app.composer.cursor, 2);
    }
}
