//! The interactive surface: what `openbutler` opens on a terminal.
//!
//! The drawing is opentui's: it keeps a tree, lays it out with flexbox and
//! paints only the cells that changed. Nothing here measures text, wraps a line
//! or moves a column - an earlier version did, and that hand-written layout was
//! the source of every misalignment.
//!
//! The thinking is the session core's. This file has one job: turn a
//! [`Change`] into a widget, and a key or a submitted line into a
//! [`Command`]. It never reads a protocol type, never opens a socket, and never
//! decides what the host meant.
//!
//! [`Board`] is the whole screen minus the wiring, so the tests mount it on a
//! `TestApp` and read the very cells the terminal would receive.

pub mod session;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use opentui::prelude::*;
use opentui::widget::{EditorAction, MarkdownColors};

use session::{
    Approval, Change, Command, Entry, Head, Next, Question, RunView, SavedSession, Session, Stream,
    Tone, Tool, ToolState,
};

/// How often the painted screen looks for new changes. Faster than a blink and
/// slower than a token, with the text itself batched by the session core.
const TICK: Duration = Duration::from_millis(16);

/// How long an armed Esc stays armed: legacy starts a timer on the first press.
const ARM_WINDOW: Duration = Duration::from_secs(5);

/// One command the composer understands.
struct CommandSpec {
    name: &'static str,
    about: &'static str,
}

/// Every command, in the order the menu lists them. A command exists here only
/// if it does something: the list is the promise, not a wish.
const COMMANDS: &[CommandSpec] = &[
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

/// The search modal: the query being typed, what came back, and when it last
/// changed, so one keystroke burst makes one request.
struct SearchState {
    query: String,
    asked: String,
    lines: Vec<String>,
    total: i64,
    pending: bool,
    changed: std::time::Instant,
}

/// The `/` menu: what was typed, what it matches, and which row is chosen.
struct SlashState {
    matches: Vec<&'static CommandSpec>,
    selected: usize,
}

/// The one interactive colour, as legacy has it: the prompt, the selection bar
/// and the running marker, and nothing else.
const ACCENT: Color = Color::hex(0x7aa2f7);

/// Text that sits on the accent bar.
const ON_ACCENT: Color = Color::hex(0x000000);

/// The flat panel a popup or a menu is drawn on.
const SURFACE: Color = Color::hex(0x1e1e1e);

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

/// What a transcript row draws: styled text, or markdown for an answer.
#[derive(Clone)]
enum Body {
    Text(Text),
    Markdown(Markdown),
}

/// One transcript block: the widget it is drawn with, the text it currently
/// holds, and the dimming it was born with so the veil can be lifted exactly.
///
/// The block is wrapped in its own view because legacy puts one blank row after
/// every entry; without it the transcript reads as one dense log.
#[derive(Clone)]
struct Row {
    /// The block itself, carrying the blank row after it.
    view: View,
    body: RefCell<Body>,
    text: Rc<RefCell<String>>,
    dim: bool,
    /// Whether this one row is open, apart from the global setting Ctrl+O
    /// flips: legacy opens the row under the pointer, not the whole chat.
    open: Cell<bool>,
    /// The entry it was built from, kept current with every streamed delta so a
    /// rebuild draws what is actually on screen, not the first fragment.
    entry: RefCell<Entry>,
}

impl Row {
    /// Grows the row with a streamed delta. An answer keeps its markdown, so a
    /// list that arrives token by token is re-rendered as one list instead of a
    /// wall of asterisks.
    ///
    /// The delta lands in the entry too: a later rebuild (Ctrl+O, `/thinking`)
    /// draws from the entry, and one that still held only the first fragment
    /// would throw the rest of the answer away.
    fn grow(&self, delta: &str, visible: bool) {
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
    fn set(&self, entry: &Entry, expanded: bool) {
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
    fn shade(&self, app: &App, veiled: bool) {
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

/// The markdown palette, muted when the row is veiled or is background noise.
fn markdown_colors(app: &App, dimmed: bool) -> MarkdownColors {
    let theme = app.theme();
    let mut colors = MarkdownColors::from_theme(&theme);
    if dimmed {
        colors.text = theme.muted;
        colors.heading = theme.muted;
        colors.emphasis = theme.muted;
        colors.marker = theme.muted;
        colors.rule = theme.muted;
        colors.link = theme.muted;
    }
    colors
}

/// The themes the operator can pick, in legacy's order.
const THEMES: [&str; 3] = ["dark", "light", "system"];

/// Where the chosen theme is remembered between runs.
pub type ThemeSaver = Box<dyn Fn(&str)>;

/// The palette behind a theme name. `system` follows the terminal's own
/// colours, which is what the surface does by default.
fn palette(name: &str) -> Theme {
    let mut theme = match name {
        "dark" => Theme::dark(),
        "light" => Theme::light(),
        _ => Theme::terminal(),
    };
    // The surface's own rules over any palette: one accent, a flat panel, and
    // no fill behind the composer - a blue focus ring is not part of the look.
    theme.accent = ACCENT;
    theme.surface = SURFACE;
    theme.focus = Color::DEFAULT_FOREGROUND;
    theme.cursor = Color::DEFAULT_FOREGROUND;
    theme.input_bg = Color::TRANSPARENT;
    theme.input_focused_bg = Color::TRANSPARENT;
    theme
}

/// The screen, and what it knows about the session.
pub struct Board {
    messages: View,
    /// Space above the conversation while it is shorter than the viewport.
    spacer: View,
    /// The gap last applied, so the tick does not relayout for nothing.
    gap: Cell<f32>,
    scroll: ScrollBox,
    stage: View,
    greeting: View,
    /// The three greeting lines, kept so a theme change can restyle them.
    brand: Text,
    headline: Text,
    keys: Text,
    /// The composer frame, for its rule colour.
    composer: View,
    /// The theme the surface is drawing with, by name.
    theme_name: RefCell<String>,
    /// Writes the chosen theme where the next run finds it.
    save_theme: Option<ThemeSaver>,
    /// The rule that replaces the greeting once the chat has entries.
    hairline: Text,
    /// The full-width box the hairline is measured against.
    hairline_box: View,
    footer_left: Text,
    footer_right: Text,
    input: Textarea,
    /// The popup panel: centred, on the flat surface, used for the picker and
    /// the key list.
    overlay: View,
    /// The panel above the composer: a pending tool call or a question.
    panel: View,
    /// Every row on screen with the dimming it was born with, so the veil can
    /// be lifted exactly.
    rows: HashMap<i64, Row>,
    locals: Vec<Row>,
    head: Option<Head>,
    run: RunView,
    saved: Vec<SavedSession>,
    /// The chat picker, open on the selected row.
    picker: Option<usize>,
    /// Whether the transcript follows the tail: the operator scrolling up
    /// stops it until they ask for the end again.
    follow: bool,
    /// Whether the key list is up.
    help: bool,
    /// The `/` menu, when the composer is naming a command.
    slash: Option<SlashState>,
    /// The composer text the menu was last built from.
    slash_seen: String,
    slash_menu: View,
    /// The search modal has its own stage and input: the popup panel is rebuilt
    /// on every refresh, and a rebuilt input would lose focus mid-word.
    search_stage: View,
    search_input: Input,
    search_hits: Text,
    search: Option<SearchState>,
    /// Submitted lines, oldest first, for up/down recall.
    history: Vec<String>,
    /// Where recall points, counted back from the newest line.
    recall: Option<usize>,
    /// The line that was being written when recall started.
    draft: String,
    /// Which approval action is chosen.
    approve_at: usize,
    /// Which question option is chosen.
    answer_at: usize,
    /// The card that says how many turns wait for a gap.
    queue_card: View,
    queue_text: Text,
    /// The query waiting to go to the host, taken once by the tick.
    ask: Option<String>,
    /// Whether Esc has been pressed once and is waiting for the second.
    armed: Option<Instant>,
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
    expand: bool,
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
            self.hairline
                .set_text(hairline_for(self.head.as_ref(), width));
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
    fn rebuild(&self, app: &App) {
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
    fn click(&self, app: &App, x: f64, y: f64) -> bool {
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

    /// Paints whatever the surface is asking right now. A popup owns the middle
    /// of the screen and veils the chat behind it; a pending tool call or
    /// question is a panel above the composer, exactly where legacy puts it.
    /// One writer per kind, so two overlays can never both own the box.
    fn refresh_overlay(&self, app: &App) {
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
    fn question(&self, app: &App, question: &Question) {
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
    fn popup_title(&self, app: &App, title: String) {
        self.overlay.add(&Text::new(app, title).bold());
        self.overlay.add(&Text::new(app, " "));
    }

    fn popup_hint(&self, app: &App, hint: &str) {
        self.overlay.add(&Text::new(app, " "));
        self.overlay.add(&Text::new(app, hint.to_owned()).dim());
    }

    fn picker_body(&self, app: &App) {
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

    fn help_body(&self, app: &App) {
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

    /// Walks the lines already sent, the way a shell does: up goes back,
    /// down comes forward, and the draft comes back at the end.
    fn recall(&mut self, app: &App, step: isize) {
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
    fn remember(&mut self, line: &str) {
        if line.is_empty() {
            return;
        }
        self.history.push(line.to_owned());
        self.recall = None;
        self.draft.clear();
    }

    /// Opens the search modal with the composer's words as the first query.
    fn open_search(&mut self, app: &App) {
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
    fn close_search(&mut self) {
        self.search = None;
        self.search_stage.visible(false);
        self.input.focus();
    }

    /// Paints what the modal shows: the host's rows, or what it is waiting on.
    ///
    /// The host words a whole screen, header and footer included, because its
    /// own pager shows it that way. A modal has its own title and its own
    /// count, so those two lines are dropped here rather than shown twice.
    fn draw_search(&self, app: &App) {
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

    /// A paste too long for the composer becomes a marker; the text is kept and
    /// put back when the line is sent. Legacy folds big pastes the same way, so
    /// a pasted log never buries the line being typed.
    fn fold_paste(&mut self, text: &str) -> Option<String> {
        let count = text.chars().count();
        if count <= PASTE_INLINE {
            return None;
        }
        self.pastes.push(text.to_owned());
        Some(format!("[pasted #{} · {} chars]", self.pastes.len(), count))
    }

    /// Puts folded pastes back into the line the host is about to receive.
    fn expand_pastes(&self, line: &str) -> String {
        let mut out = line.to_owned();
        for (index, text) in self.pastes.iter().enumerate() {
            let marker = format!("[pasted #{} · {} chars]", index + 1, text.chars().count());
            out = out.replace(&marker, text);
        }
        out
    }

    /// Paints the surface with the app's current palette: the chrome the build
    /// styled once, and every row, whose spans carry the accent.
    fn apply_theme(&self, app: &App) {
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

    /// Remembers a turn the operator wrote while the host was busy, so the card
    /// can show the words instead of a bare count.
    fn note_queued(&mut self, line: &str) {
        if self.queued_previews.len() < 8 {
            self.queued_previews.push(line.to_owned());
        }
    }

    /// Opens or closes the chat picker. A pending tool call owns the screen
    /// until it is answered, so no popup opens over it.
    fn toggle_picker(&mut self, app: &App) {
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
    fn filtered(&self) -> Vec<&SavedSession> {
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
    fn move_picker(&mut self, app: &App, step: isize) {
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
    fn chosen(&self) -> Option<Option<String>> {
        let index = self.picker?;
        if index == 0 {
            return Some(None);
        }
        let chats = self.filtered();
        chats.get(index - 1).map(|session| Some(session.id.clone()))
    }

    /// Rebuilds the `/` menu from what the composer holds. A command is the
    /// first word, and only while it is being typed: a line with a space after
    /// the name is already text.
    fn sync_slash(&mut self, app: &App) {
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
    fn paint_slash(&self, app: &App) {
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
    fn move_slash(&mut self, app: &App, step: isize) {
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
    fn slash_choice(&self) -> Option<&'static str> {
        let state = self.slash.as_ref()?;
        state.matches.get(state.selected).map(|spec| spec.name)
    }

    /// A line that starts with a slash is a command for this client, not text
    /// for the host. `None` means it handled the line without asking the host.
    fn slash(&mut self, app: &App, line: &str) -> Option<Command> {
        if !line.trim_start().starts_with('/') {
            return None;
        }
        self.run_command(app, line)
    }

    /// Runs one command by name.
    fn run_command(&mut self, app: &App, line: &str) -> Option<Command> {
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
    /// A pending tool call, as legacy draws it: a bordered panel above the
    /// composer with a warning title, the command, why it asks, and the keys.
    fn approval(&self, app: &App, approval: &Approval) {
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

/// Opens the surface on the terminal and runs it until the operator quits.
/// What the surface starts with: the theme to draw, and where a change to it
/// is written for the next run.
#[derive(Default)]
pub struct Options {
    pub theme: Option<String>,
    pub save_theme: Option<ThemeSaver>,
}

pub fn run(session: Session) -> Result<(), String> {
    run_with(session, Options::default())
}

pub fn run_with(session: Session, options: Options) -> Result<(), String> {
    let name = options.theme.clone().unwrap_or_else(|| "dark".to_owned());
    let app = App::new(AppOptions::default().with_theme(palette(&name)))
        .map_err(|error| error.to_string())?;
    mount(&app, session, options);
    app.run().map_err(|error| error.to_string())
}

/// Builds the screen and wires the three ways it changes: a submitted line, a
/// key, and the tick that carries the host's frames.
fn mount(app: &App, session: Session, options: Options) {
    let board = Rc::new(RefCell::new(Board::build(app)));
    {
        let mut board = board.borrow_mut();
        if let Some(name) = options.theme.clone() {
            *board.theme_name.borrow_mut() = name;
        }
        board.save_theme = options.save_theme;
        board.apply_theme(app);
    }
    let session = Rc::new(RefCell::new(session));

    let tell: Rc<dyn Fn(Command)> = {
        let session = Rc::clone(&session);
        Rc::new(move |command| {
            session.borrow().tell(command);
        })
    };

    // The composer: a message on the wire, or the answer to a question.
    {
        let input = board.borrow().input.clone();
        let board = Rc::clone(&board);
        let tell = Rc::clone(&tell);
        input.on_submit(move |cx, text| {
            let Ok(mut board) = board.try_borrow_mut() else {
                return;
            };
            let line = text.trim().to_owned();
            if line.is_empty() {
                return;
            }
            board.input.set_text("");
            // The `/` menu is a chooser: Enter takes the chosen command, even
            // when the composer holds only the prefix that found it.
            if let Some(chosen) = board.slash_choice() {
                board.slash = None;
                board.paint_slash(cx.app());
                if let Some(command) = board.run_command(cx.app(), chosen) {
                    tell(command);
                }
                return;
            }
            // A leading slash is for this client; everything else is for the
            // host.
            if line.starts_with('/') {
                if let Some(command) = board.slash(cx.app(), &line) {
                    tell(command);
                }
                return;
            }
            // Folded pastes go back to their text before the host sees the
            // line: the marker is the composer's, not the message's.
            let line = board.expand_pastes(&line);
            if let Some(command) = submit_command(&board.run, &line) {
                // A turn written while the model is working waits its turn:
                // the card names it.
                if board.run.busy && board.run.question.is_none() {
                    board.note_queued(&line);
                }
                board.remember(&line);
                tell(command);
            }
        });
    }

    // The keys: quitting, stopping, and the two numbers an approval takes.
    {
        let board = Rc::clone(&board);
        let tell = Rc::clone(&tell);
        app.on_key_capture(move |cx, key| {
            let Ok(mut board) = board.try_borrow_mut() else {
                return;
            };
            match read_key(key) {
                // A selection is what Ctrl+C is for first: copying never
                // quarrels with quitting or clearing the line.
                Key::Copy => {
                    copy_selection(&mut board, cx.app(), false);
                }
                Key::CtrlC if cx.app().selected_text().is_some() => {
                    copy_selection(&mut board, cx.app(), true);
                }
                // An empty composer means quit; a line means "clear it", so a
                // fat-fingered Ctrl+C never throws away a half-written turn.
                Key::CtrlC if board.input.text().is_empty() => cx.quit(),
                Key::CtrlC => {
                    board.input.set_text("");
                }
                Key::Escape if board.search.is_some() => {
                    board.close_search();
                    cx.app().request_redraw();
                }
                Key::Enter if board.search.is_some() => {
                    board.close_search();
                    cx.app().request_redraw();
                }
                // The modal owns the keyboard while it is up.
                _ if board.search.is_some() => {}
                Key::CtrlK => board.toggle_picker(cx.app()),
                Key::CtrlO => {
                    board.expand = !board.expand;
                    board.rebuild(cx.app());
                }
                Key::Up if board.slash.is_some() => board.move_slash(cx.app(), -1),
                Key::Down if board.slash.is_some() => board.move_slash(cx.app(), 1),
                Key::Up if board.picker.is_some() => board.move_picker(cx.app(), -1),
                Key::Down if board.picker.is_some() => board.move_picker(cx.app(), 1),
                // A question takes the arrow keys while the composer is empty.
                Key::Up if board.run.question.is_some() => {
                    board.answer_at = board.answer_at.saturating_sub(1);
                    board.refresh_overlay(cx.app());
                }
                Key::Down if board.run.question.is_some() => {
                    let count = board
                        .run
                        .question
                        .as_ref()
                        .map_or(1, |question| question.options.len());
                    if board.answer_at + 1 < count {
                        board.answer_at += 1;
                    }
                    board.refresh_overlay(cx.app());
                }
                // An approval takes left and right across its two answers.
                Key::Left if board.run.approval.is_some() => {
                    board.approve_at = 0;
                    board.refresh_overlay(cx.app());
                }
                Key::Right if board.run.approval.is_some() => {
                    board.approve_at = 1;
                    board.refresh_overlay(cx.app());
                }
                Key::Enter if board.run.approval.is_some() => {
                    if let Some(approval) = board.run.approval.clone() {
                        tell(Command::Approve {
                            request_id: approval.id.clone(),
                            allow: board.approve_at == 0,
                        });
                    }
                }
                Key::Enter
                    if board.run.question.is_some() && board.input.text().trim().is_empty() =>
                {
                    let answer = board
                        .run
                        .question
                        .as_ref()
                        .and_then(|question| question.options.get(board.answer_at).cloned());
                    if let (Some(question), Some(answer)) = (board.run.question.clone(), answer) {
                        tell(Command::Answer {
                            question_id: question.id,
                            answer: Some(answer),
                        });
                    }
                }
                // With nothing open the arrows walk the lines already sent.
                Key::Up => board.recall(cx.app(), 1),
                Key::Down => board.recall(cx.app(), -1),
                // Scrolling, as legacy binds it: one screen at a time, and both
                // ends of the transcript on the keys that say so.
                Key::PageUp => {
                    board.follow = false;
                    board.scroll.scroll_by(0.0, -10.0);
                }
                Key::PageDown => {
                    board.scroll.scroll_by(0.0, 10.0);
                }
                Key::Home => {
                    board.follow = false;
                    board.scroll.scroll_to(0.0, 0.0);
                }
                Key::End => {
                    board.follow = true;
                    board.scroll.scroll_to_bottom();
                }
                Key::Enter if board.picker.is_some() => {
                    let target = board.chosen().flatten();
                    board.picker = None;
                    board.refresh_overlay(cx.app());
                    tell(Command::Attach { session: target });
                }
                Key::Escape if board.picker.is_some() || board.help => {
                    board.picker = None;
                    board.help = false;
                    board.refresh_overlay(cx.app());
                }
                // Esc stops a turn only on the second press: legacy arms it
                // first, so one stray key never kills a run.
                Key::Escape if board.run.busy => {
                    let command = esc_press(&mut board.armed, Instant::now());
                    if command.is_some() {
                        board.footer_left.set_text(footer_for(&board.run));
                        tell(Command::Stop);
                    } else {
                        board.footer_left.set_text("esc again to stop".to_owned());
                        cx.app().request_redraw();
                    }
                }
                other => {
                    if let Some(command) = key_command(&board.run, other) {
                        tell(command);
                    }
                }
            }
        });
    }

    // The pointer: a click opens the row under it, the way legacy does.
    {
        let board = Rc::clone(&board);
        app.on_mouse(move |cx, event| {
            if !matches!(event.kind, MouseEventKind::Down(MouseButton::Left)) {
                return;
            }
            let Ok(board) = board.try_borrow() else {
                return;
            };
            board.click(cx.app(), f64::from(event.x), f64::from(event.y));
        });
    }

    // A paste: long ones fold to a marker, and the text is kept for the send.
    {
        let board = Rc::clone(&board);
        app.on_paste(move |cx, text| {
            let Ok(mut board) = board.try_borrow_mut() else {
                return;
            };
            if board.search.is_some() {
                board.search_input.insert(text);
            } else {
                match board.fold_paste(text) {
                    Some(marker) => {
                        board.input.insert(marker);
                    }
                    None => {
                        board.input.insert(text);
                    }
                }
            }
            cx.app().request_redraw();
        });
    }

    // The tick: whatever the host said since the last paint. It also arms the
    // frame loop while a turn is open, because a timer alone does not keep
    // frames coming: an animation does, at the app's frame rate.
    {
        let shared = Rc::clone(&board);
        let shared_session = Rc::clone(&session);
        let tell = Rc::clone(&tell);
        let watching = Rc::new(Cell::new(false));
        app.set_interval(TICK, move |cx| {
            let Ok(mut board) = shared.try_borrow_mut() else {
                return;
            };
            let app = cx.app();
            board.sync_slash(app);
            board.fit(app);
            board.pulse(app);
            board.ask_search(app);
            board.expire_notices();
            if let Some(query) = board.take_search() {
                tell(Command::Search(query));
            }
            drain(app, &mut board, &shared_session);
            // A running turn streams, and a stream is only visible if frames
            // keep coming between keystrokes.
            if board.run.busy && !watching.replace(true) {
                let board = Rc::clone(&shared);
                let session = Rc::clone(&shared_session);
                let watching = Rc::clone(&watching);
                app.animate(move |cx, _since| {
                    let Ok(mut board) = board.try_borrow_mut() else {
                        return true;
                    };
                    let app = cx.app();
                    board.fit(app);
                    board.pulse(app);
                    drain(app, &mut board, &session);
                    if board.run.busy {
                        return true;
                    }
                    watching.set(false);
                    app.request_redraw();
                    false
                });
            }
        });
    }
}

/// Applies every change the host has sent since the last call, and asks for a
/// frame when at least one landed.
fn drain(app: &App, board: &mut Board, session: &Rc<RefCell<Session>>) {
    let mut painted = false;
    loop {
        let next = session.borrow_mut().poll();
        match next {
            Next::Change(change) => {
                board.apply(app, change);
                painted = true;
            }
            Next::Idle | Next::Closed => break,
        }
    }
    if painted {
        app.request_redraw();
    }
}

/// What the empty state says under the product name: what the host is and
/// which chat is open.
fn headline_for(head: Option<&Head>) -> String {
    match head {
        Some(head) => {
            let model = head.model.trim();
            let name = if head.title.trim().is_empty() {
                head.id.as_str()
            } else {
                head.title.trim()
            };
            if model.is_empty() {
                name.to_owned()
            } else {
                format!("{model} · {name}")
            }
        }
        None => "connecting".to_owned(),
    }
}

/// The hairline that replaces the greeting once the chat has entries: the chat
/// on the left, the model on the right, one dim rule between them.
fn hairline_for(head: Option<&Head>, width: usize) -> String {
    let width = width.max(24);
    let title = head
        .map(|head| head.title.trim())
        .filter(|title| !title.is_empty())
        .or_else(|| head.map(|head| head.id.as_str()))
        .unwrap_or("chat");
    let model = head.map(|head| head.model.trim()).unwrap_or("");
    let left = clip_to(title, (width / 2).saturating_sub(2));
    let right = clip_to(model, width / 3);
    // The rule has to reach the transcript's right edge: a fill guessed while
    // the right-hand text was missing left the line short of it.
    let left_width = left.chars().count();
    let right_width = right.chars().count();
    if right.is_empty() {
        let fill = width.saturating_sub(left_width + 7).max(1);
        format!("── {left} {} ──", "─".repeat(fill))
    } else {
        let fill = width.saturating_sub(left_width + right_width + 9).max(1);
        format!("── {left} {} {right} ──", "─".repeat(fill))
    }
}

/// Cuts a string to `max` columns, marking the cut.
fn clip_to(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max || max == 0 {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(max.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// The single line under the composer that says what the surface is doing.
/// The pulse of the marker while a turn runs, one frame per tick.
const PULSE: [&str; 4] = ["❖", "✦", "✧", "✦"];

/// The single line under the composer that says what the surface is doing.
fn footer_for(run: &RunView) -> String {
    if run.busy {
        format!("{} working (esc to stop)", PULSE[0])
    } else if run.queued > 0 {
        format!("{} queued", run.queued)
    } else {
        // Legacy leaves the left side empty when nothing is happening: a word
        // that only says "nothing" is noise, not status.
        String::new()
    }
}

/// The right-hand side of the status row, as legacy words it: the model, the
/// effort it runs with, and where the context stands.
fn meta_for(head: Option<&Head>) -> String {
    let Some(head) = head else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    let model = head.model.trim();
    if !model.is_empty() {
        parts.push(model.to_owned());
    }
    if let Some(reasoning) = head.reasoning.as_deref().map(str::trim)
        && !reasoning.is_empty()
    {
        parts.push(reasoning.to_owned());
    }
    if let Some(context) = context_of(head.context_tokens, head.context_window) {
        parts.push(context);
    }
    parts.join(" · ")
}

/// `%47 (12.4k)`, or `Context 12.4k` when the host has no window to compare
/// against - legacy's own wording.
fn context_of(tokens: Option<i64>, window: Option<i64>) -> Option<String> {
    let tokens = tokens?;
    let amount = if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    };
    Some(match window {
        Some(window) if window > 0 => {
            format!(
                "%{} ({amount})",
                (tokens as f64 / window as f64 * 100.0).round() as i64
            )
        }
        _ => format!("Context {amount}"),
    })
}

/// `2026-11-30T07:00:00.000Z` -> `2026-11-30 07:00`: no clock crate, and a
/// chat list only needs enough to tell two rows apart.
fn when_of(updated_at: &str) -> String {
    match updated_at.split_once('T') {
        Some((date, time)) => {
            let minutes = time.get(..5).unwrap_or(time);
            format!("{date} {minutes}")
        }
        None => updated_at.to_owned(),
    }
}

/// The raw text an entry holds, used for markdown and for streamed appends.
fn text_of_entry(entry: &Entry) -> String {
    match entry {
        Entry::User { text } | Entry::Assistant { text } => text.clone(),
        Entry::Notice { text, .. } => text.clone(),
        Entry::Reasoning { text, .. } => text.clone(),
        Entry::Divider { text } => text.clone().unwrap_or_default(),
        Entry::Compaction { .. } => String::new(),
        Entry::Tool(tool) => tool
            .title
            .clone()
            .or_else(|| tool.command.clone())
            .unwrap_or_else(|| tool.name.clone()),
    }
}

/// A transcript row, with the gutter legacy uses: the prompt in the accent for
/// a turn the operator wrote, the bullet for a tool, the corner for its output.
fn content_of(entry: &Entry, expanded: bool) -> Content {
    match entry {
        Entry::User { text } => vec![Span::raw("› ").fg(ACCENT), Span::raw(text.clone())].into(),
        Entry::Assistant { text } => text.clone().into(),
        Entry::Notice { text, tone } => match tone {
            Some(Tone::Failure) => {
                vec![Span::raw("✗ ").fg(Color::RED), Span::raw(text.clone())].into()
            }
            Some(Tone::Warn) => {
                vec![Span::raw("! ").fg(Color::YELLOW), Span::raw(text.clone())].into()
            }
            _ => vec![Span::raw("· ").dim(), Span::raw(text.clone())].into(),
        },
        // Legacy draws a divider as a label inside a rule, centred.
        Entry::Divider { text } => match text {
            Some(text) => format!("── {text} ──").dim().into(),
            None => "──".dim().into(),
        },
        // A thought is a header, not a wall of text: legacy folds the body and
        // leaves "Thought for 1.2s", with the marker in the accent.
        Entry::Reasoning { text, duration_ms } => {
            let header = match duration_ms {
                Some(ms) => format!("Thought for {}", duration(*ms)),
                None => "Thinking…".to_owned(),
            };
            let mut spans = vec![Span::raw("❖ ").fg(ACCENT), Span::raw(header).dim()];
            // Ctrl+O opens the chain of thought, the way legacy unfolds it.
            if expanded && !text.trim().is_empty() {
                for line in text.lines().take(40) {
                    spans.push(Span::raw(format!("\n  {line}")).dim());
                }
            }
            spans.into()
        }
        Entry::Compaction {
            status,
            before_tokens,
            after_tokens,
            ..
        } => format!(
            "── compaction {} · {} → {} ──",
            match status {
                session::Compaction::Running => "running",
                session::Compaction::Done => "done",
                session::Compaction::Failed => "failed",
            },
            before_tokens.map_or_else(|| "?".to_owned(), tokens),
            after_tokens.map_or_else(|| "?".to_owned(), tokens),
        )
        .dim()
        .into(),
        Entry::Tool(tool) => tool_content(tool, expanded),
    }
}

/// A tool call and what it printed, on the legacy gutter.
fn tool_content(tool: &Tool, expanded: bool) -> Content {
    let running = tool.state == ToolState::Running;
    let command = match (&tool.title, &tool.command) {
        (Some(title), _) => title.clone(),
        (None, Some(command)) => preview(command),
        (None, None) => tool.name.clone(),
    };
    let mut spans = vec![
        // The marker is the one place the accent moves: a call in flight.
        Span::raw("● ").fg(if running {
            ACCENT
        } else {
            Color::DEFAULT_FOREGROUND
        }),
        Span::raw(command),
    ];
    if let Some(ms) = tool.duration_ms {
        spans.push(Span::raw(format!("  {}", duration(ms))).dim());
    }
    if running {
        spans.push(Span::raw("  running").fg(ACCENT));
    } else if tool.state == ToolState::Preparing {
        spans.push(Span::raw("  preparing").dim());
    }
    let result = tool.output.trim_end();
    if !running && !result.is_empty() {
        if expanded {
            // Ctrl+O: the whole output, on the legacy gutter.
            for (position, line) in result.lines().take(40).enumerate() {
                let gutter = if position == 0 { "\n └  " } else { "\n    " };
                spans.push(Span::raw(gutter).dim());
                spans.push(Span::raw(line.to_owned()).dim());
            }
        } else {
            // One preview line: the full output is a detail view, not a
            // transcript row.
            let first = result.lines().next().unwrap_or("");
            let more = result.lines().count() > 1;
            spans.push(Span::raw("\n └  ").dim());
            spans.push(Span::raw(clip_to(first, 220)).dim());
            if more {
                spans.push(Span::raw(" …").dim());
            }
        }
    }
    spans.into()
}

/// `1.2s` under a minute, `2m 3s` over it, as legacy formats a thought.
fn duration(ms: i64) -> String {
    let seconds = (ms.max(0) as f64) / 1000.0;
    if seconds < 60.0 {
        format!("{seconds:.1}s")
    } else {
        let minutes = (seconds / 60.0).floor() as i64;
        format!("{minutes}m {:.0}s", seconds - (minutes as f64) * 60.0)
    }
}

fn preview(command: &str) -> String {
    let first = command.lines().next().unwrap_or("");
    clipped(first, 1).into_iter().next().unwrap_or_default()
}

/// The first `limit` lines, with a marker when something was left out. A tool
/// that printed ten thousand lines must not push the conversation off screen.
fn clipped(text: &str, limit: usize) -> Vec<String> {
    let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
    if lines.len() > limit {
        lines.truncate(limit);
        lines.push("…".to_owned());
    }
    lines
}

fn tokens(count: i64) -> String {
    if count >= 1000 {
        format!("{:.1}k", count as f64 / 1000.0)
    } else {
        count.to_string()
    }
}

/// Whether a row is background noise: a notice, a thought, a marker.
fn is_dim(entry: &Entry) -> bool {
    match entry {
        Entry::User { .. } | Entry::Assistant { .. } => false,
        Entry::Notice { tone, .. } => *tone != Some(Tone::Failure),
        Entry::Divider { .. } | Entry::Reasoning { .. } | Entry::Compaction { .. } => true,
        Entry::Tool(tool) => tool.state != ToolState::Running,
    }
}

/// A key, reduced to the decisions the surface makes about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    CtrlC,
    CtrlK,
    CtrlO,
    Enter,
    Up,
    Down,
    Left,
    Right,
    PageUp,
    Copy,
    PageDown,
    Home,
    End,
    Escape,
    Digit(u8),
    Other,
}

fn read_key(key: &KeyEvent) -> Key {
    // The names are opentui's: modifiers join with `+`, and Escape is `esc`.
    // `ctrl-c` and `escape` parse as nothing at all, which is how a key handler
    // ends up installed and never firing.
    if key.matches("ctrl+c") {
        Key::CtrlC
    } else if key.matches("ctrl+shift+c") {
        Key::Copy
    } else if key.matches("ctrl+k") {
        Key::CtrlK
    } else if key.matches("ctrl+o") {
        Key::CtrlO
    } else if key.matches("enter") {
        Key::Enter
    } else if key.matches("up") {
        Key::Up
    } else if key.matches("down") {
        Key::Down
    } else if key.matches("left") {
        Key::Left
    } else if key.matches("right") {
        Key::Right
    } else if key.matches("esc") {
        Key::Escape
    } else if key.matches("pageup") {
        Key::PageUp
    } else if key.matches("pagedown") {
        Key::PageDown
    } else if key.matches("home") {
        Key::Home
    } else if key.matches("end") {
        Key::End
    } else if key.matches("1") {
        Key::Digit(1)
    } else if key.matches("2") {
        Key::Digit(2)
    } else {
        Key::Other
    }
}

/// What a key asks the host to do. Quitting is not here: it needs the screen,
/// not the session.
/// How many entries and how many characters one approval preview shows.
const INPUT_ITEMS: usize = 6;
const INPUT_ITEMS_OPEN: usize = 40;
const INPUT_STRING: usize = 160;
const INPUT_STRING_OPEN: usize = 1_200;

/// A tool's input as one line, or as the tree it is when opened: legacy's own
/// `formatApprovalInput`, with the same fold points.
fn input_preview(value: &serde_json::Value, expanded: bool) -> String {
    render_input(value, 0, expanded)
}

fn render_input(value: &serde_json::Value, depth: usize, expanded: bool) -> String {
    let max_items = if expanded {
        INPUT_ITEMS_OPEN
    } else {
        INPUT_ITEMS
    };
    let max_string = if expanded {
        INPUT_STRING_OPEN
    } else {
        INPUT_STRING
    };
    match value {
        serde_json::Value::String(text) => {
            let chars = text.chars().count();
            let snippet = if chars > max_string {
                let head: String = text.chars().take(max_string).collect();
                format!("{head} [{chars} chars]")
            } else {
                text.clone()
            };
            serde_json::Value::String(snippet).to_string()
        }
        serde_json::Value::Array(items) => {
            let mut shown: Vec<String> = items
                .iter()
                .take(max_items)
                .map(|item| render_input(item, depth + 1, expanded))
                .collect();
            if items.len() > max_items {
                shown.push(format!("{} more", items.len() - max_items));
            }
            format!("[{}]", shown.join(", "))
        }
        serde_json::Value::Object(map) => {
            if map.is_empty() {
                return "{}".to_owned();
            }
            let mut shown: Vec<String> = map
                .iter()
                .take(max_items)
                .map(|(key, item)| {
                    format!(
                        "{}: {}",
                        serde_json::Value::String(key.clone()),
                        render_input(item, depth + 1, expanded)
                    )
                })
                .collect();
            if map.len() > max_items {
                shown.push(format!("{} more", map.len() - max_items));
            }
            if expanded {
                let indent = "  ".repeat(depth + 1);
                let close = "  ".repeat(depth);
                format!(
                    "{{\n{indent}{}\n{close}}}",
                    shown.join(&format!(",\n{indent}"))
                )
            } else {
                format!("{{{}}}", shown.join(", "))
            }
        }
        other => other.to_string(),
    }
}

/// Copies the mouse selection, and says so on the transcript: a copy with no
/// word back leaves the operator wondering whether it took.
fn copy_selection(board: &mut Board, app: &App, quiet_when_empty: bool) {
    let Some(text) = app.selected_text() else {
        if !quiet_when_empty {
            board.notify(app, "nothing is selected", "", Tone::Warn);
            app.request_redraw();
        }
        return;
    };
    let copied = app.copy_to_clipboard(&text);
    let count = text.chars().count();
    if copied {
        board.notify(app, &format!("copied {count} chars"), "", Tone::Info);
    } else {
        board.notify(
            app,
            "the clipboard did not take it",
            &format!("the selection is {count} chars"),
            Tone::Warn,
        );
    }
    app.request_redraw();
}

/// What one Esc press does: the first arms the stop, the second fires it.
///
/// Legacy arms before it stops (`Esc×2`), so a stray keypress in a running turn
/// never kills it. The flag is the whole state machine, and it lives here so a
/// test can pin both presses.
fn esc_press(armed: &mut Option<Instant>, now: Instant) -> Option<Command> {
    match *armed {
        Some(at) if now.duration_since(at) < ARM_WINDOW => {
            *armed = None;
            Some(Command::Stop)
        }
        // A press that arrives after the window starts over: legacy's timer
        // forgets the first one, so a stray key twenty seconds ago never turns
        // the next press into a stop.
        _ => {
            *armed = Some(now);
            None
        }
    }
}

fn key_command(run: &RunView, key: Key) -> Option<Command> {
    match key {
        // Esc never stops a turn on its own: the key handler arms it, so the
        // first press only says so. A second path here would make one press
        // kill the turn, which is what legacy's Esc twice exists to prevent.
        Key::Digit(number) => run.approval.as_ref().and_then(|approval| match number {
            1 => Some(Command::Approve {
                request_id: approval.id.clone(),
                allow: true,
            }),
            2 => Some(Command::Approve {
                request_id: approval.id.clone(),
                allow: false,
            }),
            _ => None,
        }),
        _ => None,
    }
}

/// What a submitted line means: the answer when the host is asking, a message
/// otherwise. An empty line is not a command.
fn submit_command(run: &RunView, text: &str) -> Option<Command> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    Some(match &run.question {
        Some(question) => Command::Answer {
            question_id: question.id.clone(),
            answer: Some(text.to_owned()),
        },
        None => Command::Send(text.to_owned()),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;
    use opentui::testing::TestApp;
    use session::Found;
    use session::{Approval, Question, Stream};

    fn screen(app: &TestApp) -> String {
        app.text()
    }

    /// The composer's rule: the one row that is nothing but a line. The
    /// hairline is a rule with a label, so it does not count.
    fn frame_position(rows: &[&str]) -> usize {
        rows.iter()
            .rposition(|row| {
                let trimmed = row.trim();
                !trimmed.is_empty() && trimmed.chars().all(|cell| cell == '─')
            })
            .expect("the composer rule is drawn")
    }

    fn turn(index: i64, text: &str) -> Change {
        Change::Append {
            index,
            entry: Entry::User {
                text: text.to_owned(),
            },
        }
    }

    fn approval() -> RunView {
        RunView {
            busy: true,
            queued: 0,
            approval: Some(Approval {
                id: "approval-7".to_owned(),
                tool: "execute_command".to_owned(),
                title: None,
                command: Some("rm -rf build/".to_owned()),
                input: None,
                reason: Some("destructive command".to_owned()),
            }),
            question: None,
            save_error: None,
        }
    }

    /// The surface fills the window and the composer owns the bottom, with one
    /// empty row between it and the conversation.
    #[test]
    fn the_composer_sits_at_the_bottom_of_the_window() {
        let app = TestApp::new(60, 16);
        let _board = Board::build(&app);
        let text = screen(&app);
        let rows: Vec<&str> = text.lines().collect();
        // The screen's own bottom padding does not paint, so the text ends one
        // row short of the window.
        assert!(rows.len() >= 14, "the surface fills the window: {text}");

        let composer = frame_position(&rows);
        assert!(
            composer >= rows.len() / 2,
            "the composer belongs in the bottom half, found at {composer}: {text}"
        );
        assert_eq!(
            rows[composer - 1].trim(),
            "",
            "one row of air above the composer, found {:?}: {text}",
            rows[composer - 1]
        );
        let last = rows
            .iter()
            .rposition(|row| !row.trim().is_empty())
            .expect("something is painted");
        assert!(
            (composer + 1..=composer + 3).contains(&last),
            "the composer and its status row close the screen: {text}"
        );
    }

    /// A notification is a component in the top-right corner: a title, a
    /// description, and a rule over it in the tone's colour. It never takes a
    /// line of the conversation.
    #[test]
    fn a_notice_sits_in_the_top_right_corner() {
        let app = TestApp::new(90, 24);
        let mut board = Board::build(&app);
        board.notify(
            &app,
            "this chat is not being saved",
            "the disk said no",
            Tone::Failure,
        );
        let text = screen(&app);
        let rows: Vec<&str> = text.lines().collect();
        let title = rows
            .iter()
            .position(|row| row.contains("this chat is not being saved"))
            .expect("the notice is on screen");
        assert!(title <= 2, "the notice sits at the top: {title}");
        let column = rows[title].find("this chat").unwrap_or_default();
        assert!(column > 40, "and on the right: column {column}\n{text}");
        assert!(text.contains("the disk said no"), "{text}");
        // The rule over it is the tone's: a failure is red.
        let above = rows[title - 1];
        assert!(
            above.contains('─'),
            "the notice carries a rule over it: {text}"
        );
    }

    /// The host's save failure becomes that notice, once.
    #[test]
    fn a_save_error_becomes_one_notice() {
        let app = TestApp::new(90, 24);
        let mut board = Board::build(&app);
        let run = RunView {
            busy: false,
            save_error: Some("disk full".to_owned()),
            ..RunView::default()
        };
        board.apply(&app, Change::Run(run.clone()));
        board.apply(&app, Change::Run(run));
        let text = screen(&app);
        assert_eq!(
            text.matches("this chat is not being saved").count(),
            1,
            "one failure, one notice: {text}"
        );
    }

    /// The approval panel shows what the tool was asked to do, not only the
    /// command line: a write call's path is the thing being approved.
    #[test]
    fn the_approval_panel_shows_the_tool_input() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        let mut run = approval();
        if let Some(approval) = run.approval.as_mut() {
            approval.command = None;
            approval.input = Some(serde_json::json!({
                "path": "notes/todo.md",
                "content": "short",
            }));
        }
        board.apply(&app, Change::Run(run));
        let text = screen(&app);
        assert!(text.contains("\"path\""), "{text}");
        assert!(text.contains("notes/todo.md"), "{text}");
        assert!(text.contains("\"content\""), "{text}");

        board.expand = true;
        board.refresh_overlay(&app);
        let text = screen(&app);
        assert!(
            text.contains("\"path\""),
            "the input survives the open: {text}"
        );
    }

    /// A pasted log folds to one marker in the composer, and the host still
    /// receives the whole thing.
    #[test]
    fn a_long_paste_folds_and_comes_back_on_send() {
        let app = TestApp::new(80, 20);
        let mut board = Board::build(&app);
        let log = "line\n".repeat(400);
        assert!(
            board.fold_paste("short").is_none(),
            "a short paste stays whole"
        );
        let marker = board.fold_paste(&log).expect("the long paste folds");
        assert!(marker.contains("chars"), "{marker}");
        let line = format!("bak {marker}");
        let expanded = board.expand_pastes(&line);
        assert!(expanded.starts_with("bak line"), "{expanded}");
        assert_eq!(expanded.chars().count(), 4 + log.chars().count());
    }

    /// `/theme` walks dark, light, system and back, and tells the client where
    /// to remember the choice.
    #[test]
    fn theme_cycles_and_is_remembered() {
        let app = TestApp::new(80, 20);
        let mut board = Board::build(&app);
        let seen = Rc::new(RefCell::new(Vec::new()));
        {
            let seen = Rc::clone(&seen);
            board.save_theme = Some(Box::new(move |name| {
                seen.borrow_mut().push(name.to_owned())
            }));
        }
        assert_eq!(board.theme_name.borrow().as_str(), "dark");
        for expected in ["light", "system", "dark"] {
            assert_eq!(board.slash(&app, "/theme"), None, "a view setting");
            assert_eq!(board.theme_name.borrow().as_str(), expected);
        }
        assert_eq!(&*seen.borrow(), &["light", "system", "dark"]);
    }

    /// The rule over the transcript reaches its right edge, whether or not the
    /// host has named a model yet.
    #[test]
    fn the_hairline_spans_the_transcript() {
        let app = TestApp::new(80, 20);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Head(Head {
                id: "ses-1".to_owned(),
                title: "cpu disk ram".to_owned(),
                model: String::new(),
                provider: String::new(),
                reasoning: None,
                context_tokens: None,
                context_window: None,
            }),
        );
        board.apply(&app, turn(0, "hello"));
        let _ = screen(&app);
        board.fit(&app);
        let text = screen(&app);
        let rows: Vec<&str> = text.lines().collect();
        let hairline = rows
            .iter()
            .position(|row| row.trim_start().starts_with("──"))
            .expect("the rule is drawn");
        let rule = rows[hairline].trim();
        let composer = rows[frame_position(&rows)].trim();
        assert_eq!(
            rule.chars().count(),
            composer.chars().count(),
            "the rule spans the transcript: {text}"
        );
    }

    /// Markdown as the host's answers actually use it: headings, a list, a
    /// quote, inline code, a fenced block and a table.
    #[test]
    fn an_answer_renders_markdown_blocks() {
        let app = TestApp::new(90, 30);
        let mut board = Board::build(&app);
        let body = "# Heading\n\n- one\n- two\n\n> quote line\n\nKod: `df -h`\n\n```sh\ndf -h\n```\n\n| disk | usage |\n|---|---|\n| / | 55% |\n";
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Assistant {
                    text: body.to_owned(),
                },
            },
        );
        let text = screen(&app);
        println!("=== markdown ===\n{text}\n=== end ===");
        for needle in ["Heading", "one", "quote line", "df -h", "55%"] {
            assert!(text.contains(needle), "{needle} is rendered: {text}");
        }
        assert!(!text.contains("```"), "the fence is gone: {text}");
    }

    /// The status row carries the host's own numbers: the model, the effort it
    /// runs with, and where the context stands.
    #[test]
    fn the_status_row_names_the_model_and_the_context() {
        let app = TestApp::new(90, 20);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Head(Head {
                id: "ses-1".to_owned(),
                title: "cpu disk ram".to_owned(),
                model: "test-model".to_owned(),
                provider: "mock".to_owned(),
                reasoning: Some("medium".to_owned()),
                context_tokens: Some(12_400),
                context_window: Some(200_000),
            }),
        );
        let text = screen(&app);
        assert!(text.contains("test-model · medium"), "{text}");
        assert!(text.contains("%6 (12.4k)"), "{text}");
    }

    /// The greeting sits at the top and is centred across, well clear of the
    /// composer.
    #[test]
    fn the_greeting_sits_at_the_top_centred_across() {
        let app = TestApp::new(60, 20);
        let _board = Board::build(&app);
        let text = screen(&app);
        let rows: Vec<&str> = text.lines().collect();
        let greeting = format!("OpenButler {}", env!("CARGO_PKG_VERSION"));
        let index = rows
            .iter()
            .position(|row| row.contains(greeting.as_str()))
            .expect("the greeting is on screen");
        assert!(
            index <= 3,
            "the greeting belongs at the top, found at {index}: {text}"
        );

        let row = rows[index];
        let lead = row.chars().take_while(|cell| *cell == ' ').count();
        let visible = row.trim_end().chars().count();
        let length = visible - lead;
        let expected = (60 - length) / 2;
        assert!(
            lead.abs_diff(expected) <= 2,
            "the greeting is centred across, lead {lead} vs expected {expected}: {text}"
        );

        let composer = frame_position(&rows);
        assert!(
            composer - index >= 6,
            "the greeting keeps its distance from the composer: {text}"
        );
    }

    /// The theme is part of the design: nothing fills a background and the
    /// composer has no blue focus ring. Pinned at the source because colour
    /// does not survive a text snapshot.
    #[test]
    fn the_theme_fills_nothing_and_has_no_blue_focus() {
        // Every palette carries the same rules: the surface decides them, not
        // the palette.
        for name in THEMES {
            let theme = palette(name);
            assert_eq!(theme.input_bg, Color::TRANSPARENT, "{name}");
            assert_eq!(theme.input_focused_bg, Color::TRANSPARENT, "{name}");
            assert_eq!(theme.focus, Color::DEFAULT_FOREGROUND, "{name}");
            assert_eq!(theme.cursor, Color::DEFAULT_FOREGROUND, "{name}");
            assert_eq!(theme.accent, ACCENT, "{name}");
        }
        let theme = palette("dark");
        assert_eq!(theme.input_bg, Color::TRANSPARENT);
        assert_eq!(theme.input_focused_bg, Color::TRANSPARENT);
        assert_eq!(theme.focus, Color::DEFAULT_FOREGROUND);
        assert_eq!(theme.cursor, Color::DEFAULT_FOREGROUND);
    }

    /// The greeting welcomes; the first turn is what it welcomes you to, and it
    /// leaves the moment there is one.
    #[test]
    fn the_first_turn_takes_the_greeting_away() {
        let app = TestApp::new(60, 16);
        let mut board = Board::build(&app);
        let greeting = format!("OpenButler {}", env!("CARGO_PKG_VERSION"));
        assert!(
            screen(&app).contains(greeting.as_str()),
            "the greeting is there at the start: {}",
            screen(&app)
        );

        board.apply(&app, turn(0, "cpu disk ram"));
        let after = screen(&app);
        assert!(
            !after.contains("Type a message or /help"),
            "the empty state must leave on the first turn: {after}"
        );
        assert!(after.contains("› cpu disk ram"), "{after}");
    }

    /// A long conversation keeps the newest turn in view.
    #[test]
    fn a_long_conversation_keeps_the_newest_turn_in_view() {
        let app = TestApp::new(60, 16);
        let mut board = Board::build(&app);
        // Twenty turns against a twelve-row transcript area: the front has to
        // go, and the back has to stay.
        for index in 0..20 {
            board.apply(&app, turn(index, &format!("turn {index}")));
        }
        let text = screen(&app);
        assert!(
            text.contains("turn 19"),
            "the newest turn is visible: {text}"
        );
        assert!(!text.contains("turn 0"), "the oldest scrolled off: {text}");
    }

    /// Streaming text grows the row the host named. Without it the answer
    /// arrives all at once at the end, which is not what a reader calls live.
    #[test]
    fn a_text_delta_grows_the_answer_row() {
        let app = TestApp::new(60, 16);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 4,
                entry: Entry::Assistant {
                    text: "checking".to_owned(),
                },
            },
        );
        board.apply(
            &app,
            Change::AppendText {
                index: 4,
                delta: " the disks".to_owned(),
                stream: Stream::Text,
            },
        );
        let text = screen(&app);
        assert!(text.contains("checking the disks"), "{text}");
    }

    /// An approval is a box with the command, the reason and the two answers.
    #[test]
    fn an_approval_shows_the_command_and_the_keys() {
        let app = TestApp::new(70, 18);
        let mut board = Board::build(&app);
        board.apply(&app, Change::Run(approval()));
        let text = screen(&app);
        assert!(text.contains("$ rm -rf build/"), "{text}");
        assert!(text.contains("destructive command"), "{text}");
        assert!(text.contains("1. allow"), "{text}");
        assert!(text.contains("2. deny"), "{text}");
    }

    /// Without an approval the box is not on screen at all.
    #[test]
    fn an_idle_run_has_no_box() {
        let app = TestApp::new(70, 18);
        let mut board = Board::build(&app);
        board.apply(&app, Change::Run(approval()));
        board.apply(&app, Change::Run(RunView::default()));
        let text = screen(&app);
        assert!(!text.contains("1. allow"), "{text}");
    }

    /// A question lists its options in order, and the composer is still there
    /// to take a free answer.
    #[test]
    fn a_question_lists_its_options() {
        let app = TestApp::new(70, 18);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Run(RunView {
                busy: true,
                queued: 0,
                approval: None,
                question: Some(Question {
                    id: "q-1".to_owned(),
                    text: "Which version?".to_owned(),
                    options: vec!["0.0.8".to_owned(), "0.1.0".to_owned()],
                }),
                save_error: None,
            }),
        );
        let text = screen(&app);
        assert!(text.contains("Which version?"), "{text}");
        assert!(text.contains("1. 0.0.8"), "{text}");
        assert!(text.contains("2. 0.1.0"), "{text}");
        assert!(text.contains("Type a message"), "{text}");
    }

    /// A refusal or a lost connection is a notice in the corner, not a silent
    /// screen and not a turn in the conversation.
    #[test]
    fn a_problem_is_a_notice() {
        let app = TestApp::new(70, 18);
        let mut board = Board::build(&app);
        board.apply(&app, Change::Problem("the host is not running".to_owned()));
        let text = screen(&app);
        let rows: Vec<&str> = text.lines().collect();
        let line = rows
            .iter()
            .position(|row| row.contains("the host is not running"))
            .expect("the notice is on screen");
        let column = rows[line].find("the host").unwrap_or_default();
        assert!(column >= 20, "the notice sits in the corner: {text}");
        assert!(line <= 3, "and at the top: {text}");
    }

    /// A tool row carries the call, its duration and its output on the gutter.
    #[test]
    fn a_tool_row_carries_its_name_and_its_output() {
        let app = TestApp::new(70, 18);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Tool(Tool {
                    name: "execute_command".to_owned(),
                    title: None,
                    command: Some("uname -srm".to_owned()),
                    output: "Linux 6.8.0 aarch64".to_owned(),
                    state: ToolState::Done,
                    duration_ms: Some(400),
                }),
            },
        );
        let text = screen(&app);
        assert!(text.contains("● uname -srm"), "{text}");
        assert!(text.contains("0.4s"), "{text}");
        assert!(text.contains("└  Linux 6.8.0 aarch64"), "{text}");
    }

    /// The hint says what the surface is doing, so the operator never has to
    /// guess whether the host is working - and says nothing when it is not,
    /// because a word that only means "nothing" is noise.
    #[test]
    fn the_hint_says_what_the_surface_is_doing() {
        let app = TestApp::new(70, 18);
        let mut board = Board::build(&app);
        assert!(
            !screen(&app).contains("ready"),
            "an idle surface says nothing: {}",
            screen(&app)
        );

        board.apply(
            &app,
            Change::Run(RunView {
                busy: true,
                ..RunView::default()
            }),
        );
        assert!(
            screen(&app).contains("working (esc to stop)"),
            "{}",
            screen(&app)
        );
    }

    /// The number key answers with the id the host wrote, not one of our own:
    /// the host keys its pending approvals by that id.
    #[test]
    fn an_approval_key_answers_with_the_hosts_id() {
        let run = approval();
        assert_eq!(
            key_command(&run, Key::Digit(1)),
            Some(Command::Approve {
                request_id: "approval-7".to_owned(),
                allow: true
            })
        );
        assert_eq!(
            key_command(&run, Key::Digit(2)),
            Some(Command::Approve {
                request_id: "approval-7".to_owned(),
                allow: false
            })
        );
    }

    /// A digit with nothing pending is not a decision, and must not be sent as
    /// an empty one.
    #[test]
    fn a_digit_without_an_approval_does_nothing() {
        assert_eq!(key_command(&RunView::default(), Key::Digit(1)), None);
    }

    /// Escape arms the stop first and fires it on the second press, and does
    /// nothing when the host is idle.
    #[test]
    fn escape_arms_before_it_stops() {
        let start = Instant::now();
        let mut armed = None;
        assert_eq!(
            esc_press(&mut armed, start),
            None,
            "the first press only arms"
        );
        assert!(armed.is_some());
        assert_eq!(
            esc_press(&mut armed, start + Duration::from_millis(300)),
            Some(Command::Stop)
        );
        assert!(armed.is_none(), "the second press disarms");
        // A press after the window starts over instead of stopping.
        let late = start + ARM_WINDOW + Duration::from_secs(1);
        assert_eq!(esc_press(&mut armed, late), None, "a stale arm never stops");
    }

    /// A submitted line is a message, or the answer when the host is asking.
    /// An empty line is neither.
    #[test]
    fn a_submitted_line_is_a_message_or_an_answer() {
        let idle = RunView::default();
        assert_eq!(
            submit_command(&idle, "  disk free  "),
            Some(Command::Send("disk free".to_owned()))
        );
        assert_eq!(submit_command(&idle, "   "), None);

        let asking = RunView {
            question: Some(Question {
                id: "q-1".to_owned(),
                text: "Which version?".to_owned(),
                options: Vec::new(),
            }),
            ..RunView::default()
        };
        assert_eq!(
            submit_command(&asking, "0.0.8"),
            Some(Command::Answer {
                question_id: "q-1".to_owned(),
                answer: Some("0.0.8".to_owned())
            })
        );
    }

    /// The physical keys the surface listens for are the ones it names.
    #[test]
    fn read_key_names_the_keys_it_listens_for() {
        let key = |name: &str| KeyEvent::from_shortcut(name).expect("a known shortcut");
        assert_eq!(read_key(&key("ctrl+c")), Key::CtrlC);
        assert_eq!(read_key(&key("esc")), Key::Escape);
        assert_eq!(read_key(&key("ctrl+shift+c")), Key::Copy);
        assert_eq!(read_key(&key("1")), Key::Digit(1));
        assert_eq!(read_key(&key("2")), Key::Digit(2));
        assert_eq!(read_key(&key("a")), Key::Other);
    }

    /// A background on a view over text: does it hide the glyphs under it?
    #[test]
    fn a_covered_cell_is_blank() {
        let app = TestApp::new(20, 4);
        let text = Text::new(&app, "hello world")
            .absolute()
            .position(Edge::Top, 0)
            .position(Edge::Left, 0);
        app.root().add(&text);
        let cover = View::new(&app)
            .absolute()
            .position(Edge::Top, 0)
            .position(Edge::Left, 0)
            .width(10)
            .height(1)
            .bg(Color::hex(0x1e1e1e));
        app.root().add(&cover);
        let screen = app.text();
        println!("=== cover ===\n{screen}");
        assert!(
            !screen.contains("hello"),
            "a filled view must hide the text under it: {screen}"
        );
    }

    /// One user turn on its own: the first row of a conversation must draw.
    #[test]
    fn a_lone_user_turn_draws() {
        let app = TestApp::new(60, 16);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Head(Head {
                id: "ses-1".to_owned(),
                title: "cpu disk ram".to_owned(),
                model: "test-model".to_owned(),
                provider: "mock".to_owned(),
                reasoning: Some("medium".to_owned()),
                context_tokens: Some(12_400),
                context_window: Some(200_000),
            }),
        );
        board.apply(&app, turn(0, "cpu disk ram stats now"));
        let text = screen(&app);
        println!("=== lone ===\n{text}");
        assert!(text.contains("cpu disk ram stats now"), "{text}");
    }

    /// A short conversation sits on the composer, the way legacy's transcript
    /// does, instead of hanging from the top of an empty screen.
    #[test]
    fn a_short_conversation_sits_on_the_composer() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(&app, turn(0, "cpu disk ram"));
        let _ = screen(&app);
        board.fit(&app);
        let text = screen(&app);
        let rows: Vec<&str> = text.lines().collect();
        let user = rows
            .iter()
            .position(|row| row.contains("cpu disk ram"))
            .expect("the turn is on screen");
        let composer = frame_position(&rows);
        assert_eq!(
            composer - user,
            2,
            "the turn sits right above the composer: {text}"
        );
    }

    /// A thought is one header line: the chain of thought behind it is not
    /// dumped into the transcript the way a log would.
    #[test]
    fn a_thought_is_one_header_and_no_body() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 0,
                entry: Entry::Reasoning {
                    text: "secret chain of thought".to_owned(),
                    duration_ms: Some(1170),
                },
            },
        );
        let text = screen(&app);
        assert!(text.contains("Thought for 1.2s"), "{text}");
        assert!(
            !text.contains("secret chain"),
            "the body stays folded: {text}"
        );
    }

    /// An answer is rendered as markdown, not printed with its asterisks.
    #[test]
    fn an_answer_is_markdown() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 0,
                entry: Entry::Assistant {
                    text: "Specs **4 vCPU**.\n\n- RAM 8 GiB".to_owned(),
                },
            },
        );
        let text = screen(&app);
        assert!(text.contains("Specs 4 vCPU."), "{text}");
        assert!(text.contains("RAM 8 GiB"), "{text}");
        assert!(!text.contains("**"), "the markdown is rendered: {text}");
    }

    /// Up and down walk the lines already sent, and the draft comes back at the
    /// end, the way a shell recalls history.
    #[test]
    fn the_history_recalls_what_was_sent() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.remember("first");
        board.remember("second");
        board.input().set_text("half-written");

        board.recall(&app, 1);
        assert_eq!(board.input().text(), "second");
        board.recall(&app, 1);
        assert_eq!(board.input().text(), "first");
        board.recall(&app, -1);
        assert_eq!(board.input().text(), "second");
        board.recall(&app, -1);
        assert_eq!(board.input().text(), "half-written");
    }

    /// A turn written while the model is busy says so above the composer.
    #[test]
    fn a_queued_turn_is_on_screen() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Run(RunView {
                busy: true,
                queued: 2,
                ..RunView::default()
            }),
        );
        let text = screen(&app);
        assert!(text.contains("2 queued"), "{text}");
        assert!(text.contains("sends on the next gap"), "{text}");
    }

    /// Ctrl+O opens a tool's whole output and folds it back: the transcript
    /// carries one preview line until it is asked for more.
    #[test]
    fn ctrl_o_opens_a_tool_output() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 0,
                entry: Entry::Tool(Tool {
                    name: "execute_command".to_owned(),
                    title: None,
                    command: Some("df -h".to_owned()),
                    output: "line one\nline two".to_owned(),
                    state: ToolState::Done,
                    duration_ms: Some(10),
                }),
            },
        );
        let folded = screen(&app);
        assert!(!folded.contains("line two"), "folded: {folded}");

        board.expand = true;
        board.rebuild(&app);
        let open = screen(&app);
        assert!(open.contains("line two"), "opened: {open}");
    }

    /// `/search` opens the modal, empties the composer into it, and the host's
    /// answer lands in the modal - a query is not a turn.
    #[test]
    fn the_search_modal_shows_the_hosts_answer() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.input().set_text("quantum computing");
        assert_eq!(board.slash(&app, "/search"), None);
        assert!(board.search.is_some(), "the modal opens");
        assert_eq!(board.input().text(), "", "the composer is handed over");

        board.apply(
            &app,
            Change::Search(Found {
                lines: vec![
                    "Search \"quantum computing\" · 3 matches · relaxed · 2 ms".to_owned(),
                    "ses-1 entry 12 quantum computing".to_owned(),
                    "searched quantum, computing".to_owned(),
                ],
                total: 3,
            }),
        );
        let text = screen(&app);
        assert!(text.contains("ses-1 entry 12 quantum computing"), "{text}");
        assert!(text.contains("search"), "the title is on screen: {text}");
        // The host words a whole screen for its own pager. A modal has its own
        // title and its own count, so those two lines are not shown twice.
        assert!(
            !text.contains("relaxed · 2 ms"),
            "the host header is dropped: {text}"
        );
        assert!(
            !text.contains("searched quantum"),
            "the host footer is dropped: {text}"
        );
        assert!(text.contains("3 matches"), "the count is ours: {text}");
    }

    /// One keystroke burst makes one query: the modal waits for a quiet period
    /// before it asks again.
    #[test]
    fn the_search_waits_for_a_quiet_period() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.open_search(&app);
        board.search_input.set_value("disk");

        board.ask_search(&app);
        assert_eq!(board.take_search(), None, "the edit only starts the clock");
        board.ask_search(&app);
        assert_eq!(board.take_search(), None, "still inside the quiet period");
    }

    /// Esc closes the modal and gives the composer back.
    #[test]
    fn escape_closes_the_search_modal() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.open_search(&app);
        board.close_search();
        assert!(board.search.is_none());
        assert!(
            !screen(&app).contains("type to search"),
            "the modal is gone"
        );
    }

    /// The screen as the terminal receives it, for judging the look.
    #[test]
    fn a_preview_of_the_surface() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        println!("\n=== splash (80x24) ===");
        for (index, row) in screen(&app).lines().enumerate() {
            println!("{index:>2}|{row}");
        }
        board.apply(
            &app,
            Change::Head(Head {
                id: "ses-TEST12345".to_owned(),
                title: "cpu disk ram".to_owned(),
                model: "test-model".to_owned(),
                provider: "mock".to_owned(),
                reasoning: Some("medium".to_owned()),
                context_tokens: Some(12_400),
                context_window: Some(200_000),
            }),
        );
        board.apply(
            &app,
            Change::Append {
                index: 0,
                entry: Entry::User {
                    text: "cpu disk ram stats now".to_owned(),
                },
            },
        );
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Tool(Tool {
                    name: "execute_command".to_owned(),
                    title: None,
                    command: Some("uname -srm && uptime".to_owned()),
                    output: "Linux 6.8.0-generic aarch64".to_owned(),
                    state: ToolState::Done,
                    duration_ms: Some(412),
                }),
            },
        );
        board.apply(
            &app,
            Change::Append {
                index: 2,
                entry: Entry::Reasoning {
                    text: "The user asks about the machine.".to_owned(),
                    duration_ms: Some(1170),
                },
            },
        );
        board.apply(
            &app,
            Change::Append {
                index: 3,
                entry: Entry::Assistant {
                    text: "The build agent has **4 vCPU** and 8 GiB RAM.\n\n- Disk usage at 55%\n\nChecked with `uptime`.".to_owned(),
                },
            },
        );
        board.fit(&app);
        let _ = screen(&app);
        board.fit(&app);
        println!("\n=== conversation (80x24) ===");
        for (index, row) in screen(&app).lines().enumerate() {
            println!("{index:>2}|{row}");
        }
        board.input().set_text("/");
        board.sync_slash(&app);
        println!("\n=== slash menu (80x24) ===");
        for (index, row) in screen(&app).lines().enumerate() {
            println!("{index:>2}|{row}");
        }
        board.input().set_text("");
        board.sync_slash(&app);
        board.apply(&app, Change::Run(approval()));
        println!("\n=== approval (80x24) ===");
        for (index, row) in screen(&app).lines().enumerate() {
            println!("{index:>2}|{row}");
        }
        // A popup over a live conversation: the chat stays behind it. The
        // tool call is cleared first because a pending call owns the screen.
        board.apply(&app, Change::Run(RunView::default()));
        board.apply(
            &app,
            Change::Sessions(vec![
                SavedSession {
                    id: "ses-1".to_owned(),
                    title: "quantum computing subtitles".to_owned(),
                    model: "test-model".to_owned(),
                    preview: "found 3 matches".to_owned(),
                    updated_at: "2026-11-30T07:00:00.000Z".to_owned(),
                    running: false,
                },
                SavedSession {
                    id: "ses-2".to_owned(),
                    title: "cpu disk ram".to_owned(),
                    model: "test-model".to_owned(),
                    preview: String::new(),
                    updated_at: "2026-11-29T20:00:00.000Z".to_owned(),
                    running: true,
                },
            ]),
        );
        board.toggle_picker(&app);
        println!("\n=== chats (80x20) ===");
        for (index, row) in screen(&app).lines().enumerate() {
            println!("{index:>2}|{row}");
        }
    }

    fn chats() -> Vec<SavedSession> {
        vec![
            SavedSession {
                id: "ses-1".to_owned(),
                title: "quantum computing subtitles".to_owned(),
                model: "test-model".to_owned(),
                preview: "found 3 matches".to_owned(),
                updated_at: "2026-11-30T07:00:00.000Z".to_owned(),
                running: false,
            },
            SavedSession {
                id: "ses-2".to_owned(),
                title: "cpu disk ram".to_owned(),
                model: "test-model".to_owned(),
                preview: String::new(),
                updated_at: "2026-11-29T20:00:00.000Z".to_owned(),
                running: true,
            },
        ]
    }

    /// The picker lists what the host already holds, with the selection marked.
    #[test]
    fn the_picker_lists_the_saved_chats() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        board.apply(&app, Change::Sessions(chats()));
        assert!(
            !screen(&app).contains("quantum computing subtitles"),
            "the list waits for the key: {}",
            screen(&app)
        );

        board.toggle_picker(&app);
        let text = screen(&app);
        assert!(text.contains("quantum computing subtitles"), "{text}");
        assert!(text.contains("cpu disk ram"), "{text}");
        assert!(text.contains("running"), "a live chat is marked: {text}");
        assert!(
            text.contains("› New chat"),
            "the list opens on a fresh chat, marked: {text}"
        );

        board.move_picker(&app, 1);
        let marked = screen(&app);
        assert!(
            marked.contains("› quantum computing subtitles"),
            "the selection moves to the first chat: {marked}"
        );
    }

    /// The cursor wraps at both ends, so a held key never walks off the list.
    #[test]
    fn the_picker_wraps_at_both_ends() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        board.apply(&app, Change::Sessions(chats()));
        board.toggle_picker(&app);
        assert_eq!(board.chosen(), Some(None), "the list opens on a new chat");

        board.move_picker(&app, -1);
        assert_eq!(board.chosen(), Some(Some("ses-2".to_owned())));
        board.move_picker(&app, 1);
        assert_eq!(board.chosen(), Some(None));
        board.move_picker(&app, 1);
        assert_eq!(board.chosen(), Some(Some("ses-1".to_owned())));
    }

    /// A line starting with a slash is for this client: `/help` opens the key
    /// list, `/new` asks the host for a fresh chat, and anything else is said
    /// out loud instead of being sent as a message.
    #[test]
    fn a_slash_line_is_a_command_not_a_message() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);

        assert_eq!(board.slash(&app, "/help"), None);
        assert!(board.help, "/help opens the list");
        assert!(
            screen(&app).contains("Ctrl+K"),
            "the list names the keys: {}",
            screen(&app)
        );

        assert_eq!(board.slash(&app, "/help"), None);
        assert!(!board.help, "/help closes it again");

        assert_eq!(
            board.slash(&app, "/new"),
            Some(Command::Attach { session: None })
        );

        assert_eq!(board.slash(&app, "/nope"), None);
        assert!(
            screen(&app).contains("/nope is not a command"),
            "an unknown command is named, not sent: {}",
            screen(&app)
        );
    }

    /// A line that does not start with a slash is not a command.
    #[test]
    fn a_plain_line_is_not_a_command() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        assert_eq!(board.slash(&app, "cpu disk ram"), None);
        assert!(!board.help);
    }

    /// Typing a slash opens the menu above the composer, filtered as the word
    /// grows, and the transcript stays where it is.
    #[test]
    fn typing_a_slash_opens_the_menu_above_the_composer() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        board.apply(&app, turn(0, "cpu disk ram"));

        board.input().set_text("/");
        board.sync_slash(&app);
        let text = screen(&app);
        assert!(text.contains("/help"), "{text}");
        assert!(text.contains("/new"), "{text}");
        assert!(
            text.contains("/exit"),
            "closing the chat is a command: {text}"
        );
        assert!(text.contains("keys and commands"), "{text}");
        assert!(text.contains("› cpu disk ram"), "the chat stays: {text}");

        // The menu is not somewhere on the page: it sits above the composer,
        // where the person typing is looking.
        let rows: Vec<&str> = text.lines().collect();
        let menu = rows
            .iter()
            .position(|row| row.contains("/help"))
            .expect("the menu is on screen");
        let composer = frame_position(&rows);
        assert!(
            menu < composer && composer - menu <= 12,
            "the menu belongs just above the composer: menu {menu}, composer {composer}\n{text}"
        );

        board.input().set_text("/n");
        board.sync_slash(&app);
        let filtered = screen(&app);
        assert!(filtered.contains("/new"), "{filtered}");
        assert!(
            !filtered.contains("/help"),
            "the filter narrows: {filtered}"
        );

        board.input().set_text("/nope");
        board.sync_slash(&app);
        assert!(!screen(&app).contains("/new"), "no match, no menu");
    }

    /// The cursor wraps, and the chosen command is the one Enter runs.
    #[test]
    fn the_slash_menu_wraps_and_reports_its_choice() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        board.input().set_text("/");
        board.sync_slash(&app);
        assert_eq!(board.slash_choice(), Some("/help"));

        board.move_slash(&app, -1);
        assert_eq!(board.slash_choice(), Some("/search"));
        board.move_slash(&app, 1);
        assert_eq!(board.slash_choice(), Some("/help"));
    }

    /// A popup is a flat panel, as legacy draws it: the chat behind it, the list
    /// on the panel, no border. A boxed popup is what made the old one read as
    /// a page instead of a popup.
    #[test]
    fn the_popup_is_a_flat_panel_with_no_border() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        board.apply(&app, turn(0, "cpu disk ram stats"));
        board.apply(&app, Change::Sessions(chats()));
        board.toggle_picker(&app);

        let text = screen(&app);
        assert!(
            text.contains("cpu disk ram stats"),
            "the chat stays behind it: {text}"
        );
        assert!(!text.contains('┌'), "the popup has no frame: {text}");
        assert!(!text.contains('│'), "the popup has no frame: {text}");
        let rows: Vec<&str> = text.lines().collect();
        let title = rows
            .iter()
            .position(|row| row.contains("chats ·"))
            .expect("the title is on screen");
        let first = rows
            .iter()
            .position(|row| row.contains("New chat"))
            .expect("the list is on screen");
        assert!(
            first - title == 2,
            "the title, one blank row, then the list: {text}"
        );
    }

    /// A pending tool call owns the screen until it is answered: no popup opens
    /// over it, because the popup would cover the one thing that needs a key.
    #[test]
    fn a_pending_tool_call_keeps_the_picker_shut() {
        let app = TestApp::new(80, 22);
        let mut board = Board::build(&app);
        board.apply(&app, Change::Run(approval()));
        board.apply(&app, Change::Sessions(chats()));
        board.toggle_picker(&app);

        let text = screen(&app);
        assert!(board.picker.is_none(), "the picker does not open");
        assert!(
            !text.contains("quantum computing subtitles"),
            "the list is not drawn: {text}"
        );
        assert!(
            text.contains("! approval required"),
            "the tool call stays: {text}"
        );
    }

    /// `/thinking` is a view setting, not a request: the reasoning is already
    /// on the screen as a header, and this decides whether its body shows.
    #[test]
    fn thinking_toggles_the_reasoning_body() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Reasoning {
                    text: "the plan is seven steps".to_owned(),
                    duration_ms: Some(1200),
                },
            },
        );
        let text = screen(&app);
        assert!(text.contains("Thought for 1.2s"), "{text}");
        assert!(
            !text.contains("seven steps"),
            "the body starts folded: {text}"
        );

        assert_eq!(board.slash(&app, "/thinking"), None);
        let text = screen(&app);
        assert!(
            text.contains("seven steps"),
            "/thinking opens the body: {text}"
        );

        assert_eq!(board.slash(&app, "/thinking"), None);
        let text = screen(&app);
        assert!(
            !text.contains("seven steps"),
            "/thinking folds it again: {text}"
        );
    }

    /// One Esc never stops a turn: the key handler arms it first. A second
    /// path here is what made a single press kill the run.
    #[test]
    fn one_escape_does_not_stop_the_turn() {
        let busy = RunView {
            busy: true,
            ..RunView::default()
        };
        assert_eq!(key_command(&busy, Key::Escape), None);
        let now = Instant::now();
        let mut armed = None;
        assert_eq!(
            esc_press(&mut armed, now),
            None,
            "the first press only arms"
        );
        assert_eq!(
            esc_press(&mut armed, now + Duration::from_millis(200)),
            Some(Command::Stop)
        );
    }

    /// A click opens the row under it: legacy's gesture for a thought or a
    /// tool call, and the one the pointer reaches for first.
    #[test]
    fn a_click_opens_the_row_under_it() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Reasoning {
                    text: "the plan is seven steps".to_owned(),
                    duration_ms: Some(1200),
                },
            },
        );
        let text = screen(&app);
        assert!(text.contains("Thought for 1.2s"), "{text}");
        assert!(
            !text.contains("seven steps"),
            "folded to begin with: {text}"
        );

        let (x, y) = {
            let row = board.rows.get(&1).expect("the row is placed");
            let rect = row.view.rect();
            (rect.screen_x + 1.0, rect.screen_y + 0.5)
        };
        assert!(board.click(&app, x, y), "the click lands on the row");
        let text = screen(&app);
        assert!(
            text.contains("seven steps"),
            "the click opens the body: {text}"
        );
    }

    /// The queue card names what is waiting, not just how many: a count alone
    /// tells the operator nothing about what they already said.
    #[test]
    fn the_queue_card_names_what_is_waiting() {
        let app = TestApp::new(80, 20);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Run(RunView {
                busy: true,
                queued: 1,
                ..RunView::default()
            }),
        );
        board.note_queued("check the disk next");
        board.refresh_overlay(&app);
        let text = screen(&app);
        assert!(text.contains("check the disk next"), "{text}");
        assert!(text.contains("1 queued"), "{text}");

        // The turn left the queue: its preview goes with it.
        board.apply(
            &app,
            Change::Run(RunView {
                busy: true,
                queued: 0,
                ..RunView::default()
            }),
        );
        let text = screen(&app);
        assert!(!text.contains("check the disk next"), "{text}");
    }

    /// The welcome is not a header: it stays until the first turn, and binding
    /// to the host is not a turn. An empty reset used to wipe it before the
    /// operator had typed a word.
    #[test]
    fn the_welcome_stays_until_the_first_turn() {
        let app = TestApp::new(80, 20);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Head(Head {
                id: "ses-1".to_owned(),
                title: "New session".to_owned(),
                model: "test-model".to_owned(),
                provider: "mock".to_owned(),
                reasoning: Some("medium".to_owned()),
                context_tokens: Some(12_400),
                context_window: Some(200_000),
            }),
        );
        board.apply(&app, Change::Reset(Vec::new()));
        board.apply(&app, Change::Run(RunView::default()));
        let text = screen(&app);
        assert!(
            text.contains("OpenButler"),
            "the welcome survives the handshake: {text}"
        );

        board.apply(
            &app,
            Change::Append {
                index: 0,
                entry: Entry::User {
                    text: "hello".to_owned(),
                },
            },
        );
        let text = screen(&app);
        assert!(
            !text.contains("OpenButler 0."),
            "the first turn takes it away: {text}"
        );
    }

    /// `Ctrl+O` and `/thinking` redraw from the entry, so it has to hold what
    /// streamed in: a rebuild kept only the first fragment.
    #[test]
    fn a_rebuild_keeps_the_streamed_text() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Assistant {
                    text: "Hello".to_owned(),
                },
            },
        );
        for delta in [" world", ", how are you", "?"] {
            board.apply(
                &app,
                Change::AppendText {
                    index: 1,
                    delta: delta.to_owned(),
                    stream: Stream::Text,
                },
            );
        }
        board.expand = !board.expand;
        board.rebuild(&app);
        let text = screen(&app);
        assert!(
            text.contains("Hello world, how are you?"),
            "the rebuild keeps what streamed in: {text}"
        );
    }

    /// An answer that arrives token by token must keep growing on screen: the
    /// host sends every delta, so the row has to show the newest one without
    /// waiting for another turn to force a relayout.
    #[test]
    fn a_streamed_answer_follows_its_tail() {
        let app = TestApp::new(60, 12);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 0,
                entry: Entry::User {
                    text: "say a lot".to_owned(),
                },
            },
        );
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Assistant {
                    text: String::new(),
                },
            },
        );
        // Twenty lines of answer, one word at a time, exactly as the host
        // streams them.
        for line in 0..20 {
            for word in ["line", " ", &line.to_string(), "\n"] {
                board.apply(
                    &app,
                    Change::AppendText {
                        index: 1,
                        delta: word.to_owned(),
                        stream: Stream::Text,
                    },
                );
                // A frame is painted after every batch, as the real loop does:
                // the view must already have followed the text by then.
                app.render();
            }
        }
        let text = screen(&app);
        assert!(
            text.contains("line 19"),
            "the newest streamed line is on screen without another turn: {text}"
        );
    }

    #[test]
    fn a_streamed_answer_grows_on_screen() {
        let app = TestApp::new(80, 24);
        let mut board = Board::build(&app);
        board.apply(
            &app,
            Change::Append {
                index: 1,
                entry: Entry::Assistant {
                    text: String::new(),
                },
            },
        );
        let words = [
            "First",
            " sentence",
            " ends",
            " here.",
            " Second",
            " sentence",
            " follows",
            ".",
        ];
        for word in words {
            board.apply(
                &app,
                Change::AppendText {
                    index: 1,
                    delta: word.to_owned(),
                    stream: Stream::Text,
                },
            );
            let text = screen(&app);
            assert!(
                text.contains(word.trim()),
                "the delta {word:?} is on screen right after it arrives: {text}"
            );
        }
        let text = screen(&app);
        assert!(
            text.contains("follows."),
            "the finished answer is whole: {text}"
        );
    }
}
