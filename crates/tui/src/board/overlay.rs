//! The popup overlays: picker, question, approval chrome and help.

use opentui::prelude::*;

use super::*;
use crate::render::{footer_for, meta_for, preview, when_of};
use crate::session::{Question, SavedSession};
use crate::theme::{ACCENT, ON_ACCENT};

impl Board {
    /// Paints whatever the surface is asking right now. A popup owns the middle
    /// of the screen and veils the chat behind it; a pending tool call or
    /// question is a panel above the composer, exactly where legacy puts it.
    /// One writer per kind, so two overlays can never both own the box.
    pub(crate) fn refresh_overlay(&self, app: &App) {
        self.overlay.clear();
        let popup = if self.picker.is_some() {
            self.picker_body(app);
            true
        } else if self.help {
            self.help_body(app);
            true
        } else {
            false
        };
        self.stage.visible(popup);
        self.veil(app, popup);

        self.panel.clear();
        let shown = if let Some(approval) = &self.run.approval {
            self.approval(app, approval);
            true
        } else if let Some(question) = &self.run.question {
            self.question(app, question);
            true
        } else {
            false
        };
        self.panel.visible(shown);

        // The queue card: turns written while the model was still working.
        if self.run.queued > 0 {
            let mut line = format!("≡ {} queued", self.run.queued);
            if !self.queued_previews.is_empty() {
                let shown: Vec<String> = self
                    .queued_previews
                    .iter()
                    .take(2)
                    .map(|text| preview(text))
                    .collect();
                line.push_str(" · ");
                line.push_str(&shown.join(" · "));
                let rest = self.queued_previews.len().saturating_sub(shown.len());
                if rest > 0 {
                    line.push_str(&format!(" · +{rest} more"));
                }
            }
            line.push_str(" · sends on the next gap");
            self.queue_text.set_text(line);
            self.queue_card.visible(true);
        } else {
            self.queue_card.visible(false);
        }

        self.footer_left.set_text(footer_for(&self.run));
        self.footer_right.set_text(meta_for(self.head.as_ref()));
    }

    /// A question is a panel above the composer: the question in bold, the
    /// options numbered, and the composer still there to take a free answer.
    pub(crate) fn question(&self, app: &App, question: &Question) {
        self.panel
            .add(&Text::new(app, question.text.clone()).bold());
        for (position, option) in question.options.iter().enumerate() {
            // The chosen option rides the accent bar, as in every legacy list.
            let picked = position == self.answer_at;
            let row = View::new(app).row().padding_x(1);
            if picked {
                row.bg(ACCENT);
            }
            let line = format!("{}. {option}", position + 1);
            let span = if picked {
                Span::raw(line).fg(ON_ACCENT).bold()
            } else {
                Span::raw(line)
            };
            row.child(&Text::new(app, Content::from(span)));
            self.panel.child(&row);
        }
        if question.options.is_empty() {
            self.panel
                .add(&Text::new(app, "type an answer below, Enter to send").dim());
        }
    }

    /// The popup frame, as legacy draws it: a bold title, one blank row, the
    /// body, one blank row, and a dim hint. No border; the flat panel is what
    /// separates it from the chat behind.
    pub(crate) fn popup_title(&self, app: &App, title: String) {
        self.overlay.add(&Text::new(app, title).bold());
        self.overlay.add(&Text::new(app, " "));
    }

    pub(crate) fn popup_hint(&self, app: &App, hint: &str) {
        self.overlay.add(&Text::new(app, " "));
        self.overlay.add(&Text::new(app, hint.to_owned()).dim());
    }

    pub(crate) fn picker_body(&self, app: &App) {
        let chats = self.filtered();
        self.popup_title(app, format!("chats · {}", chats.len()));
        let selected = self.picker.unwrap_or(0);

        // One row for a fresh chat, then the list. The window keeps the
        // selection in view, so twenty chats never make a panel taller than the
        // screen.
        let rows = chats.len() + 1;
        let start = selected
            .saturating_sub(PICKER_ROWS / 2)
            .min(rows.saturating_sub(PICKER_ROWS));
        if start > 0 {
            self.overlay
                .add(&Text::new(app, format!("{start} earlier")).dim());
        }
        for row in start..(start + PICKER_ROWS).min(rows) {
            let picked = row == selected;
            let item = View::new(app).column().padding_x(1);
            if picked {
                item.bg(ACCENT);
            }
            let marker = if picked { "› " } else { "  " };
            if row == 0 {
                let name = format!("{marker}New chat");
                let name = if picked {
                    Span::raw(name).fg(ON_ACCENT).bold()
                } else {
                    Span::raw(name)
                };
                item.child(&Text::new(app, Content::from(name)));
                let line = "   start a blank conversation";
                let line = if picked {
                    Span::raw(line).fg(ON_ACCENT)
                } else {
                    Span::raw(line).dim()
                };
                item.child(&Text::new(app, Content::from(line)));
                self.overlay.child(&item);
                continue;
            }
            let Some(session) = chats.get(row - 1) else {
                continue;
            };
            let current = self.head.as_ref().is_some_and(|head| head.id == session.id);
            let marks = match (session.running, current) {
                (true, true) => "  · running · current",
                (true, false) => "  · running",
                (false, true) => "  · current",
                (false, false) => "",
            };
            let name = format!("{marker}{}{marks}", session.title);
            let name = if picked {
                Span::raw(name).fg(ON_ACCENT).bold()
            } else {
                Span::raw(name)
            };
            item.child(&Text::new(app, Content::from(name)));
            let preview = session.preview.trim();
            let when = when_of(&session.updated_at);
            let line = if preview.is_empty() {
                format!("   {when}")
            } else {
                format!("   {preview} · {when}")
            };
            let line = if picked {
                Span::raw(line).fg(ON_ACCENT)
            } else {
                Span::raw(line).dim()
            };
            item.child(&Text::new(app, Content::from(line)));
            self.overlay.child(&item);
        }
        if rows > start + PICKER_ROWS {
            self.overlay
                .add(&Text::new(app, format!("{} more", rows - start - PICKER_ROWS)).dim());
        }
        self.popup_hint(app, "↑↓ select · type to search · Enter open · Esc close");
    }

    pub(crate) fn help_body(&self, app: &App) {
        self.popup_title(app, "keys".to_owned());
        for line in [
            "Enter       send the line",
            "Ctrl+C      clear the line, or quit when it is empty",
            "Esc         stop the running turn",
            "Ctrl+K      switch chat",
            "1 / 2       allow or deny a tool call",
            "/help       this list",
            "/new        start a fresh chat",
            "/clear      clear this screen",
            "/stop       stop the running turn",
            "/compact    compact this chat",
            "/search     search the host's index",
            "/thinking   show or hide the reasoning",
            "/theme      dark, light, or the terminal's own",
            "/exit       close this chat",
        ] {
            self.overlay.add(&Text::new(app, format!("  {line}")));
        }
        self.popup_hint(app, "Esc closes this");
    }

    /// Opens or closes the chat picker. A pending tool call owns the screen
    /// until it is answered, so no popup opens over it.
    pub(crate) fn toggle_picker(&mut self, app: &App) {
        if self.run.approval.is_some() || self.run.question.is_some() {
            return;
        }
        self.picker = match self.picker {
            Some(_) => None,
            None => Some(0),
        };
        self.help = false;
        self.refresh_overlay(app);
    }

    /// Moves the picker's cursor, wrapping at both ends.
    /// The chats the search in the composer still matches.
    pub(crate) fn filtered(&self) -> Vec<&SavedSession> {
        let query = self.input.text().trim().to_lowercase();
        self.saved
            .iter()
            .filter(|session| {
                query.is_empty()
                    || format!("{} {}", session.title, session.preview)
                        .to_lowercase()
                        .contains(&query)
            })
            .collect()
    }

    /// Moves the picker's cursor over "new chat" and the filtered list,
    /// wrapping at both ends.
    pub(crate) fn move_picker(&mut self, app: &App, step: isize) {
        let Some(selected) = self.picker else {
            return;
        };
        let count = (self.filtered().len() + 1) as isize;
        let next = (selected as isize + step).rem_euclid(count);
        self.picker = Some(next as usize);
        self.refresh_overlay(app);
    }

    /// What Enter in the picker does: `Some(None)` starts a fresh chat,
    /// `Some(Some(id))` opens that one, `None` is a picker that is not open.
    pub(crate) fn chosen(&self) -> Option<Option<String>> {
        let index = self.picker?;
        if index == 0 {
            return Some(None);
        }
        let chats = self.filtered();
        chats.get(index - 1).map(|session| Some(session.id.clone()))
    }
}
