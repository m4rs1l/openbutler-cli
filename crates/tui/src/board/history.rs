//! Composer history, recall and folded pastes.

use super::*;
use opentui::prelude::*;

impl Board {
    /// Walks the lines already sent, the way a shell does: up goes back,
    /// down comes forward, and the draft comes back at the end.
    pub(crate) fn recall(&mut self, app: &App, step: isize) {
        if self.history.is_empty() {
            return;
        }
        let next = match (self.recall, step) {
            (None, 1) => {
                self.draft = self.input.text();
                Some(self.history.len() - 1)
            }
            (Some(index), 1) if index > 0 => Some(index - 1),
            (Some(index), -1) if index + 1 < self.history.len() => Some(index + 1),
            (Some(_), -1) => None,
            (Some(index), _) => Some(index),
            (None, _) => None,
        };
        self.recall = next;
        let value = match next {
            Some(index) => self.history[index].clone(),
            None => std::mem::take(&mut self.draft),
        };
        self.input.set_text(value);
        self.sync_slash(app);
    }

    /// Remembers a line that went to the host.
    pub(crate) fn remember(&mut self, line: &str) {
        if line.is_empty() {
            return;
        }
        self.history.push(line.to_owned());
        self.recall = None;
        self.draft.clear();
    }

    /// A paste too long for the composer becomes a marker; the text is kept and
    /// put back when the line is sent. Legacy folds big pastes the same way, so
    /// a pasted log never buries the line being typed.
    pub(crate) fn fold_paste(&mut self, text: &str) -> Option<String> {
        let count = text.chars().count();
        if count <= PASTE_INLINE {
            return None;
        }
        self.pastes.push(text.to_owned());
        Some(format!("[pasted #{} · {} chars]", self.pastes.len(), count))
    }

    /// Puts folded pastes back into the line the host is about to receive.
    pub(crate) fn expand_pastes(&self, line: &str) -> String {
        let mut out = line.to_owned();
        for (index, text) in self.pastes.iter().enumerate() {
            let marker = format!("[pasted #{} · {} chars]", index + 1, text.chars().count());
            out = out.replace(&marker, text);
        }
        out
    }

    /// Remembers a turn the operator wrote while the host was busy, so the card
    /// can show the words instead of a bare count.
    pub(crate) fn note_queued(&mut self, line: &str) {
        if self.queued_previews.len() < 8 {
            self.queued_previews.push(line.to_owned());
        }
    }
}
