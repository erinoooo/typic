//! The colours and text styles every screen is drawn with.
//!
//! One rule: colour means attention. Ordinary work is drawn in the terminal's own text colour
//! and one grey, so a long session stays quiet. Three things get a colour of their own: what
//! you wrote (teal), what waits for you (amber), and what broke (red). Nothing paints a
//! background, because Typic does not know the terminal's: the same screen has to read on a
//! dark theme, a light one, and a transparent one. Every state is a glyph and a word as well, so
//! with `NO_COLOR` set, or for anyone who cannot tell the colours apart, nothing is lost.

use ratatui::style::{Color, Modifier, Style};

/// Secondary text, chosen to read on dark and light backgrounds alike.
pub const MUTED: Color = Color::Rgb(0x8b, 0x8d, 0x91);
/// Rules and frames. Decoration only; nothing is read from them.
pub const BORDER: Color = Color::Rgb(0x5c, 0x5f, 0x64);
/// What you wrote, and where the focus is.
pub const ACCENT: Color = Color::Rgb(0x4e, 0xb0, 0xa0);
/// What waits for you: an approval, a queued message, a risky setting.
pub const SIGNAL: Color = Color::Rgb(0xe0, 0xa1, 0x38);
/// What broke: a failed step, a refused approval, an error.
pub const RED: Color = Color::Rgb(0xe0, 0x63, 0x52);
/// Lines a change adds.
pub const GREEN: Color = Color::Rgb(0x72, 0xb3, 0x62);
/// Syntax keywords.
pub const VIOLET: Color = Color::Rgb(0xb0, 0x8f, 0xd8);
/// Inline code, so it stands apart from prose without a background.
pub const CODE: Color = Color::Rgb(0xc2, 0x9e, 0x6c);

/// One named set of semantic colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Palette {
    pub muted: Color,
    pub border: Color,
    pub accent: Color,
    pub signal: Color,
    pub red: Color,
    pub green: Color,
    pub violet: Color,
    pub code: Color,
}

pub const DEFAULT_PALETTE: Palette = Palette {
    muted: MUTED,
    border: BORDER,
    accent: ACCENT,
    signal: SIGNAL,
    red: RED,
    green: GREEN,
    violet: VIOLET,
    code: CODE,
};

/// A light-terminal palette with darker, higher-contrast hues.
pub const LIGHT_PALETTE: Palette = Palette {
    muted: Color::Rgb(0x5f, 0x63, 0x68),
    border: Color::Rgb(0x8a, 0x8f, 0x94),
    accent: Color::Rgb(0x0f, 0x76, 0x6e),
    signal: Color::Rgb(0x9a, 0x5b, 0x00),
    red: Color::Rgb(0xb4, 0x23, 0x18),
    green: Color::Rgb(0x2e, 0x7d, 0x32),
    violet: Color::Rgb(0x6a, 0x3d, 0x9a),
    code: Color::Rgb(0x8a, 0x5a, 0x00),
};

/// A Nord-inspired palette.
pub const NORD_PALETTE: Palette = Palette {
    muted: Color::Rgb(0x81, 0x8f, 0xa1),
    border: Color::Rgb(0x4c, 0x56, 0x6a),
    accent: Color::Rgb(0x88, 0xc0, 0xd0),
    signal: Color::Rgb(0xeb, 0xcb, 0x8b),
    red: Color::Rgb(0xbf, 0x61, 0x6a),
    green: Color::Rgb(0xa3, 0xbe, 0x8c),
    violet: Color::Rgb(0xb4, 0x8e, 0xad),
    code: Color::Rgb(0xd0, 0x87, 0x70),
};

#[derive(Debug, Clone, Copy)]
pub struct Theme {
    pub colour: bool,
    pub palette: Palette,
}

impl Theme {
    pub fn detect() -> Self {
        let name = std::env::var("TYPIC_THEME")
            .ok()
            .or_else(crate::settings::ui_theme)
            .unwrap_or_else(|| "default".to_owned())
            .to_ascii_lowercase();
        if std::env::var_os("NO_COLOR").is_some()
            || matches!(name.as_str(), "mono" | "none" | "off")
        {
            return Self::mono();
        }
        let palette = match name.as_str() {
            "light" => LIGHT_PALETTE,
            "nord" => NORD_PALETTE,
            _ => DEFAULT_PALETTE,
        };
        Self {
            colour: true,
            palette,
        }
    }

    #[allow(dead_code)]
    pub fn colour_only() -> Self {
        Self {
            colour: true,
            palette: DEFAULT_PALETTE,
        }
    }

    pub fn mono() -> Self {
        Self {
            colour: false,
            palette: DEFAULT_PALETTE,
        }
    }

    pub fn muted(&self) -> Color {
        self.palette.muted
    }

    pub fn signal_colour(&self) -> Color {
        self.palette.signal
    }

    pub fn red(&self) -> Color {
        self.palette.red
    }

    #[allow(dead_code)]
    pub fn violet_colour(&self) -> Color {
        self.palette.violet
    }

    fn fg(&self, colour: Color) -> Style {
        if self.colour {
            Style::default().fg(colour)
        } else {
            Style::default()
        }
    }

    pub fn text(&self) -> Style {
        Style::default()
    }

    /// The same as body text. Kept as its own name so a call says what it means.
    pub fn soft(&self) -> Style {
        Style::default()
    }

    pub fn dim(&self) -> Style {
        if self.colour {
            self.fg(self.palette.muted)
        } else {
            Style::default().add_modifier(Modifier::DIM)
        }
    }

    pub fn strong(&self) -> Style {
        Style::default().add_modifier(Modifier::BOLD)
    }

    pub fn accent(&self) -> Style {
        self.fg(self.palette.accent).add_modifier(Modifier::BOLD)
    }

    /// Syntax keywords.
    pub fn violet(&self) -> Style {
        self.fg(self.palette.violet)
    }

    pub fn good(&self) -> Style {
        self.fg(self.palette.green)
    }

    pub fn warn(&self) -> Style {
        self.fg(self.palette.signal).add_modifier(Modifier::BOLD)
    }

    pub fn bad(&self) -> Style {
        self.fg(self.palette.red).add_modifier(Modifier::BOLD)
    }

    /// Inline code: its own colour, no background.
    pub fn code(&self) -> Style {
        self.fg(self.palette.code)
    }

    /// The text of a fenced code block: the terminal's colour, highlighted by token.
    pub fn code_block(&self) -> Style {
        Style::default()
    }

    pub fn border(&self) -> Style {
        self.fg(self.palette.border)
    }

    pub fn border_focus(&self) -> Style {
        self.fg(self.palette.accent)
    }

    /// A mark or rule in the colour of a state.
    pub fn frame(&self, colour: Color) -> Style {
        self.fg(colour)
    }

    /// No background: overlays clear the cells under them to the terminal's own background.
    pub fn surface(&self) -> Style {
        Style::default()
    }

    /// A tab that is not selected.
    pub fn tab(&self) -> Style {
        self.dim()
    }

    /// A key name in a hint, such as `ctrl+k`.
    pub fn keycap(&self) -> Style {
        Style::default().add_modifier(Modifier::BOLD)
    }

    /// A state word, such as `failed`, in its state's colour.
    pub fn pill(&self, colour: Color) -> Style {
        self.fg(colour).add_modifier(Modifier::BOLD)
    }

    /// The row under the cursor in a list: teal and bold, with a marker drawn by the list.
    pub fn selected(&self) -> Style {
        if self.colour {
            Style::default()
                .fg(self.palette.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().add_modifier(Modifier::REVERSED)
        }
    }

    /// The signal colour, for the one thing on screen that needs you.
    pub fn signal(&self) -> Style {
        self.fg(self.palette.signal).add_modifier(Modifier::BOLD)
    }
}
