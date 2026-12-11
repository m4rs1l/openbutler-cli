//! The surface palette: the accent, the panel, the markdown colours
//! and the named themes the operator can pick.

use opentui::prelude::*;
use opentui::widget::MarkdownColors;

/// The one interactive colour, as legacy has it: the prompt, the selection bar
/// and the running marker, and nothing else.
pub(crate) const ACCENT: Color = Color::hex(0x7aa2f7);

/// Text that sits on the accent bar.
pub(crate) const ON_ACCENT: Color = Color::hex(0x000000);

/// The flat panel a popup or a menu is drawn on.
pub(crate) const SURFACE: Color = Color::hex(0x1e1e1e);

/// The markdown palette, muted when the row is veiled or is background noise.
pub(crate) fn markdown_colors(app: &App, dimmed: bool) -> MarkdownColors {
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
pub(crate) const THEMES: [&str; 3] = ["dark", "light", "system"];

/// Where the chosen theme is remembered between runs.
pub type ThemeSaver = Box<dyn Fn(&str)>;

/// The palette behind a theme name. `system` follows the terminal's own
/// colours, which is what the surface does by default.
pub(crate) fn palette(name: &str) -> Theme {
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
