//! The search modal: query in, hits out, one request per burst.

use super::*;
use opentui::prelude::*;

/// The search modal: the query being typed, what came back, and when it last
/// changed, so one keystroke burst makes one request.
pub(crate) struct SearchState {
    pub(crate) query: String,
    pub(crate) asked: String,
    pub(crate) lines: Vec<String>,
    pub(crate) total: i64,
    pub(crate) pending: bool,
    pub(crate) changed: std::time::Instant,
}

impl Board {
    /// Opens the search modal with the composer's words as the first query.
    pub(crate) fn open_search(&mut self, app: &App) {
        let query = self.input.text().trim().to_owned();
        self.search_input.set_value(query.clone());
        self.search_stage.visible(true);
        self.search = Some(SearchState {
            asked: String::new(),
            query,
            lines: Vec::new(),
            total: 0,
            pending: false,
            changed: std::time::Instant::now(),
        });
        self.input.set_text("");
        self.search_input.focus();
        self.draw_search(app);
    }

    /// Closes the modal and hands the keyboard back to the composer.
    pub(crate) fn close_search(&mut self) {
        self.search = None;
        self.search_stage.visible(false);
        self.input.focus();
    }

    /// Paints what the modal shows: the host's rows, or what it is waiting on.
    ///
    /// The host words a whole screen, header and footer included, because its
    /// own pager shows it that way. A modal has its own title and its own
    /// count, so those two lines are dropped here rather than shown twice.
    pub(crate) fn draw_search(&self, app: &App) {
        let _ = app;
        let Some(search) = &self.search else {
            return;
        };
        let body = if search.lines.is_empty() {
            if search.pending || !search.asked.is_empty() {
                "searching…".to_owned()
            } else {
                "type to search".to_owned()
            }
        } else {
            let mut rows: Vec<&str> = search
                .lines
                .iter()
                .map(String::as_str)
                // `Search "…" · 9 matches · relaxed · 3 ms`
                .filter(|line| !line.starts_with("Search \""))
                // `searched disk, free`
                .filter(|line| !line.starts_with("searched "))
                .collect();
            if rows.is_empty() {
                "nothing matched".to_owned()
            } else {
                let count = if search.total == 0 {
                    rows.len() as i64
                } else {
                    search.total
                };
                rows.truncate(SEARCH_ROWS);
                format!("{count} matches\n\n{}", rows.join("\n"))
            }
        };
        self.search_hits.set_text(body);
    }

    /// Sends one query per quiet period while the modal is open.
    pub fn ask_search(&mut self, app: &App) {
        let Some(search) = &mut self.search else {
            return;
        };
        let query = self.search_input.value().trim().to_owned();
        if query != search.query {
            search.query = query;
            search.changed = std::time::Instant::now();
            return;
        }
        if query.is_empty() || query == search.asked || search.pending {
            return;
        }
        if search.changed.elapsed() < std::time::Duration::from_millis(150) {
            return;
        }
        search.asked = query.clone();
        search.pending = true;
        self.ask = Some(query);
        self.draw_search(app);
    }

    /// The query the tick must hand to the host, once.
    pub fn take_search(&mut self) -> Option<String> {
        self.ask.take()
    }
}
