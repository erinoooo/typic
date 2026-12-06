//! The pieces every screen is built from: panels, pills, keycaps, gauges and key hints.

use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Block;

use super::theme::Theme;

/// Braille dots, the spinner used while Typic is working.
const BRAILLE: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

pub fn spinner(tick: u64) -> &'static str {
    BRAILLE[(tick as usize) % BRAILLE.len()]
}

/// A square-cornered panel with a title. A focused panel has an accent border.
pub fn panel(title: &str, focused: bool, theme: Theme) -> Block<'static> {
    let border = if focused {
        theme.border_focus()
    } else {
        theme.border()
    };
    let block = Block::bordered().border_style(border);
    if title.is_empty() {
        block
    } else {
        // The title is set in the terminal's own text colour, so it does not take on the
        // frame's grey and read as disabled.
        block.title(Line::from(Span::styled(
            format!(" {title} "),
            theme.strong().fg(ratatui::style::Color::Reset),
        )))
    }
}

/// A panel for a dialog drawn over the screen: a grey frame and a bold title. The cells under
/// it are cleared to the terminal's own background.
pub fn dialog(title: &str, theme: Theme) -> Block<'static> {
    panel(title, false, theme)
}

/// A state word, such as `done` or `◆ needs you`. Coloured text, so the word carries the state
/// even where the colour does not show.
pub fn pill(text: &str, style: Style) -> Span<'static> {
    Span::styled(text.to_owned(), style)
}

/// A key name as it is written in a hint, such as `ctrl+k`.
pub fn keycap(key: &str, theme: Theme) -> Span<'static> {
    Span::styled(key.to_owned(), theme.keycap())
}

/// A row of `key label` pairs, such as the hints under a screen.
pub fn hints(pairs: &[(&str, &str)], theme: Theme) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, (key, label)) in pairs.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw("    "));
        }
        spans.push(keycap(key, theme));
        spans.push(Span::styled(format!(" {label}"), theme.dim()));
    }
    Line::from(spans)
}

/// Cells a span list takes up on screen. This is display width, not character count: wide
/// CJK characters and emoji take two cells, and combining marks take none.
pub fn width(spans: &[Span<'_>]) -> usize {
    Line::from(spans.to_vec()).width()
}
