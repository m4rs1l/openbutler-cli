//! Transient notices: raised, shown, expired.

use std::time::Instant;

use opentui::prelude::*;

use super::*;
use crate::session::Tone;
use crate::theme::SURFACE;

impl Board {
    /// Raises a notification in the top-right corner: a title, a description,
    /// and a top rule in the tone's colour. It is a component, not a log line:
    /// the transcript keeps the conversation, not the client's troubles.
    pub fn notify(&mut self, app: &App, title: &str, body: &str, tone: Tone) {
        let theme = app.theme();
        let color = match tone {
            Tone::Failure => theme.error,
            Tone::Warn => theme.warning,
            Tone::Info => theme.accent,
        };
        let card = View::new(app)
            .border(BorderStyle::Single)
            .border_sides(Sides::TOP)
            .border_color(color)
            .bg(SURFACE)
            .padding_x(1)
            .width(Length::Cells(44.0));
        card.child(&Text::new(app, title.to_owned()).bold());
        if !body.trim().is_empty() {
            card.child(&Text::new(app, body.to_owned()).dim());
        }
        self.notice_stack.child(&card);
        let mut notices = self.notices.borrow_mut();
        notices.push((card, Instant::now()));
        // Three at a time is a corner, not a wall.
        while notices.len() > 3 {
            let (old, _) = notices.remove(0);
            old.visible(false);
        }
    }

    /// Takes down the notices that have had their say.
    pub fn expire_notices(&mut self) {
        let mut notices = self.notices.borrow_mut();
        notices.retain(|(card, born)| {
            if born.elapsed() > NOTICE_LIFE {
                card.visible(false);
                false
            } else {
                true
            }
        });
    }
}
