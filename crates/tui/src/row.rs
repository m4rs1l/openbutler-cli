//! One transcript block: the widget it is drawn with, the text it
//! currently holds, and the dimming it was born with.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opentui::prelude::*;

use crate::session::Entry;
use crate::theme::markdown_colors;
use crate::{content_of, text_of_entry};

/// What a transcript row draws: styled text, or markdown for an answer.
#[derive(Clone)]
pub(crate) enum Body {
    Text(Text),
    Markdown(Markdown),
}

/// One transcript block: the widget it is drawn with, the text it currently
/// holds, and the dimming it was born with so the veil can be lifted exactly.
///
/// The block is wrapped in its own view because legacy puts one blank row after
/// every entry; without it the transcript reads as one dense log.
#[derive(Clone)]
pub(crate) struct Row {
    /// The block itself, carrying the blank row after it.
    pub(crate) view: View,
    pub(crate) body: RefCell<Body>,
    pub(crate) text: Rc<RefCell<String>>,
    pub(crate) dim: bool,
    /// Whether this one row is open, apart from the global setting Ctrl+O
    /// flips: legacy opens the row under the pointer, not the whole chat.
    pub(crate) open: Cell<bool>,
    /// The entry it was built from, kept current with every streamed delta so a
    /// rebuild draws what is actually on screen, not the first fragment.
    pub(crate) entry: RefCell<Entry>,
}

impl Row {
    /// Grows the row with a streamed delta. An answer keeps its markdown, so a
    /// list that arrives token by token is re-rendered as one list instead of a
    /// wall of asterisks.
    ///
    /// The delta lands in the entry too: a later rebuild (Ctrl+O, `/thinking`)
    /// draws from the entry, and one that still held only the first fragment
    /// would throw the rest of the answer away.
    pub(crate) fn grow(&self, delta: &str, visible: bool) {
        let mut text = self.text.borrow_mut();
        text.push_str(delta);
        if let Entry::Assistant { text: held } | Entry::Reasoning { text: held, .. } =
            &mut *self.entry.borrow_mut()
        {
            held.push_str(delta);
        }
        if !visible {
            return;
        }
        match &*self.body.borrow() {
            Body::Markdown(markdown) => {
                markdown.set_markdown(text.clone()).streaming(true);
            }
            Body::Text(text_widget) => {
                text_widget.set_text(text.clone());
            }
        }
    }

    /// Replaces the row's content with a finished entry.
    pub(crate) fn set(&self, entry: &Entry, expanded: bool) {
        let text = text_of_entry(entry);
        *self.text.borrow_mut() = text.clone();
        *self.entry.borrow_mut() = entry.clone();
        match &*self.body.borrow() {
            Body::Markdown(markdown) => {
                markdown.set_markdown(text).streaming(false);
            }
            Body::Text(text_widget) => {
                text_widget.set_text(content_of(entry, expanded));
            }
        }
    }

    /// Dims the row while a popup is over it, and puts back exactly the
    /// dimming it was born with when the popup closes.
    pub(crate) fn shade(&self, app: &App, veiled: bool) {
        let dark = veiled || self.dim;
        match &*self.body.borrow() {
            Body::Text(text) => {
                if dark {
                    text.dim();
                } else {
                    text.attributes(Attributes::NONE);
                }
            }
            Body::Markdown(markdown) => {
                markdown.colors(markdown_colors(app, dark));
            }
        }
    }
}
