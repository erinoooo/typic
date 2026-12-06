//! Drawing. Everything on screen is computed from the state; nothing here changes it.
//!
//! The look: square-cornered panels, solid colour blocks for state (a pill is a label set on a
//! colour), keycaps for keys, a raised band across the top of the chat, and a sticky note for the
//! question of whether a command may run.

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph, Wrap};

use super::app::{App, Screen};
use super::chat::{self, ChatState, Overlay, PaletteItem};
use super::picker::Picker;
use super::setup::{Catalog, Setup, Stage};
use super::theme::Theme;
use super::transcript::{self, Entry};
use super::widgets::{self, dialog, hints, keycap, panel, pill, spinner};
use crate::catalog::{Group, Provider};
use crate::format;

const MIN_WIDTH: u16 = 32;
const MIN_HEIGHT: u16 = 10;

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let theme = app.theme;
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        let message = Paragraph::new("make the window a little larger").style(theme.dim());
        frame.render_widget(message, area);
        return;
    }
    match &app.screen {
        Screen::Starting => draw_starting(frame, area, theme),
        Screen::Setup(setup) => draw_setup(frame, area, setup, theme),
        Screen::Chat(chat) => draw_chat(frame, area, chat, theme),
        Screen::Failed { title, detail, .. } => draw_failed(frame, area, title, detail, theme),
    }
    // Model output, tool output and even a chat title can contain control characters. They are
    // data, not terminal commands: replace them before the backend writes the frame.
    sanitize(frame);
}

/// Replaces control characters and bidirectional overrides in every cell with a visible
/// replacement. Without this, a model or command can emit ANSI escape sequences that change the
/// terminal title, manipulate the clipboard, or overwrite what the user sees.
fn sanitize(frame: &mut Frame) {
    for cell in &mut frame.buffer_mut().content {
        let symbol = cell.symbol();
        if symbol.chars().any(is_unsafe) {
            let cleaned = clean_symbol(symbol);
            cell.set_symbol(&cleaned);
        }
    }
}

fn is_unsafe(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}'
        )
}

fn clean_symbol(symbol: &str) -> String {
    symbol
        .chars()
        .map(|character| {
            if is_unsafe(character) {
                '�'
            } else {
                character
            }
        })
        .collect()
}

fn draw_starting(frame: &mut Frame, area: Rect, theme: Theme) {
    let [_, middle, _] = Layout::vertical([
        Constraint::Percentage(45),
        Constraint::Length(1),
        Constraint::Min(0),
    ])
    .areas(area);
    let line = Line::from(vec![
        Span::styled(format!("{} ", spinner(0)), theme.accent()),
        Span::styled("starting typic", theme.soft()),
    ]);
    frame.render_widget(Paragraph::new(line).alignment(Alignment::Center), middle);
}

fn draw_failed(frame: &mut Frame, area: Rect, title: &str, detail: &str, theme: Theme) {
    let rect = inset(area, 1, 0);
    let block = panel(title, false, theme).border_style(theme.frame(theme.red()));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    let mut lines: Vec<Line> = detail
        .lines()
        .map(|line| Line::from(Span::styled(line.to_owned(), theme.text())))
        .collect();
    lines.push(Line::default());
    lines.push(hints(&[("ctrl+c", "quit")], theme));
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

// ---------------------------------------------------------------------------------------------
// Setup: choose a provider, give its address and key, pick a model.
// ---------------------------------------------------------------------------------------------

fn draw_setup(frame: &mut Frame, area: Rect, setup: &Setup, theme: Theme) {
    let (left, width) = transcript::column(area.width as usize);
    let area = Rect {
        x: area.x + left as u16,
        width: (width as u16).min(area.width),
        ..area
    };
    let [header, _, body, notice, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(2),
        Constraint::Length(1),
    ])
    .areas(area);

    let title = if setup.switching {
        "Change the AI service or model"
    } else {
        "Welcome to Typic"
    };
    let subtitle = match setup.stage {
        Stage::Choose => "Pick a service.",
        Stage::Address => "Where is the service?",
        Stage::Key => "Add your key.",
        Stage::Models => "Pick a model.",
        Stage::Saving => "Saving your choice.",
    };
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(title, theme.strong()),
            Span::styled(format!("   {subtitle}"), theme.dim()),
        ])),
        header,
    );

    match setup.stage {
        Stage::Choose => draw_choose(frame, body, setup, theme),
        Stage::Address => draw_address(frame, body, setup, theme),
        Stage::Key => draw_key(frame, body, setup, theme),
        Stage::Models => draw_models(frame, body, setup, theme),
        Stage::Saving => {
            let name = setup.chosen.as_ref().map_or("Typic", |p| p.name.as_str());
            let line = Line::from(vec![
                Span::styled(spinner(setup.tick), theme.accent()),
                Span::styled(format!(" Starting Typic with {name}"), theme.text()),
            ]);
            frame.render_widget(Paragraph::new(line), body);
        }
    }

    if let Some(message) = &setup.notice {
        let paragraph = Paragraph::new(Line::from(vec![
            Span::styled("✕ ", theme.bad()),
            Span::styled(message.clone(), theme.text()),
        ]))
        .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, notice);
    }
    frame.render_widget(Paragraph::new(setup_hints(setup, theme)), footer);
}

fn setup_hints(setup: &Setup, theme: Theme) -> Line<'static> {
    let back = if setup.switching {
        "back to chat"
    } else {
        "quit"
    };
    match setup.stage {
        Stage::Choose => hints(
            &[
                ("↑↓", "choose"),
                ("enter", "select"),
                ("ctrl+r", "refresh the list"),
                ("esc", back),
            ],
            theme,
        ),
        Stage::Address | Stage::Key => hints(&[("enter", "continue"), ("esc", "back")], theme),
        Stage::Models if setup.typing_model => {
            hints(&[("enter", "use this name"), ("esc", "back")], theme)
        }
        Stage::Models => hints(
            &[
                ("↑↓", "choose"),
                ("enter", "use it"),
                ("ctrl+r", "ask again"),
                ("esc", "back"),
            ],
            theme,
        ),
        Stage::Saving => Line::from(Span::styled("one moment", theme.dim())),
    }
}

/// A one-line field: a teal prompt, then what was typed or a grey hint.
fn field_line(text: &str, hint: &str, theme: Theme) -> Line<'static> {
    let shown = if text.is_empty() {
        Span::styled(hint.to_owned(), theme.dim())
    } else {
        Span::styled(text.to_owned(), theme.text())
    };
    Line::from(vec![Span::styled("› ", theme.accent()), shown])
}

fn draw_choose(frame: &mut Frame, area: Rect, setup: &Setup, theme: Theme) {
    let [search, status, _, list] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(field_line(
            setup.picker.query(),
            "type a name, such as claude, ollama or openrouter",
            theme,
        )),
        search,
    );
    let online = setup
        .providers
        .iter()
        .filter(|p| !p.models.is_empty())
        .count();
    let state = match &setup.catalog {
        Catalog::Loading => Line::from(vec![
            Span::styled(spinner(setup.tick), theme.accent()),
            Span::styled(
                " getting the list of online services from models.dev",
                theme.dim(),
            ),
        ]),
        Catalog::Offline(reason) => Line::from(Span::styled(
            format!("online services are not listed: {reason}. ctrl+r tries again"),
            theme.dim(),
        )),
        Catalog::Ready => Line::from(Span::styled(
            format!("{online} online services, listed by models.dev"),
            theme.dim(),
        )),
    };
    frame.render_widget(Paragraph::new(state), status);

    let mut lines: Vec<Line> = Vec::new();
    let mut selected_line = 0usize;
    let mut last_group: Option<Group> = None;
    for (_, selected, index) in setup.picker.rows() {
        let Some(provider) = setup.picker.item(index).map(|i| &setup.providers[*i]) else {
            continue;
        };
        if last_group != Some(provider.group) {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.push(Line::from(Span::styled(
                provider.group.title(),
                theme.dim().add_modifier(Modifier::BOLD),
            )));
            last_group = Some(provider.group);
        }
        if selected {
            selected_line = lines.len();
        }
        let detail = match setup.found_key(provider) {
            Some((_, from)) if provider.group == crate::catalog::Group::Ready => {
                format!("{}, key: {from}", provider.description)
            }
            _ => provider.description.clone(),
        };
        lines.push(provider_row(
            provider,
            &detail,
            setup.is_saved(&provider.id),
            selected,
            theme,
        ));
    }
    if setup.picker.is_empty() {
        lines.push(Line::from(Span::styled(
            "nothing matches that search",
            theme.dim(),
        )));
    }
    let start = scroll_window(selected_line, lines.len(), list.height as usize);
    let visible: Vec<Line> = lines
        .into_iter()
        .skip(start)
        .take(list.height as usize)
        .collect();
    frame.render_widget(Paragraph::new(visible), list);
}

fn provider_row(
    provider: &Provider,
    detail: &str,
    saved: bool,
    selected: bool,
    theme: Theme,
) -> Line<'static> {
    let lead = if selected {
        Span::styled("▌ ", theme.accent())
    } else {
        Span::raw("  ")
    };
    let mark = if saved {
        Span::styled("✓ ", theme.dim())
    } else {
        Span::raw("  ")
    };
    let name_style = if selected {
        theme.selected()
    } else {
        theme.strong()
    };
    Line::from(vec![
        lead,
        mark,
        Span::styled(
            format!("{:<30}", format::shorten(&provider.name, 28)),
            name_style,
        ),
        Span::styled(detail.to_owned(), theme.dim()),
    ])
}

fn draw_address(frame: &mut Frame, area: Rect, setup: &Setup, theme: Theme) {
    let lines = vec![
        Line::from(Span::styled("Service address", theme.strong())),
        field_line(setup.address.text(), "https://api.example.com/v1", theme),
        Line::default(),
        Line::from(Span::styled(
            "The address the service gives for its OpenAI-compatible API, often ending in /v1.",
            theme.dim(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
    let (line, column) = setup.address.cursor_line_col();
    place_cursor(
        frame,
        Rect {
            x: area.x + 2,
            y: area.y + 1,
            width: area.width.saturating_sub(2),
            height: 1,
        },
        (line, column),
    );
}

fn draw_key(frame: &mut Frame, area: Rect, setup: &Setup, theme: Theme) {
    let name = setup
        .chosen
        .as_ref()
        .map_or("the service", |p| p.name.as_str());
    let masked: String = "•".repeat(setup.key.len_chars().min(80));
    let mut lines = vec![
        Line::from(Span::styled(format!("API key for {name}"), theme.strong())),
        field_line(&masked, "paste your key here", theme),
        Line::default(),
        Line::from(Span::styled(setup.key_hint.clone(), theme.dim())),
        Line::from(Span::styled(
            "It is kept in a private file only your account can read.",
            theme.dim(),
        )),
    ];
    if let Some(provider) = &setup.chosen
        && let Some(variable) = provider.key_env.first()
    {
        lines.push(Line::from(Span::styled(
            format!("Next time, setting {variable} skips this step."),
            theme.dim(),
        )));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
    let column = setup.key.cursor().min(80) as u16;
    if area.x + 2 + column < area.right() {
        frame.set_cursor_position((area.x + 2 + column, area.y + 1));
    }
}

/// `$3 / $15` per million tokens in and out, or nothing when the catalogue gives no price.
fn price(model: &crate::catalog::Model) -> String {
    let money = |dollars: f64| {
        if dollars == 0.0 {
            "free".to_owned()
        } else if dollars < 1.0 {
            format!("${dollars:.2}")
        } else {
            format!("${}", (dollars * 100.0).round() / 100.0)
        }
    };
    match (model.input_price, model.output_price) {
        (Some(input), Some(output)) if input == 0.0 && output == 0.0 => "free".to_owned(),
        (Some(input), Some(output)) => format!("{} / {}", money(input), money(output)),
        _ => String::new(),
    }
}

fn draw_models(frame: &mut Frame, area: Rect, setup: &Setup, theme: Theme) {
    let name = setup
        .chosen
        .as_ref()
        .map_or("the service", |p| p.name.as_str());
    if setup.loading {
        let doing = if setup.chosen.as_ref().is_some_and(|p| p.needs_key) {
            format!(" Checking the key and loading {name}'s models")
        } else {
            format!(" Asking {name} for its models")
        };
        let line = Line::from(vec![
            Span::styled(spinner(setup.tick), theme.accent()),
            Span::styled(doing, theme.text()),
        ]);
        frame.render_widget(Paragraph::new(line), area);
        return;
    }
    if setup.typing_model {
        let lines = vec![
            Line::from(Span::styled("Model name", theme.strong())),
            field_line(setup.typed_model.text(), "for example qwen3:8b", theme),
            Line::default(),
            Line::from(Span::styled(
                "Type the exact name, as the service writes it.",
                theme.dim(),
            )),
        ];
        frame.render_widget(Paragraph::new(lines), area);
        let (line, column) = setup.typed_model.cursor_line_col();
        place_cursor(
            frame,
            Rect {
                x: area.x + 2,
                y: area.y + 1,
                width: area.width.saturating_sub(2),
                height: 1,
            },
            (line, column),
        );
        return;
    }
    let [search, source, _, head, list] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(1),
    ])
    .areas(area);
    frame.render_widget(
        Paragraph::new(field_line(
            setup.models.query(),
            "type to filter, or the name of a model that is not listed",
            theme,
        )),
        search,
    );
    let shown = setup.models.len().saturating_sub(1);
    let from = match &setup.key_source {
        Some(source) => format!("{shown} models from {name}, using {source}"),
        None => format!("{shown} models from {name}"),
    };
    frame.render_widget(Paragraph::new(Span::styled(from, theme.dim())), source);

    let width = list.width as usize;
    let name_width = (width * 40 / 100).clamp(18, 40);
    let header = Line::from(Span::styled(
        format!(
            "    {:<name_width$}  {:>8}  {:<16}  {}",
            "model", "context", "$ per M in / out", "can also"
        ),
        theme.dim(),
    ));
    frame.render_widget(Paragraph::new(header), head);

    let mut lines: Vec<Line> = Vec::new();
    let mut selected_line = 0usize;
    for (label, selected, index) in setup.models.rows() {
        if selected {
            selected_line = lines.len();
        }
        let lead = if selected {
            Span::styled("▌ ", theme.accent())
        } else {
            Span::raw("  ")
        };
        let name_style = if selected {
            theme.selected()
        } else {
            theme.text()
        };
        let Some(Some(model)) = setup.models.item(index) else {
            lines.push(Line::from(vec![
                lead,
                Span::styled(format!("  {label}"), theme.dim()),
            ]));
            continue;
        };
        let mut abilities = Vec::new();
        if model.reasoning {
            abilities.push("reasoning");
        }
        if model.images {
            abilities.push("images");
        }
        let context = model.context.map_or("—".to_owned(), transcript::count);
        lines.push(Line::from(vec![
            lead,
            Span::raw("  "),
            Span::styled(
                format!(
                    "{:<name_width$}",
                    format::shorten(&model.name, name_width.saturating_sub(1))
                ),
                name_style,
            ),
            Span::styled(format!("  {context:>8}  "), theme.dim()),
            Span::styled(format!("{:<16}  ", price(model)), theme.dim()),
            Span::styled(abilities.join(", "), theme.dim()),
        ]));
    }
    if setup.models.is_empty() {
        lines.push(Line::from(Span::styled(
            "  nothing listed matches; enter uses the name as you typed it",
            theme.dim(),
        )));
    }
    let start = scroll_window(selected_line, lines.len(), list.height as usize);
    let visible: Vec<Line> = lines
        .into_iter()
        .skip(start)
        .take(list.height as usize)
        .collect();
    frame.render_widget(Paragraph::new(visible), list);
}

// ---------------------------------------------------------------------------------------------
// Chat
// ---------------------------------------------------------------------------------------------

fn draw_chat(frame: &mut Frame, area: Rect, chat: &ChatState, theme: Theme) {
    // Everything lines up with the transcript's reading column, which is centred and capped on
    // wide terminals and fills narrow ones.
    let (left, width) = transcript::column(area.width as usize);
    let in_column = |r: Rect| Rect {
        x: r.x + left as u16,
        width: (width as u16).min(r.width.saturating_sub(left as u16)),
        ..r
    };
    let input_lines = chat.input.text().split('\n').count().clamp(1, 6) as u16;
    // A question docks just above the message box, where the eyes already are, instead of
    // covering the steps it is about.
    let question = question_lines(chat, width, area.height, theme);
    let question_height = question.as_ref().map_or(0, |lines| lines.len() as u16 + 1);
    let plan = plan_lines(chat, width, theme);
    let plan_height = plan.as_ref().map_or(0, |lines| lines.len() as u16 + 1);
    let suggestions = suggestion_lines(chat, width, theme);
    let suggestion_height = suggestions.as_ref().map_or(0, |lines| lines.len() as u16);
    // A tall terminal gets a blank row under the header; a short one keeps every row for text.
    let breathing = u16::from(area.height >= 30);
    let [header, _, body, plan_area, ask, suggest, rule, input] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(breathing),
        Constraint::Min(1),
        Constraint::Length(plan_height),
        Constraint::Length(question_height),
        Constraint::Length(suggestion_height),
        Constraint::Length(1),
        Constraint::Length(input_lines),
    ])
    .areas(area);

    draw_header(frame, in_column(header), chat, theme);
    if chat_is_fresh(chat) && body.height >= 5 {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(vec![
                    Span::styled("typic", theme.strong()),
                    Span::styled("▌", theme.accent()),
                ]),
                Line::from(""),
                Line::from(Span::styled("less harness, more work.", theme.dim())),
            ]),
            in_column(Rect { height: 3, ..body }),
        );
        draw_transcript(
            frame,
            Rect {
                y: body.y + 4,
                height: body.height.saturating_sub(4),
                ..body
            },
            chat,
            theme,
        );
    } else {
        draw_transcript(frame, body, chat, theme);
    }
    if let Some(lines) = plan {
        let area = in_column(Rect {
            y: plan_area.y + 1,
            height: plan_area.height.saturating_sub(1),
            ..plan_area
        });
        frame.render_widget(Paragraph::new(lines), area);
    }
    if let Some(lines) = question {
        let area = in_column(Rect {
            y: ask.y + 1,
            height: ask.height.saturating_sub(1),
            ..ask
        });
        frame.render_widget(Paragraph::new(lines), area);
    }
    if let Some(lines) = suggestions {
        frame.render_widget(Paragraph::new(lines), in_column(suggest));
    }
    draw_rule(frame, in_column(rule), chat, theme);
    draw_input(frame, in_column(input), chat, theme);

    if chat.overlay.is_some() {
        // Everything behind a dialog fades, so the eye goes to the dialog. Dimming works on any
        // terminal background, where a painted backdrop would not.
        for cell in frame.buffer_mut().content.iter_mut() {
            cell.modifier.insert(Modifier::DIM);
        }
    }
    match &chat.overlay {
        Some(Overlay::Help) => draw_help(frame, area, theme),
        Some(Overlay::Palette(picker)) => draw_palette(frame, area, picker, theme),
        Some(Overlay::Sessions(picker)) => draw_sessions(frame, area, chat, picker, theme),
        Some(Overlay::Delete(info)) => {
            draw_delete(frame, area, &format::tilde(&info.workspace), theme)
        }
        Some(Overlay::Stats) => draw_stats(frame, area, chat, theme),
        Some(Overlay::Diff(diff)) => draw_diff(frame, area, diff, theme),
        Some(Overlay::Files(picker)) => draw_files(frame, area, picker, theme),
        Some(Overlay::Text { title, body }) => draw_text(frame, area, title, body, theme),
        Some(Overlay::Search(picker)) => draw_search(frame, area, chat, picker, theme),
        None => {}
    }
}

/// True while a chat has only its opening guidance: no messages, errors or running turn.
fn chat_is_fresh(chat: &ChatState) -> bool {
    !chat.loading
        && !chat.busy
        && chat
            .entries
            .iter()
            .all(|entry| matches!(entry, Entry::Notice(_)))
}

/// Slash-command completions, docked above the input. `None` when nothing matches.
fn suggestion_lines(chat: &ChatState, width: usize, theme: Theme) -> Option<Vec<Line<'static>>> {
    if chat.suggestions.is_empty() {
        return None;
    }
    let visible = 6usize;
    let start = chat
        .suggestion_index
        .saturating_sub(visible.saturating_sub(1));
    let mut lines = Vec::new();
    for (offset, suggestion) in chat
        .suggestions
        .iter()
        .skip(start)
        .take(visible)
        .enumerate()
    {
        let index = start + offset;
        let selected = index == chat.suggestion_index;
        let word = format!("/{}", suggestion.word);
        lines.push(Line::from(vec![
            Span::styled(if selected { "› " } else { "  " }, theme.accent()),
            Span::styled(
                format!("{word:<18}"),
                if selected {
                    theme.accent()
                } else {
                    theme.strong()
                },
            ),
            Span::styled(
                format::shorten(&suggestion.detail, width.saturating_sub(22)),
                theme.dim(),
            ),
        ]));
    }
    if chat.suggestions.len() > visible {
        lines.push(Line::from(Span::styled(
            format!(
                "  {} more · type to narrow",
                chat.suggestions.len() - visible
            ),
            theme.dim(),
        )));
    }
    Some(lines)
}

/// The agent's plan, docked above the composer. `None` when there is no plan.
fn plan_lines(chat: &ChatState, width: usize, theme: Theme) -> Option<Vec<Line<'static>>> {
    if chat.plan.is_empty() {
        return None;
    }
    let shown = chat.plan.len().min(4);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(shown + 2);
    lines.push(Line::from(vec![
        Span::styled("plan  ", theme.dim()),
        Span::styled(
            format!(
                "{} step{}",
                chat.plan.len(),
                if chat.plan.len() == 1 { "" } else { "s" }
            ),
            theme.dim(),
        ),
    ]));
    for step in chat.plan.iter().take(shown) {
        let (mark, style) = match step.status.as_str() {
            "completed" => ("✓", theme.accent()),
            "in_progress" => ("▸", theme.warn()),
            _ => ("□", theme.dim()),
        };
        lines.push(Line::from(vec![
            Span::styled(format!(" {mark} "), style),
            Span::styled(format::shorten(&step.text, width.saturating_sub(4)), style),
        ]));
    }
    if chat.plan.len() > shown {
        lines.push(Line::from(vec![
            Span::raw("   "),
            Span::styled(format!("{} more", chat.plan.len() - shown), theme.dim()),
        ]));
    }
    Some(lines)
}

/// The header: where the chat works and with what model on the left; the states that matter
/// on the right. On a narrow terminal the model goes first, then the path is shortened.
fn draw_header(frame: &mut Frame, area: Rect, chat: &ChatState, theme: Theme) {
    let mut right: Vec<Span> = Vec::new();
    let mut add = |text: String, style: Style| {
        if !right.is_empty() {
            right.push(Span::raw("   "));
        }
        right.push(Span::styled(text, style));
    };
    if chat.verbose {
        add("verbose".to_owned(), theme.accent());
    }
    if chat.info.mode != "build" {
        add(chat.info.mode.clone(), theme.warn());
    }
    if let Some(sandbox) = &chat.sandbox {
        let (label, colour) =
            sandbox_label(sandbox, theme).unwrap_or(("commands off", theme.signal_colour()));
        let style = if colour == theme.muted() {
            theme.dim()
        } else {
            theme.pill(colour)
        };
        add(label.to_owned(), style);
    }
    if let Some(percent) = context_percent(chat) {
        let style = if percent >= 90.0 {
            theme.bad()
        } else if percent >= 70.0 {
            theme.warn()
        } else {
            theme.dim()
        };
        add(format!("{percent:.0}% context"), style);
    }
    let right_width = widgets::width(&right);
    let room = (area.width as usize).saturating_sub(right_width + 3);
    let path = format::tilde(&chat.info.workspace);
    let model = format::describe_model(&chat.info.provider, &chat.info.model);
    let mut left = vec![Span::styled(
        format::shorten(&path, room.max(8)),
        theme.strong(),
    )];
    if path.chars().count() + 3 + model.chars().count() <= room {
        left.push(Span::raw("   "));
        left.push(Span::styled(model, theme.dim()));
    }
    frame.render_widget(Paragraph::new(Line::from(left)), area);
    if right_width + 3 < area.width as usize {
        frame.render_widget(
            Paragraph::new(Line::from(right)).alignment(Alignment::Right),
            area,
        );
    }
}

/// The header's words and colour for the sandbox's network mode. `None` means commands are off.
/// The safe modes are grey; full network access is amber, the one mode that reaches anything.
fn sandbox_label(status: &str, theme: Theme) -> Option<(&'static str, Color)> {
    if status.contains("network off") {
        Some(("no network", theme.muted()))
    } else if status.contains("network trusted") {
        Some(("trusted hosts only", theme.muted()))
    } else if status.contains("network full") {
        Some(("full network", theme.signal_colour()))
    } else {
        None
    }
}

/// How full the context window is, from the latest model call.
fn context_percent(chat: &ChatState) -> Option<f64> {
    let window = chat.info.context_window.filter(|w| *w > 0)?;
    let used = chat.last_input?;
    Some(used as f64 * 100.0 / window as f64)
}

fn draw_transcript(frame: &mut Frame, area: Rect, chat: &ChatState, theme: Theme) {
    let view = transcript::View {
        width: area.width as usize,
        theme: &theme,
        verbose: chat.verbose,
        expanded: &chat.expanded,
        context_window: chat.info.context_window,
        cache: &chat.markdown,
    };
    let key = transcript::fingerprint(&chat.entries, &view);
    let layout = {
        let mut cache = chat.layout_cache.borrow_mut();
        match &*cache {
            Some((cached, layout)) if *cached == key => std::rc::Rc::clone(layout),
            _ => {
                let layout = std::rc::Rc::new(transcript::render(&chat.entries, &view));
                *cache = Some((key, std::rc::Rc::clone(&layout)));
                layout
            }
        }
    };
    let height = area.height as usize;
    let total = layout.lines.len();
    let max_scroll = total.saturating_sub(height);
    chat.max_scroll.set(max_scroll);
    let scroll = chat.scroll.min(max_scroll);
    let end = total - scroll;
    let start = end.saturating_sub(height);
    // Remember where things landed, so a mouse click can be matched to a block.
    chat.view_area.set(area);
    chat.view_top.set(start);
    *chat.toggles.borrow_mut() = layout.toggles.clone();
    let visible: Vec<Line> = layout.lines[start..end].to_vec();
    frame.render_widget(Paragraph::new(visible), area);
}

/// The rule above the message box. It carries what Typic is doing on the left and the keys
/// that apply right now on the right, so the bottom of the screen costs one row, not three.
fn draw_rule(frame: &mut Frame, area: Rect, chat: &ChatState, theme: Theme) {
    let mut status: Vec<Span> = Vec::new();
    if chat.loading {
        status.push(Span::styled(spinner(chat.tick), theme.accent()));
        status.push(Span::styled(" opening the chat", theme.text()));
    } else if chat.busy {
        status.push(Span::styled(spinner(chat.tick), theme.accent()));
        let doing = chat.status.clone().unwrap_or_else(|| "thinking".to_owned());
        status.push(Span::styled(format!(" {doing}"), theme.text()));
    } else if let Some(text) = &chat.status {
        status.push(Span::styled(text.clone(), theme.dim()));
    }
    if !chat.queued.is_empty() {
        if !status.is_empty() {
            status.push(Span::raw("   "));
        }
        status.push(pill(
            &format!("◆ {} waiting", chat.queued.len()),
            theme.pill(theme.signal_colour()),
        ));
    }
    if chat.scroll > 0 {
        if !status.is_empty() {
            status.push(Span::raw("   "));
        }
        status.push(Span::styled("↑ scrolled up, end returns", theme.dim()));
    }
    // An open question shows its own answers just above, so the rule does not repeat them.
    let keys: &[(&str, &str)] = if chat.asked.is_some() {
        &[]
    } else if !chat.suggestions.is_empty() {
        &[("tab", "select"), ("esc", "dismiss")]
    } else if chat.busy {
        &[("esc", "stop"), ("enter", "queue"), ("ctrl+k", "commands")]
    } else {
        &[("enter", "send"), ("ctrl+k", "commands"), ("f1", "help")]
    };
    let width = area.width as usize;
    let used = widgets::width(&status);
    // Keys drop from the end until the line fits.
    let mut shown = keys.len();
    let mut hint = hints(&keys[..shown], theme);
    while shown > 0 && used + widgets::width(&hint.spans) + 8 > width {
        shown -= 1;
        hint = hints(&keys[..shown], theme);
    }
    let hint_width = if shown == 0 {
        0
    } else {
        widgets::width(&hint.spans)
    };
    let mut spans = vec![Span::styled("── ", theme.border())];
    let lead = if status.is_empty() { 0 } else { used + 1 };
    spans.extend(status);
    if lead > 0 {
        spans.push(Span::raw(" "));
    }
    let fill = width.saturating_sub(3 + lead + hint_width + usize::from(hint_width > 0));
    spans.push(Span::styled("─".repeat(fill), theme.border()));
    if hint_width > 0 {
        spans.push(Span::raw(" "));
        spans.extend(hint.spans);
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The message box: a teal prompt and the text, with nothing around it.
fn draw_input(frame: &mut Frame, area: Rect, chat: &ChatState, theme: Theme) {
    frame.render_widget(
        Paragraph::new(Span::styled("› ", theme.accent())),
        Rect { width: 2, ..area },
    );
    let text_area = Rect {
        x: area.x + 2,
        width: area.width.saturating_sub(2),
        ..area
    };
    if chat.input.is_empty() {
        let hint = if chat.busy {
            "type the next message; it sends when this reply ends"
        } else {
            "ask about this folder, or type / for commands"
        };
        frame.render_widget(Paragraph::new(Span::styled(hint, theme.dim())), text_area);
    } else {
        frame.render_widget(
            Paragraph::new(Span::styled(chat.input.text().to_owned(), theme.text())),
            text_area,
        );
        place_cursor(frame, text_area, chat.input.cursor_line_col());
    }
}

/// The open question, docked above the message box: an amber rule down the side, what Typic
/// wants to do, what it would change, and the three answers.
fn question_lines(
    chat: &ChatState,
    width: usize,
    screen_height: u16,
    theme: Theme,
) -> Option<Vec<Line<'static>>> {
    chat.asked.as_ref()?;
    let (question, preview) = chat
        .entries
        .iter()
        .rev()
        .find_map(|entry| match entry {
            Entry::Decision {
                what,
                answer: None,
                preview,
            } => Some((what.clone(), preview.clone())),
            _ => None,
        })
        .unwrap_or_else(|| ("do something on this computer".to_owned(), None));
    let (action, summary) = question
        .split_once(": ")
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .unwrap_or_else(|| (question.clone(), String::new()));
    let bar = || Span::styled("┃ ", theme.signal());
    let room = width.saturating_sub(6).max(8);
    let mut lines = vec![Line::from(vec![
        bar(),
        Span::styled(format!("◆ typic wants to {action}"), theme.signal()),
    ])];
    if !summary.is_empty() {
        lines.push(Line::from(vec![
            bar(),
            Span::raw("  "),
            Span::styled(format::shorten(&summary, room), theme.strong()),
        ]));
    }
    // The change is shown in full on a tall screen and cut short on a small one, so the
    // conversation above keeps at least half the screen.
    let most = usize::from(screen_height / 3)
        .saturating_sub(4)
        .clamp(2, 12);
    if let Some(preview) = preview {
        let rows: Vec<&str> = preview.lines().collect();
        for row in rows.iter().take(most) {
            let style = match row.chars().next() {
                Some('+') => theme.good(),
                Some('-') => theme.frame(theme.red()),
                _ => theme.dim(),
            };
            lines.push(Line::from(vec![
                bar(),
                Span::raw("  "),
                Span::styled("│ ", theme.border()),
                Span::styled(format::shorten(row, room.saturating_sub(2)), style),
            ]));
        }
        if rows.len() > most {
            lines.push(Line::from(vec![
                bar(),
                Span::raw("  "),
                Span::styled(format!("  {} more lines", rows.len() - most), theme.dim()),
            ]));
        }
    }
    lines.push(Line::from(vec![bar()]));
    let mut answers = vec![bar()];
    for (index, (key, label)) in [
        ("y", "allow"),
        ("a", "always, this folder (saved)"),
        ("n", "not now"),
    ]
    .into_iter()
    .enumerate()
    {
        if index > 0 {
            answers.push(Span::raw("      "));
        }
        answers.push(Span::styled(key, theme.signal()));
        answers.push(Span::styled(format!(" {label}"), theme.text()));
    }
    lines.push(Line::from(answers));
    Some(lines)
}

// ---------------------------------------------------------------------------------------------
// Overlays
// ---------------------------------------------------------------------------------------------

fn draw_help(frame: &mut Frame, area: Rect, theme: Theme) {
    let rows = [
        ("enter", "send your message"),
        ("ctrl+j", "new line in your message"),
        ("esc", "stop the reply that is running"),
        ("ctrl+c", "stop the reply, or quit when idle"),
        ("ctrl+k", "every command, searchable"),
        ("ctrl+o", "your other chats"),
        ("f2", "verbose: reasoning and tool output"),
        ("ctrl+t", "open or fold every block on screen"),
        ("click ▸", "open a block, or fold it again"),
        ("wheel, pgup", "scroll the conversation"),
        ("↑ ↓", "bring back messages you sent"),
    ];
    let width = area.width.saturating_sub(4).min(64);
    let inner_width = width.saturating_sub(4) as usize;
    let mut lines: Vec<Line> = rows
        .iter()
        .map(|(key, text)| {
            let cap = keycap(key, theme);
            let gap = 14usize.saturating_sub(cap.content.chars().count());
            Line::from(vec![
                cap,
                Span::raw(" ".repeat(gap)),
                Span::styled((*text).to_owned(), theme.text()),
            ])
        })
        .collect();
    lines.push(Line::default());
    let commands = "/new  /model  /chats  /search  /undo  /network  /forget  /verbose  /expand  /stats  /copy  /export  /quit";
    for row in transcript::wrap(commands, inner_width) {
        lines.push(Line::from(Span::styled(row, theme.dim())));
    }
    lines.push(Line::default());
    lines.push(hints(&[("esc", "close")], theme));
    let rect = popup(area, width, lines.len() as u16 + 2);
    frame.render_widget(Clear, rect);
    let block = dialog("keys and commands", theme);
    let inner = inset(block.inner(rect), 1, 0);
    frame.render_widget(block, rect);
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_palette(frame: &mut Frame, area: Rect, picker: &Picker<PaletteItem>, theme: Theme) {
    let rect = popup(area, 74, 20);
    frame.render_widget(Clear, rect);
    let block = dialog("commands", theme);
    let inner = inset(block.inner(rect), 1, 0);
    frame.render_widget(block, rect);
    let [query, list, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    let typed = picker.query();
    let query_line = if typed.is_empty() {
        Line::from(vec![
            Span::styled("› ", theme.accent()),
            Span::styled("type to filter", theme.dim()),
        ])
    } else {
        Line::from(vec![
            Span::styled("› ", theme.accent()),
            Span::styled(typed.to_owned(), theme.strong()),
        ])
    };
    frame.render_widget(Paragraph::new(query_line), query);

    let mut lines: Vec<Line> = Vec::new();
    let mut selected_line = 0usize;
    for (_, selected, index) in picker.rows() {
        let Some(item) = picker.item(index) else {
            continue;
        };
        if selected {
            selected_line = lines.len();
        }
        let lead = if selected {
            Span::styled("▌ ", theme.accent())
        } else {
            Span::raw("  ")
        };
        let key = if item.key.is_empty() {
            String::new()
        } else {
            format!("{}  ", item.key)
        };
        let spans = vec![
            lead,
            Span::styled(format!("{:<18}", item.label), theme.strong()),
            Span::styled(item.detail.to_owned(), theme.soft()),
            Span::styled(format!("  {key}"), theme.dim()),
        ];
        lines.push(Line::from(spans));
    }
    if picker.is_empty() {
        lines.push(Line::from(Span::styled(
            "  nothing matches that",
            theme.dim(),
        )));
    }
    let start = scroll_window(selected_line, lines.len(), list.height as usize);
    let visible: Vec<Line> = lines
        .into_iter()
        .skip(start)
        .take(list.height as usize)
        .collect();
    frame.render_widget(Paragraph::new(visible), list);
    frame.render_widget(
        Paragraph::new(hints(
            &[("↑↓", "choose"), ("enter", "run"), ("esc", "close")],
            theme,
        )),
        footer,
    );
}

fn draw_sessions(
    frame: &mut Frame,
    area: Rect,
    chat: &ChatState,
    picker: &Picker<typic_protocol::SessionInfo>,
    theme: Theme,
) {
    let rows = picker.rows().count().max(1) as u16;
    let rect = popup(area, 88, (rows + 6).clamp(8, area.height.saturating_sub(2)));
    frame.render_widget(Clear, rect);
    let block = dialog("your chats", theme);
    let inner = inset(block.inner(rect), 1, 0);
    frame.render_widget(block, rect);
    let [tabs, list, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    let (all_style, here_style) = if chat.sessions_here {
        (
            theme.tab(),
            theme.accent().add_modifier(Modifier::UNDERLINED),
        )
    } else {
        (
            theme.accent().add_modifier(Modifier::UNDERLINED),
            theme.tab(),
        )
    };
    let tab_line = Line::from(vec![
        pill("All chats", all_style),
        Span::raw("    "),
        pill("This folder", here_style),
        Span::raw("    "),
        Span::styled("tab switches", theme.dim()),
    ]);
    frame.render_widget(Paragraph::new(tab_line), tabs);

    let width = list.width as usize;
    let mut lines: Vec<Line> = Vec::new();
    let mut selected_line = 0usize;
    for (_, selected, index) in picker.rows() {
        let Some(info) = picker.item(index) else {
            continue;
        };
        if selected {
            selected_line = lines.len();
        }
        let lead = if selected {
            Span::styled("▌ ", theme.accent())
        } else {
            Span::raw("  ")
        };
        let mark = if info.busy {
            Span::styled("◌ ", theme.accent())
        } else {
            Span::raw("  ")
        };
        let folder = format::tilde(&info.workspace);
        let title = info
            .title
            .as_deref()
            .map(format::plain_title)
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| folder.rsplit('/').next().unwrap_or(&folder).to_owned());
        let age = format::ago(info.created_ms);
        let model = format::describe_model(&info.provider, &info.model);
        let room = width.saturating_sub(4 + 14 + 22);
        let title_width = (room * 52 / 100).max(12);
        let folder_width = room.saturating_sub(title_width + 2);
        let model_width = 20usize.min(width.saturating_sub(title_width + folder_width + 4));
        let title_style = if selected {
            theme.selected()
        } else {
            theme.text()
        };
        let spans = vec![
            lead,
            mark,
            Span::styled(
                format!("{:<title_width$}", format::shorten(&title, title_width)),
                title_style,
            ),
            Span::raw("  "),
            Span::styled(
                format!("{:<folder_width$}", format::shorten(&folder, folder_width)),
                theme.dim(),
            ),
            Span::raw("  "),
            Span::styled(
                format!(
                    "{:<model_width$}",
                    format::shorten(&format::clean_terminal(&model), model_width)
                ),
                theme.dim(),
            ),
            Span::styled(format!("{age:>12}"), theme.dim()),
        ];
        lines.push(Line::from(spans));
    }
    if picker.is_empty() {
        let message = if chat.sessions_here {
            "  no chats in this folder · tab shows all folders"
        } else {
            "  no chats yet"
        };
        lines.push(Line::from(Span::styled(message, theme.dim())));
    }
    let start = scroll_window(selected_line, lines.len(), list.height as usize);
    let visible: Vec<Line> = lines
        .into_iter()
        .skip(start)
        .take(list.height as usize)
        .collect();
    frame.render_widget(Paragraph::new(visible), list);
    frame.render_widget(
        Paragraph::new(hints(
            &[
                ("↑↓", "choose"),
                ("enter", "open"),
                ("ctrl+d", "delete"),
                ("esc", "close"),
            ],
            theme,
        )),
        footer,
    );
}

fn draw_files(frame: &mut Frame, area: Rect, picker: &Picker<String>, theme: Theme) {
    let rect = popup(area, 88, 20);
    frame.render_widget(Clear, rect);
    let block = dialog("attach a file", theme);
    let inner = inset(block.inner(rect), 1, 0);
    frame.render_widget(block, rect);
    let [query, list, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let typed = picker.query();
    let query_line = if typed.is_empty() {
        Line::from(vec![
            Span::styled("› ", theme.accent()),
            Span::styled("type part of a path", theme.dim()),
        ])
    } else {
        Line::from(vec![
            Span::styled("› ", theme.accent()),
            Span::styled(typed.to_owned(), theme.strong()),
        ])
    };
    frame.render_widget(Paragraph::new(query_line), query);

    let mut lines: Vec<Line> = Vec::new();
    let mut selected_line = 0usize;
    for (label, selected, _) in picker.rows() {
        if selected {
            selected_line = lines.len();
        }
        lines.push(Line::from(vec![
            Span::styled(if selected { "› " } else { "  " }, theme.accent()),
            Span::styled(
                label.to_owned(),
                if selected {
                    theme.strong()
                } else {
                    theme.dim()
                },
            ),
        ]));
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled("no matching files", theme.dim())));
    }
    let visible = list.height as usize;
    let start = selected_line.saturating_sub(visible.saturating_sub(1));
    frame.render_widget(
        Paragraph::new(
            lines
                .into_iter()
                .skip(start)
                .take(visible)
                .collect::<Vec<_>>(),
        ),
        list,
    );
    frame.render_widget(
        hints(&[("enter", "attach"), ("esc", "cancel")], theme),
        footer,
    );
}

fn draw_search(
    frame: &mut Frame,
    area: Rect,
    chat: &ChatState,
    picker: &Picker<typic_protocol::wire::SearchHit>,
    theme: Theme,
) {
    let rect = popup(area, 88, 20);
    frame.render_widget(Clear, rect);
    let block = dialog("search your chats", theme);
    let inner = inset(block.inner(rect), 1, 0);
    frame.render_widget(block, rect);
    let [query, list, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let typed = chat.search_input.text();
    let query_line = if typed.is_empty() {
        Line::from(vec![
            Span::styled("› ", theme.accent()),
            Span::styled("a word or phrase, then enter", theme.dim()),
        ])
    } else {
        Line::from(vec![
            Span::styled("› ", theme.accent()),
            Span::styled(typed.to_owned(), theme.strong()),
        ])
    };
    frame.render_widget(Paragraph::new(query_line), query);

    let mut lines: Vec<Line> = Vec::new();
    let mut selected_line = 0usize;
    for (_, selected, index) in picker.rows() {
        let Some(hit) = picker.item(index) else {
            continue;
        };
        if selected {
            selected_line = lines.len();
        }
        let lead = if selected {
            Span::styled("▌ ", theme.accent())
        } else {
            Span::raw("  ")
        };
        let title = hit
            .title
            .clone()
            .unwrap_or_else(|| format::tilde(&hit.workspace));
        let spans = vec![
            lead,
            Span::styled(format!("{title}  "), theme.strong()),
            Span::styled(hit.snippet.clone(), theme.soft()),
        ];
        lines.push(Line::from(spans));
    }
    if picker.is_empty() {
        let message = if chat.searched.is_some() {
            "  no chat has that word"
        } else {
            "  type what you remember, then press enter"
        };
        lines.push(Line::from(Span::styled(message, theme.dim())));
    }
    let start = scroll_window(selected_line, lines.len(), list.height as usize);
    let visible: Vec<Line> = lines
        .into_iter()
        .skip(start)
        .take(list.height as usize)
        .collect();
    frame.render_widget(Paragraph::new(visible), list);
    frame.render_widget(
        Paragraph::new(hints(
            &[
                ("enter", "search or open"),
                ("↑↓", "choose"),
                ("esc", "close"),
            ],
            theme,
        )),
        footer,
    );
}

fn draw_delete(frame: &mut Frame, area: Rect, folder: &str, theme: Theme) {
    let rect = popup(area, 60, 7);
    frame.render_widget(Clear, rect);
    let block = panel(" Delete this chat? ", true, theme)
        .border_style(theme.frame(theme.red()))
        .style(theme.surface());
    let inner = inset(block.inner(rect), 1, 0);
    frame.render_widget(block, rect);
    let lines = vec![
        Line::from(Span::styled(
            format!("The chat in {folder} will be removed."),
            theme.text(),
        )),
        Line::from(Span::styled("It cannot be undone.", theme.soft())),
        Line::default(),
        Line::from(vec![
            Span::styled("y", theme.bad()),
            Span::styled(" delete it", theme.text()),
            Span::raw("      "),
            Span::styled("n", theme.keycap()),
            Span::styled(" keep it", theme.text()),
        ]),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_diff(frame: &mut Frame, area: Rect, diff: &str, theme: Theme) {
    draw_text(frame, area, "uncommitted changes", diff, theme);
}

fn draw_text(frame: &mut Frame, area: Rect, title: &str, body: &str, theme: Theme) {
    let rect = popup(
        area,
        area.width.saturating_sub(8).min(120),
        area.height.saturating_sub(6),
    );
    frame.render_widget(Clear, rect);
    let block = dialog(title, theme);
    let inner = inset(block.inner(rect), 1, 1);
    frame.render_widget(block, rect);
    frame.render_widget(
        Paragraph::new(body.to_owned())
            .style(theme.strong())
            .wrap(ratatui::widgets::Wrap { trim: false })
            .scroll((0, 0)),
        inner,
    );
}

fn draw_stats(frame: &mut Frame, area: Rect, chat: &ChatState, theme: Theme) {
    let stats = chat::chat_stats(&chat.entries);
    let speed = stats
        .avg_speed
        .map_or_else(|| "—".to_owned(), |s| format!("{s:.0} tok/s"));
    let window = chat.info.context_window.filter(|w| *w > 0);
    let used = chat.last_input;
    let (context_value, context_detail) = match (used, window) {
        (Some(used), Some(window)) => (
            format!("{:.0}%", used as f64 * 100.0 / window as f64),
            format!(
                "{} of {} tokens",
                transcript::count(used),
                transcript::count(window)
            ),
        ),
        _ => (
            "—".to_owned(),
            "set context_window in the settings to see it".to_owned(),
        ),
    };
    let output_note = if stats.estimated {
        "estimated: the provider sent no counts"
    } else {
        "counted by the provider"
    };
    let rows: Vec<(&str, String, String)> = vec![
        ("replies", stats.replies.to_string(), String::new()),
        (
            "model time",
            duration(stats.model_ms),
            "all replies together".to_owned(),
        ),
        ("speed", speed, "while writing".to_owned()),
        (
            "output",
            format!("{} tokens", transcript::count(stats.output_tokens)),
            output_note.to_owned(),
        ),
        (
            "steps",
            stats.tool_calls.to_string(),
            format!("{} refused, {} failed", stats.refused, stats.failed),
        ),
        (
            "cost",
            chat.cost_usd()
                .map(|cost| format!("${cost:.4}"))
                .unwrap_or_else(|| "—".to_owned()),
            if chat.info.input_price.is_some() {
                "at the prices in your settings".to_owned()
            } else {
                "no price is saved for this model".to_owned()
            },
        ),
        ("context", context_value, context_detail),
    ];
    let mut lines: Vec<Line> = rows
        .into_iter()
        .map(|(label, value, note)| {
            Line::from(vec![
                Span::styled(format!("{label:<12}"), theme.dim()),
                Span::styled(format!("{value:<12}"), theme.strong()),
                Span::styled(note, theme.dim()),
            ])
        })
        .collect();
    lines.push(Line::default());
    lines.push(hints(&[("esc", "close")], theme));
    let rect = popup(
        area,
        area.width.saturating_sub(4).min(72),
        lines.len() as u16 + 2,
    );
    frame.render_widget(Clear, rect);
    let block = dialog("this chat", theme);
    let inner = inset(block.inner(rect), 1, 0);
    frame.render_widget(block, rect);
    frame.render_widget(Paragraph::new(lines), inner);
}

fn duration(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1000.0)
    } else {
        format!("{}m {:02}s", ms / 60_000, (ms % 60_000) / 1000)
    }
}

// ---------------------------------------------------------------------------------------------
// Layout helpers
// ---------------------------------------------------------------------------------------------

/// Where the window of a long list starts, so that the selected row stays in view.
fn scroll_window(selected: usize, total: usize, height: usize) -> usize {
    if height == 0 || total <= height {
        return 0;
    }
    selected.saturating_sub(height / 2).min(total - height)
}

fn place_cursor(frame: &mut Frame, inner: Rect, (line, column): (usize, usize)) {
    let x = inner.x.saturating_add(column as u16);
    let y = inner.y.saturating_add(line as u16);
    if x < inner.right() && y < inner.bottom() {
        frame.set_cursor_position((x, y));
    }
}

fn inset(area: Rect, horizontal: u16, vertical: u16) -> Rect {
    Rect {
        x: area.x.saturating_add(horizontal),
        y: area.y.saturating_add(vertical),
        width: area.width.saturating_sub(horizontal * 2),
        height: area.height.saturating_sub(vertical * 2),
    }
}

/// A box of the given size, centred in `area`.
fn popup(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.clamp(20, area.width.max(20)).min(area.width);
    let height = height.clamp(3, area.height.max(3)).min(area.height);
    Rect {
        x: area.x + (area.width - width) / 2,
        y: area.y + (area.height - height) / 2,
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_windows_keep_the_selection_visible() {
        assert_eq!(scroll_window(0, 5, 10), 0);
        assert_eq!(scroll_window(19, 20, 5), 15);
        let start = scroll_window(10, 30, 5);
        assert!((start..start + 5).contains(&10));
    }

    #[test]
    fn popups_are_centred_and_never_larger_than_the_screen() {
        let area = Rect::new(0, 0, 50, 20);
        let rect = popup(area, 200, 200);
        assert!(rect.width <= 50 && rect.height <= 20);
        let small = popup(area, 10, 4);
        assert!(small.x > 0 && small.y > 0);
    }

    #[test]
    fn control_characters_and_bidi_overrides_are_replaced() {
        assert_eq!(clean_symbol("safe"), "safe");
        assert_eq!(clean_symbol("a\u{1b}]0;evil\u{7}b"), "a�]0;evil�b");
        assert_eq!(clean_symbol("x\u{202e}txt"), "x�txt");
    }
}

#[cfg(test)]
mod screen_tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::style::Color;
    use typic_protocol::SessionInfo;
    use typic_protocol::wire::{ModelStats, SessionEvent};

    use super::super::setup::Known;

    fn text(buffer: &Buffer) -> String {
        let area = buffer.area;
        let mut out = String::new();
        for y in 0..area.height {
            for x in 0..area.width {
                out.push_str(buffer[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn info() -> SessionInfo {
        SessionInfo {
            id: "abc123".into(),
            title: None,
            provider: "openai".into(),
            model: "gpt-4o-mini".into(),
            created_ms: 0,
            workspace: "/work/project".into(),
            context_window: Some(128_000),
            input_price: None,
            output_price: None,
            cost_usd: 0.0,
            budget_usd: None,
            mode: "build".into(),
            plan: Vec::new(),
            parent_id: None,
            busy: false,
        }
    }

    fn stats(total: u64, ttft: u64, input: u64, output: u64) -> ModelStats {
        ModelStats {
            ttft_ms: Some(ttft),
            total_ms: total,
            input_tokens: input,
            output_tokens: output,
            estimated: false,
        }
    }

    fn render_to_text(width: u16, height: u16, draw: impl FnOnce(&mut Frame)) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(draw).unwrap();
        text(terminal.backend().buffer())
    }

    /// A chat with every kind of entry in it, for looking at and for tests.
    fn sample_chat() -> ChatState {
        let mut chat = ChatState::new(info(), true);
        chat.sandbox = Some("bubblewrap: commands run in a sandbox; network off".into());
        chat.entries = vec![
            Entry::User {
                text: "summarise the readme, then run the tests".into(),
                queued: false,
            },
            Entry::Assistant {
                text: String::new(),
                reasoning: "Read the README first, then find the test command.".into(),
                finished: true,
                stats: Some(stats(480, 90, 1400, 22)),
            },
            Entry::Tool {
                id: "t1".into(),
                name: "read_file".into(),
                arguments: r#"{"path":"README.md"}"#.into(),
                state: transcript::ToolState::Done,
                output: "# Typic\nA lightweight agent harness.".into(),
            },
            Entry::Assistant {
                text: "## Summary\n\nTypic is a **lightweight** agent with `typic-core` at its heart.\n\n- runs in your folder\n- asks before it changes anything\n\n```rust\nfn main() {\n    println!(\"hello\"); // greet\n}\n```\n\n| tool | state |\n| :--- | ---: |\n| read_file | done |\n| exec | blocked |".into(),
                reasoning: String::new(),
                finished: true,
                stats: Some(stats(2310, 420, 2100, 134)),
            },
            Entry::Tool {
                id: "t2".into(),
                name: "exec".into(),
                arguments: r#"{"command":"cargo test"}"#.into(),
                state: transcript::ToolState::Done,
                output: "test result: ok. 174 passed; 0 failed".into(),
            },
            Entry::Tool {
                id: "t3".into(),
                name: "exec".into(),
                arguments: r#"{"command":"sudo id"}"#.into(),
                state: transcript::ToolState::Blocked("sudo is never allowed".into()),
                output: "blocked: sudo is never allowed".into(),
            },
            Entry::Decision {
                what: "run a command: npm test".into(),
                answer: None,
                preview: None,
            },
        ];
        chat.last_input = Some(2100);
        chat
    }

    #[test]
    fn a_fresh_chat_carries_the_wordmark() {
        let chat = ChatState::new(info(), false);
        let theme = Theme::mono();
        let screen = render_to_text(80, 24, |frame| draw_chat(frame, frame.area(), &chat, theme));
        assert!(screen.contains("typic▌"), "{screen}");
        assert!(screen.contains("less harness, more work."), "{screen}");
        assert!(screen.contains("Ask for anything"), "{screen}");
    }

    #[test]
    fn a_used_chat_does_not_repeat_the_wordmark() {
        let chat = sample_chat();
        let theme = Theme::mono();
        let screen = render_to_text(100, 30, |frame| {
            draw_chat(frame, frame.area(), &chat, theme)
        });
        assert!(!screen.contains("less harness, more work."), "{screen}");
    }

    #[test]
    fn the_provider_page_lists_groups_and_providers() {
        let setup = Setup::new(Known::default(), false, None);
        let theme = Theme::mono();
        let screen = render_to_text(100, 30, |frame| {
            draw_setup(frame, frame.area(), &setup, theme)
        });
        assert!(screen.contains("Welcome to Typic"), "{screen}");
        assert!(screen.contains("OpenAI"), "{screen}");
        assert!(screen.contains("Ollama"), "{screen}");
    }

    #[test]
    fn typing_narrows_the_provider_page() {
        let mut setup = Setup::new(Known::default(), false, None);
        for c in "ollama".chars() {
            setup.picker.type_char(c);
        }
        let theme = Theme::mono();
        let screen = render_to_text(100, 30, |frame| {
            draw_setup(frame, frame.area(), &setup, theme)
        });
        assert!(screen.contains("Ollama"), "{screen}");
        assert!(!screen.contains("Anthropic"), "{screen}");
    }

    #[test]
    fn the_key_page_masks_what_is_typed() {
        let mut setup = Setup::new(sample_known(), false, None);
        setup.chosen = sample_known().online.unwrap().0.into_iter().next();
        setup.stage = Stage::Key;
        setup.key.set("sk-secret");
        let theme = Theme::mono();
        let screen = render_to_text(100, 30, |frame| {
            draw_setup(frame, frame.area(), &setup, theme)
        });
        assert!(screen.contains(&"•".repeat(9)), "{screen}");
        assert!(!screen.contains("sk-secret"), "{screen}");
    }

    #[test]
    fn the_chat_shows_the_folder_the_model_the_sandbox_and_the_conversation() {
        let chat = sample_chat();
        let theme = Theme::mono();
        let screen = render_to_text(110, 40, |frame| {
            draw_chat(frame, frame.area(), &chat, theme)
        });
        assert!(screen.contains("/work/project"), "{screen}");
        assert!(screen.contains("OpenAI, gpt-4o-mini"), "{screen}");
        assert!(screen.contains("no network"), "{screen}");
        assert!(screen.contains("Summary"), "{screen}");
        assert!(screen.contains("✓ read"), "{screen}");
        assert!(screen.contains("refused before it ran"), "{screen}");
        assert!(screen.contains("enter"), "{screen}");
        assert!(screen.contains("send"), "{screen}");
    }

    #[test]
    fn a_pending_approval_docks_above_the_message_box_with_three_answers() {
        let mut chat = sample_chat();
        chat.asked = Some(chat::Asked { request_id: 1 });
        let theme = Theme::mono();
        let screen = render_to_text(110, 40, |frame| {
            draw_chat(frame, frame.area(), &chat, theme)
        });
        assert!(screen.contains("typic wants to run a command"), "{screen}");
        let rows: Vec<&str> = screen.lines().collect();
        let asked = rows
            .iter()
            .position(|r| r.contains("typic wants to"))
            .unwrap();
        let prompt = rows.iter().position(|r| r.contains("› ask about")).unwrap();
        assert!(
            asked < prompt && prompt - asked < 8,
            "docked above the box: {screen}"
        );
        assert!(screen.contains("npm test"), "{screen}");
        assert!(screen.contains("always, this folder"), "{screen}");
    }

    #[test]
    fn the_palette_filters_its_commands() {
        let mut chat = sample_chat();
        chat.overlay = Some(Overlay::Palette(chat::palette()));
        if let Some(Overlay::Palette(picker)) = &mut chat.overlay {
            for c in "stats".chars() {
                picker.type_char(c);
            }
        }
        let theme = Theme::mono();
        let screen = render_to_text(110, 40, |frame| {
            draw_chat(frame, frame.area(), &chat, theme)
        });
        assert!(screen.contains("commands"), "{screen}");
        assert!(screen.contains("Stats"), "{screen}");
        assert!(!screen.contains("Switch model"), "{screen}");
    }

    #[test]
    fn the_stats_overlay_shows_the_numbers_of_this_chat() {
        let mut chat = sample_chat();
        chat.overlay = Some(Overlay::Stats);
        let theme = Theme::mono();
        let screen = render_to_text(110, 40, |frame| {
            draw_chat(frame, frame.area(), &chat, theme)
        });
        for label in [
            "replies",
            "model time",
            "speed",
            "output",
            "steps",
            "context",
        ] {
            assert!(screen.contains(label), "{label} missing: {screen}");
        }
        assert!(screen.contains("1 refused"), "{screen}");
    }

    #[test]
    fn the_chats_list_can_be_narrowed_to_this_folder() {
        let mut chat = sample_chat();
        chat.sessions_here = true;
        chat.overlay = Some(Overlay::Sessions(Picker::new(Vec::new())));
        let theme = Theme::mono();
        let screen = render_to_text(110, 40, |frame| {
            draw_chat(frame, frame.area(), &chat, theme)
        });
        assert!(screen.contains("All chats"), "{screen}");
        assert!(screen.contains("This folder"), "{screen}");
    }

    #[test]
    fn the_model_page_shows_each_models_context_price_and_abilities() {
        let setup = sample_model_page();
        let theme = Theme::mono();
        let screen = render_to_text(110, 30, |frame| {
            draw_setup(frame, frame.area(), &setup, theme)
        });
        assert!(screen.contains("Claude Sonnet"), "{screen}");
        assert!(screen.contains("200k"), "{screen}");
        assert!(screen.contains("$3 / $15"), "{screen}");
        assert!(screen.contains("reasoning, images"), "{screen}");
        assert!(screen.contains("using ANTHROPIC_API_KEY"), "{screen}");
        assert!(
            !screen.contains("context window in tokens"),
            "no question about it: {screen}"
        );
    }

    #[test]
    fn the_provider_page_puts_services_with_a_key_first_and_names_the_key() {
        let mut known = sample_known();
        known
            .env
            .insert("ANTHROPIC_API_KEY".into(), "sk-ant".into());
        let setup = Setup::new(known, false, None);
        let theme = Theme::mono();
        let screen = render_to_text(110, 30, |frame| {
            draw_setup(frame, frame.area(), &setup, theme)
        });
        let rows: Vec<&str> = screen.lines().collect();
        let ready = rows
            .iter()
            .position(|r| r.contains("Keys found on this computer"))
            .unwrap();
        let online = rows
            .iter()
            .position(|r| r.contains("Online services"))
            .unwrap();
        assert!(ready < online, "{screen}");
        assert!(screen.contains("key: ANTHROPIC_API_KEY"), "{screen}");
        assert!(screen.contains("listed by models.dev"), "{screen}");
    }

    const SAMPLE_CATALOGUE: &str = r#"{
      "anthropic": {"name":"Anthropic","env":["ANTHROPIC_API_KEY"],"npm":"@ai-sdk/anthropic","models":{
        "claude-sonnet":{"name":"Claude Sonnet","tool_call":true,"reasoning":true,"attachment":true,"release_date":"2025-09-29",
          "limit":{"context":200000,"output":64000},"cost":{"input":3,"output":15}},
        "claude-haiku":{"name":"Claude Haiku","tool_call":true,"release_date":"2025-10-15",
          "limit":{"context":200000,"output":64000},"cost":{"input":1,"output":5}}}},
      "openai": {"name":"OpenAI","env":["OPENAI_API_KEY"],"npm":"@ai-sdk/openai","models":{
        "gpt-5":{"name":"GPT-5","tool_call":true,"reasoning":true,"release_date":"2025-08-07",
          "limit":{"context":400000,"output":128000},"cost":{"input":1.25,"output":10}}}},
      "openrouter": {"name":"OpenRouter","env":["OPENROUTER_API_KEY"],"api":"https://openrouter.ai/api/v1","models":{
        "x":{"name":"X","tool_call":true,"limit":{"context":131072}}}},
      "zai": {"name":"Z.AI","env":["ZHIPU_API_KEY"],"api":"https://api.z.ai/api/paas/v4","models":{
        "glm":{"name":"GLM","tool_call":true,"limit":{"context":128000}}}}
    }"#;

    fn sample_known() -> Known {
        let online = crate::catalog::parse_models_dev(SAMPLE_CATALOGUE).unwrap();
        Known {
            online: Some((online, std::time::Duration::from_secs(60))),
            ..Known::default()
        }
    }

    fn sample_model_page() -> Setup {
        let mut known = sample_known();
        known
            .env
            .insert("ANTHROPIC_API_KEY".into(), "sk-ant".into());
        let mut setup = Setup::new(known, false, None);
        let anthropic = setup
            .providers
            .iter()
            .find(|p| p.id == "anthropic")
            .unwrap()
            .clone();
        setup.chosen = Some(anthropic.clone());
        setup.key_source = Some("ANTHROPIC_API_KEY".into());
        setup.stage = Stage::Models;
        setup.on_models(Ok(anthropic.models));
        setup
    }

    #[test]
    fn a_turn_streams_into_the_chat_and_finishes_with_its_footer() {
        let mut chat = ChatState::new(info(), true);
        chat.loading = false;
        chat.on_event(SessionEvent::TurnStarted);
        chat.on_event(SessionEvent::TextDelta {
            text: "Here is the summary.".into(),
        });
        chat.on_event(SessionEvent::ModelCall {
            ttft_ms: Some(40),
            total_ms: 900,
            input_tokens: 1200,
            output_tokens: 12,
            estimated: false,
        });
        chat.on_event(SessionEvent::TurnFinished {
            outcome: "completed".into(),
            message: None,
        });
        let theme = Theme::mono();
        let screen = render_to_text(110, 30, |frame| {
            draw_chat(frame, frame.area(), &chat, theme)
        });
        assert!(screen.contains("Here is the summary."), "{screen}");
        assert!(screen.contains("12 out"), "{screen}");
    }

    /// Writes a few frames as pictures, so that colours and shapes can be looked at. Runs only
    /// when TYPIC_SNAPSHOT_DIR is set, because it writes files.
    #[test]
    fn snapshots_for_looking_at() {
        let Some(dir) = std::env::var_os("TYPIC_SNAPSHOT_DIR") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        let theme = Theme::colour_only();
        let chat = sample_chat();
        write(&dir, "chat", 110, 36, |frame| {
            draw_chat(frame, frame.area(), &chat, theme)
        });
        for (width, height) in [(60, 20), (80, 24), (200, 50)] {
            write(
                &dir,
                &format!("chat-{width}x{height}"),
                width,
                height,
                |frame| draw_chat(frame, frame.area(), &chat, theme),
            );
        }
        write_on(
            &dir,
            "chat-light",
            110,
            36,
            ("#fbfbf9", "#1f2023"),
            |frame| draw_chat(frame, frame.area(), &chat, theme),
        );

        let mut verbose = sample_chat();
        verbose.verbose = true;
        verbose.expanded.insert((2, transcript::Block::Output));
        verbose.expanded.insert((1, transcript::Block::Reasoning));
        write(&dir, "verbose", 110, 36, |frame| {
            draw_chat(frame, frame.area(), &verbose, theme)
        });

        let mut asking = sample_chat();
        asking.asked = Some(chat::Asked { request_id: 3 });
        write(&dir, "approval", 110, 36, |frame| {
            draw_chat(frame, frame.area(), &asking, theme)
        });
        write(&dir, "approval-80x24", 80, 24, |frame| {
            draw_chat(frame, frame.area(), &asking, theme)
        });

        let mut palette = sample_chat();
        palette.overlay = Some(Overlay::Palette(chat::palette()));
        write(&dir, "palette", 110, 36, |frame| {
            draw_chat(frame, frame.area(), &palette, theme)
        });

        let mut stats = sample_chat();
        stats.overlay = Some(Overlay::Stats);
        write(&dir, "stats", 110, 36, |frame| {
            draw_chat(frame, frame.area(), &stats, theme)
        });

        let setup = Setup::new(Known::default(), false, None);
        write(&dir, "setup", 100, 30, |frame| {
            draw_setup(frame, frame.area(), &setup, theme)
        });

        let mut chats = sample_chat();
        let here = SessionInfo {
            mode: "build".into(),
            plan: Vec::new(),
            parent_id: None,
            busy: true,
            ..info()
        };
        let elsewhere = SessionInfo {
            id: "blog".into(),
            workspace: "/home/you/blog".into(),
            provider: "custom".into(),
            model: "llama3.2".into(),
            context_window: None,
            ..info()
        };
        let items = vec![
            (chat::session_label(&here), here),
            (chat::session_label(&elsewhere), elsewhere),
        ];
        chats.overlay = Some(Overlay::Sessions(Picker::new(items)));
        write(&dir, "chats", 110, 36, |frame| {
            draw_chat(frame, frame.area(), &chats, theme)
        });

        let mut help = sample_chat();
        help.overlay = Some(Overlay::Help);
        write(&dir, "help", 110, 36, |frame| {
            draw_chat(frame, frame.area(), &help, theme)
        });

        let models = sample_model_page();
        write(&dir, "models", 110, 30, |frame| {
            draw_setup(frame, frame.area(), &models, theme)
        });
        let mut keyed = sample_known();
        keyed.env.insert("OPENAI_API_KEY".into(), "sk".into());
        let providers = Setup::new(keyed, false, None);
        write(&dir, "providers", 110, 30, |frame| {
            draw_setup(frame, frame.area(), &providers, theme)
        });
    }

    fn write(
        dir: &std::path::Path,
        name: &str,
        width: u16,
        height: u16,
        draw: impl FnOnce(&mut Frame),
    ) {
        write_on(dir, name, width, height, ("#1e1f22", "#d4d4d4"), draw);
    }

    /// Writes a frame as it looks on a terminal whose own background and text are `ground`.
    fn write_on(
        dir: &std::path::Path,
        name: &str,
        width: u16,
        height: u16,
        ground: (&str, &str),
        draw: impl FnOnce(&mut Frame),
    ) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(draw).unwrap();
        let svg = to_svg(terminal.backend().buffer(), ground);
        std::fs::write(dir.join(format!("{name}.svg")), svg).unwrap();
    }

    /// The frame as an SVG picture: each cell is a square of its background with its symbol in
    /// its foreground colour.
    fn to_svg(buffer: &Buffer, (ground, ink): (&str, &str)) -> String {
        const CELL_W: u32 = 10;
        const CELL_H: u32 = 20;
        let area = buffer.area;
        let (w, h) = (
            u32::from(area.width) * CELL_W,
            u32::from(area.height) * CELL_H,
        );
        let mut out = format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w}\" height=\"{h}\" viewBox=\"0 0 {w} {h}\">\
             <rect width=\"{w}\" height=\"{h}\" fill=\"{ground}\"/>\
             <style>text{{font-family:'DejaVu Sans Mono',monospace;font-size:15px}}</style>"
        );
        for y in 0..area.height {
            for x in 0..area.width {
                let cell = &buffer[(x, y)];
                let mut fg = hex(cell.fg, ink);
                let mut bg = hex(cell.bg, "");
                if cell.modifier.contains(Modifier::REVERSED) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                let (px, py) = (u32::from(x) * CELL_W, u32::from(y) * CELL_H);
                if !bg.is_empty() {
                    out.push_str(&format!(
                        "<rect x=\"{px}\" y=\"{py}\" width=\"{CELL_W}\" height=\"{CELL_H}\" fill=\"{bg}\"/>"
                    ));
                }
                let symbol = cell.symbol();
                if symbol.trim().is_empty() {
                    continue;
                }
                let weight = if cell.modifier.contains(Modifier::BOLD) {
                    "bold"
                } else {
                    "normal"
                };
                let style = if cell.modifier.contains(Modifier::ITALIC) {
                    "italic"
                } else {
                    "normal"
                };
                let opacity = if cell.modifier.contains(Modifier::DIM) {
                    "0.6"
                } else {
                    "1"
                };
                out.push_str(&format!(
                    "<text x=\"{px}\" y=\"{}\" fill=\"{fg}\" font-weight=\"{weight}\" font-style=\"{style}\" opacity=\"{opacity}\">{}</text>",
                    py + 15,
                    escape(symbol)
                ));
            }
        }
        out.push_str("</svg>");
        out
    }

    fn hex(colour: Color, default: &str) -> String {
        match colour {
            Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
            Color::Reset => default.to_owned(),
            _ => default.to_owned(),
        }
    }

    fn escape(symbol: &str) -> String {
        symbol
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    #[test]
    fn the_header_names_the_network_mode_in_its_own_colour() {
        let off = sandbox_label(
            "bubblewrap: commands run in a sandbox; network off",
            Theme::colour_only(),
        )
        .unwrap();
        assert_eq!((off.0, off.1), ("no network", Theme::colour_only().muted()));
        let trusted = sandbox_label(
            "bubblewrap: commands run in a sandbox; network trusted (16 hosts)",
            Theme::colour_only(),
        )
        .unwrap();
        assert_eq!(
            (trusted.0, trusted.1),
            ("trusted hosts only", Theme::colour_only().muted())
        );
        let full = sandbox_label(
            "bubblewrap: commands run in a sandbox; network full",
            Theme::colour_only(),
        )
        .unwrap();
        assert_eq!(
            (full.0, full.1),
            ("full network", Theme::colour_only().signal_colour())
        );
        assert!(
            sandbox_label("off: install bubblewrap", Theme::colour_only()).is_none(),
            "commands off"
        );
    }
}
