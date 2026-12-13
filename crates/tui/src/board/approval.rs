//! The pending approval card.

use opentui::prelude::*;

use super::*;
use crate::input::input_preview;
use crate::session::Approval;
use crate::theme::{ACCENT, ON_ACCENT};

impl Board {
    /// A pending tool call, as legacy draws it: a bordered panel above the
    /// composer with a warning title, the command, why it asks, and the keys.
    pub(super) fn approval(&self, app: &App, approval: &Approval) {
        self.panel.add(
            &Text::new(app, "! approval required")
                .bold()
                .fg(app.theme().warning),
        );
        if let Some(command) = &approval.command {
            self.panel.add(&Text::new(app, format!("$ {command}")));
        }
        // Everything the tool was asked to do, folded to one line; Ctrl+O
        // opens it, the way legacy unfolds a long call.
        if let Some(input) = &approval.input
            && input
                .as_object()
                .is_some_and(|map| map.len() > 1 || !map.contains_key("command"))
        {
            let body = input_preview(input, self.expand);
            self.panel.add(&Text::new(app, format!("  {body}")).dim());
        }
        if let Some(reason) = &approval.reason {
            self.panel.add(&Text::new(app, reason.clone()).dim());
        }
        // Two answers, on a selection bar that ←→ moves and Enter takes.
        let row = View::new(app).row();
        for (index, label) in ["1. allow", "2. deny"].iter().enumerate() {
            let picked = index == self.approve_at;
            let cell = View::new(app).padding_x(1);
            if picked {
                cell.bg(ACCENT);
            }
            let span = if picked {
                Span::raw(*label).fg(ON_ACCENT).bold()
            } else {
                Span::raw(*label).dim()
            };
            cell.child(&Text::new(app, Content::from(span)));
            row.child(&cell);
        }
        self.panel.add(&row);
    }
}
