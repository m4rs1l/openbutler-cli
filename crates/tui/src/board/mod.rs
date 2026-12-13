//! The board: the whole screen minus the wiring. Draw state and
//! the methods that place, veil and rebuild rows live here; the
//! overlays, search, slash menu, history, notices and approval card
//! are `impl Board` blocks in the submodules.

mod approval;
mod history;
mod notify;
mod overlay;
mod search;
mod slash;

use search::SearchState;
use slash::SlashState;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use opentui::prelude::*;

use crate::ThemeSaver;
use crate::render::{
    PULSE, content_of, footer_for, hairline_for, headline_for, is_dim, meta_for, text_of_entry,
};
use crate::row::{Body, Row};
use crate::session::{Change, Entry, Head, RunView, SavedSession, Stream, Tone};
use crate::theme::{ACCENT, SURFACE, markdown_colors};

/// How wide a popup may grow. Fixed like legacy's: a panel wider than this
/// reads as a page, not as a popup.
const PANEL_MAX: i32 = 72;

/// How many chats the picker shows at once.
const PICKER_ROWS: usize = 10;

/// A paste longer than this is folded: the composer is for a line, not a log.
const PASTE_INLINE: usize = 1_200;

/// How long a notification stays before it takes itself down.
const NOTICE_LIFE: Duration = Duration::from_secs(6);

/// How many search rows the modal shows at once: a screen of them, so the
/// count line and the footer still fit.
const SEARCH_ROWS: usize = 8;

/// What the hairline was last painted for: the width it filled and
/// the head identity (id, title, model) it was drawn from.
struct HairlineKey {
    width: usize,
    identity: Option<(String, String, String)>,
}

/// The screen, and what it knows about the session.
pub struct Board {
    messages: View,
    /// Space above the conversation while it is shorter than the viewport.
    spacer: View,
    /// The gap last applied, so the tick does not relayout for nothing.
    gap: Cell<f32>,
    pub(crate) scroll: ScrollBox,
    stage: View,
    greeting: View,
    /// The three greeting lines, kept so a theme change can restyle them.
    brand: Text,
    headline: Text,
    keys: Text,
    /// The composer frame, for its rule colour.
    composer: View,
    /// The theme the surface is drawing with, by name.
    pub(crate) theme_name: RefCell<String>,
    /// Writes the chosen theme where the next run finds it.
    pub(crate) save_theme: Option<ThemeSaver>,
    /// The rule that replaces the greeting once the chat has entries.
    hairline: Text,
    /// The hairline's last painted key (width + head identity), so the
    /// tick does not rebuild and re-set the identical string.
    hairline_cache: RefCell<Option<HairlineKey>>,
    /// The full-width box the hairline is measured against.
    hairline_box: View,
    pub(crate) footer_left: Text,
    footer_right: Text,
    pub(crate) input: Textarea,
    /// The popup panel: centred, on the flat surface, used for the picker and
    /// the key list.
    overlay: View,
    /// The panel above the composer: a pending tool call or a question.
    panel: View,
    /// Every row on screen with the dimming it was born with, so the veil can
    /// be lifted exactly.
    pub(crate) rows: HashMap<i64, Row>,
    locals: Vec<Row>,
    head: Option<Head>,
    pub(crate) run: RunView,
    saved: Vec<SavedSession>,
    /// The chat picker, open on the selected row.
    pub(crate) picker: Option<usize>,
    /// Whether the transcript follows the tail: the operator scrolling up
    /// stops it until they ask for the end again.
    pub(crate) follow: bool,
    /// Whether the key list is up.
    pub(crate) help: bool,
    /// The `/` menu, when the composer is naming a command.
    pub(crate) slash: Option<SlashState>,
    /// The composer text the menu was last built from.
    slash_seen: String,
    slash_menu: View,
    /// The search modal has its own stage and input: the popup panel is rebuilt
    /// on every refresh, and a rebuilt input would lose focus mid-word.
    search_stage: View,
    pub(crate) search_input: Input,
    search_hits: Text,
    pub(crate) search: Option<SearchState>,
    /// Submitted lines, oldest first, for up/down recall.
    history: Vec<String>,
    /// Where recall points, counted back from the newest line.
    recall: Option<usize>,
    /// The line that was being written when recall started.
    draft: String,
    /// Which approval action is chosen.
    pub(crate) approve_at: usize,
    /// Which question option is chosen.
    pub(crate) answer_at: usize,
    /// The card that says how many turns wait for a gap.
    queue_card: View,
    queue_text: Text,
    /// The query waiting to go to the host, taken once by the tick.
    ask: Option<String>,
    /// Whether Esc has been pressed once and is waiting for the second.
    pub(crate) armed: Option<Instant>,
    /// The notification stack in the top-right corner: what went wrong, and
    /// what the client did about it.
    notice_stack: View,
    /// The live notifications and when they were raised, so they can go away.
    notices: RefCell<Vec<(View, Instant)>>,
    /// The last save error already announced, so one failure is one notice.
    toast_seen: RefCell<String>,
    /// What the operator wrote while the host was busy, newest last: the card
    /// shows the words, not only the count.
    queued_previews: Vec<String>,
    /// Pastes too large to sit in the composer as they are: folded to a marker
    /// and put back when the line is sent.
    pastes: Vec<String>,
    /// Which pulse frame the running marker is on.
    pulse_at: usize,
    /// Whether a tool's output and a thought's body are open.
    pub(crate) expand: bool,
    started: bool,
}

impl Board {
    /// Builds the tree on `app`: a greeting while there is nothing to talk
    /// about, the transcript bottom-anchored above the composer, and the
    /// composer with its frame.
    pub fn build(app: &App) -> Self {
        // The content sizes to what it holds. Forcing it to the viewport's
        // height makes flexbox compress the rows into each other once the
        // transcript is taller than the screen; the scroll box already keeps
        // the bottom in view by itself.
        let messages = View::new(app);
        // The gap that pushes a short conversation down against the composer,
        // the way legacy's transcriptTopSpace does. Measured on every tick.
        let spacer = View::new(app);
        let scroll = ScrollBox::new(app)
            .grow(1.0)
            .scrollbars(false)
            .visible(false);
        scroll.child(&spacer);
        scroll.child(&messages);

        // The empty state, as legacy draws it: a centred block near the top,
        // the product name in the accent, then what the host is, then the keys.
        let greeting = View::new(app)
            .grow(1.0)
            .justify(Justify::Start)
            .align_items(Align::Center)
            .padding_y(2);
        let brand = Text::new(app, format!("OpenButler {}", env!("CARGO_PKG_VERSION")))
            .bold()
            .fg(ACCENT)
            .align(Alignment::Center);
        greeting.child(&brand);
        let headline = Text::new(app, headline_for(None))
            .dim()
            .align(Alignment::Center);
        greeting.child(&headline);
        let keys = Text::new(
            app,
            "Type a message or /help · Enter send · Esc stop · Ctrl+C exit",
        )
        .dim()
        .align(Alignment::Center);
        greeting.child(&keys);

        // Once there is a conversation the greeting gives way to a hairline:
        // the chat on the left, the model on the right, one dim rule. The box
        // spans the transcript so the rule can be measured and filled.
        // One row of air under the rule, as legacy leaves: the rule is chrome,
        // the first turn is content.
        let hairline_box = View::new(app)
            .width(Length::percent(100.0))
            .margin_edge(Edge::Bottom, 1)
            .visible(false);
        let hairline = Text::new(app, hairline_for(None, 0)).dim();
        hairline_box.child(&hairline);

        // The `/` menu sits where legacy puts it: directly above the composer,
        // a bordered panel on the flat surface, filtered as the word grows.
        let slash_menu = View::new(app)
            .border(BorderStyle::Single)
            .border_color(app.theme().muted)
            .bg(SURFACE)
            .padding_x(1)
            .visible(false);

        // A pending tool call or question is a panel above the composer, the
        // way legacy shows it: bordered, on the flat surface, with the command
        // and the keys that answer it.
        let panel = View::new(app)
            .border(BorderStyle::Single)
            .border_color(app.theme().muted)
            .bg(SURFACE)
            .padding_x(1)
            .visible(false);

        // A popup owns the middle of the screen. The transcript stays behind
        // it, veiled - never erased - and goes back to its own colour when the
        // popup closes. No border: legacy draws the panel itself.
        // The notification stack: a column in the top-right corner, above
        // everything the surface draws, one card per thing that went wrong.
        let notice_stack = View::new(app)
            .absolute()
            .position(Edge::Top, 0)
            .position(Edge::Right, 0)
            .width(Length::Cells(46.0))
            .column()
            .align_items(Align::End);

        let stage = View::new(app)
            .absolute()
            .position(Edge::Top, Length::percent(0.0))
            .position(Edge::Left, Length::percent(0.0))
            .width(Length::percent(100.0))
            .height(Length::percent(100.0))
            .justify(Justify::Center)
            .align_items(Align::Center)
            .visible(false);
        let overlay = View::new(app)
            .bg(SURFACE)
            .padding_x(2)
            .padding_y(1)
            .width(Length::percent(90.0))
            .max_width(PANEL_MAX);
        stage.child(&overlay);

        // The composer: one dim rule, the accent prompt and the line, then one
        // row of air before the status row. Legacy has no bottom border.
        let composer = View::new(app)
            .border(BorderStyle::Single)
            .border_sides(Sides::TOP)
            .border_color(app.theme().muted)
            .margin_edge(Edge::Bottom, 1);
        let prompt = Text::new(app, "› ").fg(ACCENT);
        // The composer is a real multi-line editor: Enter sends, Shift+Enter
        // and Ctrl+J open a line, and everything else is the editor's own.
        let input = Textarea::new(app)
            .bind("enter", EditorAction::Submit)
            .bind("shift+enter", EditorAction::Newline)
            .bind("ctrl+j", EditorAction::Newline);
        let line = View::new(app).row().align_items(Align::Center);
        line.child(&prompt);
        line.child(&input.grow(1.0));
        composer.child(&line);

        let queue_card = View::new(app).row().padding_x(1).bg(SURFACE).visible(false);
        let queue_text = Text::new(app, "").dim();
        queue_card.child(&queue_text);

        // The search modal: its own stage, so the input keeps focus while the
        // popup panel is rebuilt around it.
        let search_stage = View::new(app)
            .absolute()
            .position(Edge::Top, Length::percent(0.0))
            .position(Edge::Left, Length::percent(0.0))
            .width(Length::percent(100.0))
            .height(Length::percent(100.0))
            .justify(Justify::Center)
            .align_items(Align::Center)
            .visible(false);
        let search_panel = View::new(app)
            .bg(SURFACE)
            .padding_x(2)
            .padding_y(1)
            .width(Length::percent(90.0))
            .max_width(PANEL_MAX);
        search_panel.child(&Text::new(app, "search".to_owned()).bold());
        search_panel.child(&Text::new(app, " ".to_owned()));
        let search_input = Input::new(app).placeholder("Type to search the host's index");
        search_panel.child(&search_input);
        search_panel.child(&Text::new(app, " ".to_owned()));
        let search_hits = Text::new(app, "").dim().wrap(WrapMode::None);
        search_panel.child(&search_hits);
        search_panel.child(&Text::new(app, " ".to_owned()));
        search_panel.child(&Text::new(app, "↑↓ scroll · Enter close · Esc close".to_owned()).dim());
        search_stage.child(&search_panel);

        let footer_left = Text::new(app, footer_for(&RunView::default())).dim();
        let footer_right = Text::new(app, meta_for(None)).dim();
        let footer = View::new(app).row().justify(Justify::SpaceBetween);
        footer.child(&footer_left);
        footer.child(&footer_right);

        // Legacy's screen is inset: two columns of air at the sides and one row
        // at the top, so nothing runs into the terminal's edge. The padding goes
        // on the root itself so the column fills the window.
        let root = app.root();
        root.padding_x(2).padding_y(1);
        root.add(&greeting)
            .add(&hairline_box)
            .add(&scroll)
            .add(&slash_menu)
            .add(&queue_card)
            .add(&panel)
            .add(&composer)
            .add(&footer)
            .add(&stage)
            .add(&search_stage)
            // Last, so a notice floats over the popups too: what went wrong is
            // never covered by what is open.
            .add(&notice_stack);
        input.focus();

        Self {
            messages,
            spacer,
            gap: Cell::new(-1.0),
            scroll,
            stage,
            greeting,
            brand,
            headline,
            keys,
            composer,
            theme_name: RefCell::new("dark".to_owned()),
            save_theme: None,
            hairline,
            hairline_cache: RefCell::new(None),
            hairline_box,
            footer_left,
            footer_right,
            input,
            overlay,
            panel,
            rows: HashMap::new(),
            locals: Vec::new(),
            head: None,
            run: RunView::default(),
            saved: Vec::new(),
            picker: None,
            follow: true,
            help: false,
            slash: None,
            slash_seen: String::new(),
            slash_menu,
            search_stage,
            search_input,
            search_hits,
            search: None,
            history: Vec::new(),
            recall: None,
            draft: String::new(),
            approve_at: 0,
            answer_at: 0,
            queue_card,
            queue_text,
            ask: None,
            armed: None,
            queued_previews: Vec::new(),
            pastes: Vec::new(),
            notice_stack,
            notices: RefCell::new(Vec::new()),
            toast_seen: RefCell::new(String::new()),
            pulse_at: 0,
            expand: false,
            started: false,
        }
    }

    /// The composer, so a caller can read or clear it.
    pub fn input(&self) -> &Textarea {
        &self.input
    }

    /// The run state the keys consult.
    pub fn run(&self) -> &RunView {
        &self.run
    }

    /// Applies one change to the screen.
    pub fn apply(&mut self, app: &App, change: Change) {
        match change {
            Change::Head(head) => {
                self.headline.set_text(headline_for(Some(&head)));
                self.hairline.set_text(hairline_for(
                    Some(&head),
                    self.hairline.rect().width as usize,
                ));
                self.footer_right.set_text(meta_for(Some(&head)));
                self.head = Some(head);
                self.footer_left.set_text(footer_for(&self.run));
            }
            Change::Reset(list) => {
                self.messages.clear();
                self.rows.clear();
                self.locals.clear();
                // A reset with nothing in it is the binding handshake, not a
                // conversation: opening the screen on it throws the welcome
                // away before the operator has typed a word.
                let turned = !list.is_empty();
                for one in list {
                    self.place(app, one.index, one.entry);
                }
                if turned {
                    self.open();
                }
            }
            Change::Append { index, entry } => {
                self.place(app, index, entry);
                self.open();
            }
            Change::Replace { index, entry } => match self.rows.get(&index) {
                Some(row) => row.set(&entry, self.expand),
                None => {
                    self.place(app, index, entry);
                    self.open();
                }
            },
            Change::AppendText {
                index,
                delta,
                stream,
            } => {
                if let Some(row) = self.rows.get(&index) {
                    // A thought streams with its header showing, not its body:
                    // legacy keeps the text behind "Thought for".
                    row.grow(&delta, stream == Stream::Text);
                    // Text that grows past the viewport must carry the view
                    // with it; without this the answer looked stopped at the
                    // screen's edge until the next row moved the view.
                    self.gaze();
                }
            }
            Change::Local(entry) => {
                self.place_local(app, entry);
                self.open();
            }
            Change::Run(run) => {
                // A chat that cannot be written down is a notice, not a line in
                // the conversation: once per distinct failure.
                if let Some(error) = run.save_error.clone() {
                    let unseen = {
                        let mut seen = self.toast_seen.borrow_mut();
                        let fresh = *seen != error;
                        if fresh {
                            *seen = error.clone();
                        }
                        fresh
                    };
                    if unseen {
                        self.notify(app, "this chat is not being saved", &error, Tone::Failure);
                    }
                }
                // The host owns the count; the previews are what the operator
                // typed. A turn that leaves the queue takes its preview too.
                while self.queued_previews.len() > run.queued as usize {
                    self.queued_previews.remove(0);
                }
                if run.queued == 0 {
                    self.queued_previews.clear();
                }
                self.run = run;
                self.refresh_overlay(app);
            }
            Change::Sessions(saved) => {
                self.saved = saved;
                self.refresh_overlay(app);
            }
            // The host's answer to a search lands in the search modal, never in
            // the transcript: a query is not a turn.
            Change::Search(found) => {
                if let Some(search) = &mut self.search {
                    search.lines = found.lines;
                    search.total = found.total;
                    search.pending = false;
                }
                // The hits live in the modal's own panel, so it is redrawn here
                // rather than through the popup writer.
                self.draw_search(app);
                self.refresh_overlay(app);
            }
            // A problem is the client's own trouble, not a turn: it belongs in
            // the corner, where it cannot be mistaken for the conversation.
            Change::Problem(text) => {
                self.notify(app, "something went wrong", &text, Tone::Failure);
            }
        }
    }

    /// Whether the first turn has happened: the greeting and the empty state
    /// are gone and the conversation owns the screen.
    fn open(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        self.greeting.visible(false);
        self.hairline_box.visible(true);
        self.scroll.visible(true);
        self.follow = true;
    }

    /// The running marker breathes while a turn is open, so a busy host looks
    /// busy without a log line saying so.
    pub fn pulse(&mut self, app: &App) {
        let _ = app;
        if !self.run.busy {
            return;
        }
        self.pulse_at = self.pulse_at.wrapping_add(1);
        let marker = PULSE[self.pulse_at % PULSE.len()];
        self.footer_left
            .set_text(format!("{marker} working (esc to stop)"));
    }

    /// The width the transcript gets, so the hairline and the dividers can fill
    /// it. Until the first layout this is zero and they stay short.
    pub fn fit(&self, app: &App) {
        let width = self.hairline_box.rect().width as usize;
        if width > 0 {
            let identity = self
                .head
                .as_ref()
                .map(|head| (head.id.as_str(), head.title.as_str(), head.model.as_str()));
            let unchanged = matches!(
                &*self.hairline_cache.borrow(),
                Some(key)
                    if key.width == width
                        && key.identity
                            .as_ref()
                            .map(|(id, title, model)| (id.as_str(), title.as_str(), model.as_str()))
                            == identity
            );
            if !unchanged {
                self.hairline
                    .set_text(hairline_for(self.head.as_ref(), width));
                *self.hairline_cache.borrow_mut() = Some(HairlineKey {
                    width,
                    identity: self
                        .head
                        .as_ref()
                        .map(|head| (head.id.clone(), head.title.clone(), head.model.clone())),
                });
            }
        }
        let _ = app;
        // A short conversation sits on the composer; a long one fills the
        // viewport and scrolls.
        let viewport = self.scroll.rect().height;
        let content = self.messages.rect().height;
        let gap = (viewport - content).max(0.0);
        if (gap - self.gap.get()).abs() > 0.4 {
            self.gap.set(gap);
            self.spacer.height(gap);
        }
    }

    fn place(&mut self, app: &App, index: i64, entry: Entry) {
        let row = self.build_row(app, &entry);
        self.messages.child(&row.view);
        self.rows.insert(index, row);
        self.gaze();
    }

    /// Keeps the newest row in view unless the operator scrolled away from it.
    fn gaze(&self) {
        if self.follow {
            self.scroll.scroll_to_bottom();
        }
    }

    fn place_local(&mut self, app: &App, entry: Entry) {
        let row = self.build_row(app, &entry);
        self.messages.child(&row.view);
        self.locals.push(row);
        // A line the client says about itself still means the conversation has
        // started: the greeting must not sit above it.
        self.open();
    }

    /// Dims every row while a popup is up, and puts back exactly the dimming
    /// each row was born with when it closes.
    fn veil(&self, app: &App, veiled: bool) {
        for row in self.rows.values().chain(self.locals.iter()) {
            row.shade(app, veiled);
        }
    }

    /// The block one entry becomes: markdown for an answer, styled text for
    /// everything else, each followed by one blank row like legacy's.
    fn build_row(&self, app: &App, entry: &Entry) -> Row {
        let dim = is_dim(entry);
        let text = text_of_entry(entry);
        let view = View::new(app).margin_edge(Edge::Bottom, 1);
        let body = match entry {
            Entry::Assistant { .. } => {
                let markdown = Markdown::new(app)
                    .set_markdown(text.clone())
                    .streaming(false)
                    .colors(markdown_colors(app, dim));
                view.child(&markdown);
                Body::Markdown(markdown)
            }
            _ => {
                let widget = Text::new(app, content_of(entry, self.expand));
                if dim {
                    widget.dim();
                }
                // A divider and a compaction are rules with a label: legacy
                // centres them across the transcript.
                if matches!(entry, Entry::Divider { .. } | Entry::Compaction { .. }) {
                    widget.align(Alignment::Center);
                }
                view.child(&widget);
                Body::Text(widget)
            }
        };
        Row {
            view,
            body: RefCell::new(body),
            text: Rc::new(RefCell::new(text)),
            dim,
            open: Cell::new(false),
            entry: RefCell::new(entry.clone()),
        }
    }

    /// Rebuilds every row from the entry it holds: what Ctrl+O asks for when it
    /// opens or folds the details.
    pub(crate) fn rebuild(&self, app: &App) {
        for row in self.rows.values().chain(self.locals.iter()) {
            let entry = row.entry.borrow().clone();
            row.set(&entry, self.expand || row.open.get());
        }
        let _ = app;
    }

    /// Whether the pointer is on this row, in the terminal's own cells.
    fn covers(row: &Row, x: f64, y: f64) -> bool {
        let rect = row.view.rect();
        let (left, top) = (rect.screen_x, rect.screen_y);
        let (right, bottom) = (left + f64::from(rect.width), top + f64::from(rect.height));
        x >= left && x < right && y >= top && y < bottom
    }

    /// A click on a row opens or folds what that row holds: legacy's own
    /// gesture, and the one the operator reaches for before a key.
    pub(crate) fn click(&self, app: &App, x: f64, y: f64) -> bool {
        for row in self.rows.values().chain(self.locals.iter()) {
            if !Self::covers(row, x, y) {
                continue;
            }
            // Only a row that holds something folded answers: a user turn has
            // nothing to open, and a click there means nothing.
            if !matches!(
                &*row.entry.borrow(),
                Entry::Reasoning { .. } | Entry::Tool(_)
            ) {
                return false;
            }
            row.open.set(!row.open.get());
            let entry = row.entry.borrow().clone();
            row.set(&entry, self.expand || row.open.get());
            app.request_redraw();
            return true;
        }
        false
    }

    /// Paints the surface with the app's current palette: the chrome the build
    /// styled once, and every row, whose spans carry the accent.
    pub(crate) fn apply_theme(&self, app: &App) {
        let theme = app.theme();
        self.brand.fg(ACCENT);
        self.headline.fg(theme.foreground).dim();
        self.keys.fg(theme.foreground).dim();
        self.hairline.fg(theme.foreground).dim();
        self.footer_left.fg(theme.foreground);
        self.footer_right.fg(theme.foreground);
        self.queue_text.fg(theme.foreground).dim();
        self.search_hits.fg(theme.foreground).dim();
        self.composer.border_color(theme.muted);
        self.slash_menu.border_color(theme.muted);
        self.panel.border_color(theme.muted);
        self.rebuild(app);
    }
}
