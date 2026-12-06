//! The conversation as it appears on screen: user blocks, replies, and cards for tool calls,
//! permission questions and errors. Reasoning, tool output and statistics fold open and shut.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use typic_protocol::wire::ModelStats;

use super::markdown;
use super::theme::Theme;
use super::widgets::pill;
use crate::format;

#[derive(Debug, Clone, PartialEq)]
pub enum ToolState {
    Running,
    Done,
    /// Refused by the command policy or the sandbox before anything ran. Holds the reason.
    Blocked(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    User {
        text: String,
        queued: bool,
    },
    /// One model response. `reasoning` is the model's trace when it exposes one. `stats` is
    /// set once the service reports the response's timing and token counts.
    Assistant {
        text: String,
        reasoning: String,
        finished: bool,
        stats: Option<ModelStats>,
    },
    Tool {
        id: String,
        name: String,
        arguments: String,
        state: ToolState,
        output: String,
    },
    /// Something Typic wants the user to decide. `answer` is `None` while the question is open.
    /// `preview` shows what the call would change, when the tool could work that out.
    Decision {
        what: String,
        answer: Option<bool>,
        preview: Option<String>,
    },
    Notice(String),
    Error(String),
}

/// The parts of an entry that fold away and open when clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Block {
    Reasoning,
    Output,
    Stats,
}

/// Everything the layout depends on besides the entries themselves.
pub struct View<'a> {
    pub width: usize,
    pub theme: &'a Theme,
    /// Shows reasoning and tool output. Statistics are shown either way.
    pub verbose: bool,
    /// Blocks that are open, by entry index.
    pub expanded: &'a HashSet<(usize, Block)>,
    pub context_window: Option<u64>,
    pub cache: &'a Cache,
}

/// A clickable line and the block it opens or folds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Toggle {
    pub line: usize,
    pub entry: usize,
    pub block: Block,
}

#[derive(Debug, Default, Clone)]
pub struct Layout {
    pub lines: Vec<Line<'static>>,
    pub toggles: Vec<Toggle>,
}

/// Parsed markdown for assistant text, keyed by the text and the width it was laid out at.
/// Frames are redrawn on every animation tick, so unchanged replies must not be parsed again.
#[derive(Default)]
pub struct Cache {
    lines: RefCell<HashMap<(u64, usize, bool), Vec<Line<'static>>>>,
}

/// Enough distinct replies to keep a long chat fast without growing without limit.
const CACHE_LIMIT: usize = 512;

impl Cache {
    fn markdown(&self, text: &str, width: usize, theme: &Theme) -> Vec<Line<'static>> {
        let mut hasher = DefaultHasher::new();
        text.hash(&mut hasher);
        let key = (hasher.finish(), width, theme.colour);
        let mut cache = self.lines.borrow_mut();
        if let Some(lines) = cache.get(&key) {
            return lines.clone();
        }
        if cache.len() >= CACHE_LIMIT {
            cache.clear();
        }
        let lines = markdown::render(text, width, theme);
        cache.insert(key, lines.clone());
        lines
    }
}

/// A number that changes whenever the layout of `entries` for `view` could change. Entries only
/// ever grow and their states only move forward, so their lengths and states are enough to tell.
pub fn fingerprint(entries: &[Entry], view: &View<'_>) -> u64 {
    let mut hasher = DefaultHasher::new();
    view.width.hash(&mut hasher);
    view.verbose.hash(&mut hasher);
    view.context_window.hash(&mut hasher);
    view.theme.colour.hash(&mut hasher);
    // Order-independent over the open blocks, which is how the set is compared as well.
    let open: u64 = view
        .expanded
        .iter()
        .map(|(index, block)| {
            let mut h = DefaultHasher::new();
            (index, block).hash(&mut h);
            h.finish()
        })
        .fold(0, u64::wrapping_add);
    open.hash(&mut hasher);
    entries.len().hash(&mut hasher);
    for entry in entries {
        match entry {
            Entry::User { text, queued } => (0u8, text.len(), *queued).hash(&mut hasher),
            Entry::Assistant {
                text,
                reasoning,
                finished,
                stats,
            } => (
                1u8,
                text.len(),
                reasoning.len(),
                *finished,
                stats.as_ref().map(|s| (s.total_ms, s.output_tokens)),
            )
                .hash(&mut hasher),
            Entry::Tool { state, output, .. } => {
                let tag = match state {
                    ToolState::Running => 0u8,
                    ToolState::Done => 1,
                    ToolState::Blocked(_) => 2,
                    ToolState::Failed(_) => 3,
                };
                (2u8, tag, output.len()).hash(&mut hasher);
            }
            Entry::Decision {
                answer, preview, ..
            } => (3u8, *answer, preview.as_ref().map(String::len)).hash(&mut hasher),
            Entry::Notice(text) => (4u8, text.len()).hash(&mut hasher),
            Entry::Error(text) => (5u8, text.len()).hash(&mut hasher),
        }
    }
    hasher.finish()
}

/// The widest a reading column gets, so a wide terminal does not stretch prose across it.
pub const MAX_COLUMN: usize = 100;

/// The left edge and width of the reading column in a terminal `width` cells wide. Ordinary
/// terminals use the whole width less a two-cell margin; wide ones centre a capped column, and
/// the header and the message box line up with it.
pub fn column(width: usize) -> (usize, usize) {
    let inner = width.saturating_sub(4).max(8);
    if inner <= MAX_COLUMN {
        (2, inner)
    } else {
        ((width - MAX_COLUMN) / 2, MAX_COLUMN)
    }
}

/// Lays the entries out for the given view.
///
/// A turn reads top to bottom: your message as its anchor, then the steps Typic took, one line
/// each, then its answer, then one footer for the whole turn. Turns are separated by more space
/// than the parts inside them, and consecutive steps sit on consecutive lines.
pub fn render(entries: &[Entry], view: &View<'_>) -> Layout {
    let mut layout = Layout::default();
    let totals = turn_totals(entries);
    let mut previous: Option<&Entry> = None;
    for (index, entry) in entries.iter().enumerate() {
        let before = layout.lines.len();
        if let Some(previous) = previous {
            for _ in 0..gap(previous, entry) {
                layout.lines.push(Line::default());
            }
        }
        let after_gap = layout.lines.len();
        match entry {
            Entry::User { text, queued } => user(&mut layout, view, text, *queued),
            Entry::Assistant {
                text,
                reasoning,
                finished,
                ..
            } => assistant(
                &mut layout,
                view,
                index,
                text,
                reasoning,
                *finished,
                totals.get(&index),
            ),
            Entry::Tool {
                name,
                arguments,
                state,
                output,
                ..
            } => tool(&mut layout, view, index, name, arguments, state, output),
            Entry::Decision {
                what,
                answer,
                preview,
            } => decision(&mut layout, view, what, *answer, preview.as_deref()),
            Entry::Notice(text) => notice(&mut layout, view, text),
            Entry::Error(text) => error(&mut layout, view, text),
        }
        if layout.lines.len() == after_gap {
            // The entry drew nothing, such as a model call that only asked for a tool.
            layout.lines.truncate(before);
        } else {
            previous = Some(entry);
        }
    }
    layout
}

/// Blank lines between two entries that both drew something.
fn gap(previous: &Entry, entry: &Entry) -> usize {
    let step = |e: &Entry| matches!(e, Entry::Tool { .. } | Entry::Decision { .. });
    match entry {
        Entry::User { .. } if matches!(previous, Entry::User { .. }) => 1,
        Entry::User { .. } => 2,
        _ if step(previous) && step(entry) => 0,
        _ => 1,
    }
}

/// The figures for each whole turn, keyed by the last model call in it. A turn that used tools
/// makes several calls; the footer adds their time and output, and takes the context use of
/// the last one, which is how full the window was when the turn ended.
fn turn_totals(entries: &[Entry]) -> HashMap<usize, ModelStats> {
    let mut totals = HashMap::new();
    let mut current: Option<(usize, ModelStats)> = None;
    for (index, entry) in entries.iter().enumerate() {
        match entry {
            Entry::User { .. } => {
                if let Some((last, sum)) = current.take() {
                    totals.insert(last, sum);
                }
            }
            Entry::Assistant {
                stats: Some(stats), ..
            } => {
                let sum = match current.take() {
                    Some((_, mut sum)) => {
                        sum.total_ms = sum.total_ms.saturating_add(stats.total_ms);
                        sum.output_tokens = sum.output_tokens.saturating_add(stats.output_tokens);
                        sum.input_tokens = stats.input_tokens;
                        sum.estimated |= stats.estimated;
                        sum
                    }
                    None => ModelStats {
                        ttft_ms: stats.ttft_ms,
                        total_ms: stats.total_ms,
                        input_tokens: stats.input_tokens,
                        output_tokens: stats.output_tokens,
                        estimated: stats.estimated,
                    },
                };
                current = Some((index, sum));
            }
            _ => {}
        }
    }
    if let Some((last, sum)) = current {
        totals.insert(last, sum);
    }
    totals
}

/// Width of the reading column.
fn body_width(view: &View<'_>) -> usize {
    column(view.width).1
}

/// Places a line in the reading column.
fn push(layout: &mut Layout, view: &View<'_>, line: Line<'static>) {
    let mut spans = vec![Span::raw(" ".repeat(column(view.width).0))];
    spans.extend(line.spans);
    layout.lines.push(Line::from(spans));
}

/// Your message: the anchor of its turn, with a teal mark and bold text.
fn user(layout: &mut Layout, view: &View<'_>, text: &str, queued: bool) {
    let theme = view.theme;
    for (index, row) in wrap(text, body_width(view).saturating_sub(2))
        .into_iter()
        .enumerate()
    {
        let mark = if index == 0 {
            Span::styled("› ", theme.accent())
        } else {
            Span::raw("  ")
        };
        push(
            layout,
            view,
            Line::from(vec![mark, Span::styled(row, theme.strong())]),
        );
    }
    if queued {
        push(
            layout,
            view,
            Line::from(vec![
                Span::raw("  "),
                pill("◆ queued", theme.pill(theme.signal_colour())),
                Span::styled("  sends when the reply ends", theme.dim()),
            ]),
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn assistant(
    layout: &mut Layout,
    view: &View<'_>,
    index: usize,
    text: &str,
    reasoning: &str,
    finished: bool,
    total: Option<&ModelStats>,
) {
    let theme = view.theme;
    let has_text = !text.trim().is_empty();
    let has_reasoning = !reasoning.trim().is_empty();
    if has_reasoning && view.verbose {
        let label = vec![
            Span::styled("reasoning", theme.dim()),
            Span::styled(
                format!("  {} chars", reasoning.chars().count()),
                theme.dim(),
            ),
        ];
        if fold(layout, view, index, Block::Reasoning, label) {
            let style = theme.dim().add_modifier(Modifier::ITALIC);
            for row in wrap(reasoning, body_width(view).saturating_sub(2)) {
                push(
                    layout,
                    view,
                    Line::from(vec![
                        Span::styled("│ ", theme.border()),
                        Span::styled(row, style),
                    ]),
                );
            }
        }
    } else if has_reasoning && !has_text && !finished {
        push(
            layout,
            view,
            Line::from(Span::styled("◌ thinking", theme.dim())),
        );
    }
    if has_text {
        for line in view.cache.markdown(text, body_width(view), theme) {
            push(layout, view, line);
        }
    }
    if !finished && has_text {
        push(layout, view, Line::from(Span::styled("▍", theme.accent())));
    }
    if let Some(total) = total.filter(|_| finished) {
        stats_footer(layout, view, index, total);
    }
}

/// One quiet line under the turn's answer; it opens to the full figures.
fn stats_footer(layout: &mut Layout, view: &View<'_>, index: usize, stats: &ModelStats) {
    let theme = view.theme;
    let label = footer_spans(stats, theme);
    if fold(layout, view, index, Block::Stats, label) {
        for row in stats_details(stats, view.context_window) {
            push(
                layout,
                view,
                Line::from(vec![
                    Span::styled("│ ", theme.border()),
                    Span::styled(row, theme.dim()),
                ]),
            );
        }
    }
}

/// One step of a turn, on one line: a mark for its state and what it did. A step that failed
/// or was refused says why underneath. In verbose mode the line opens to the step's output.
fn tool(
    layout: &mut Layout,
    view: &View<'_>,
    index: usize,
    name: &str,
    arguments: &str,
    state: &ToolState,
    output: &str,
) {
    let theme = view.theme;
    let width = body_width(view);
    let (mark, mark_style, action_style, detail) = match state {
        ToolState::Running => ("◌", theme.accent(), theme.text(), None),
        ToolState::Done => ("✓", theme.dim(), theme.dim(), None),
        ToolState::Blocked(reason) => (
            "⊘",
            theme.dim(),
            theme.dim(),
            Some((
                format!("refused before it ran: {}", reason.replace('`', "")),
                theme.dim(),
            )),
        ),
        ToolState::Failed(message) => (
            "✕",
            theme.bad(),
            theme.text(),
            Some((
                format::first_line(message).to_owned(),
                theme.frame(theme.red()),
            )),
        ),
    };
    let has_output = view.verbose && !output.trim().is_empty();
    let open = has_output && view.expanded.contains(&(index, Block::Output));
    let suffix = if has_output {
        let lines = output.lines().count();
        let noun = if lines == 1 { "line" } else { "lines" };
        format!("  {} {lines} {noun}", if open { "▾" } else { "▸" })
    } else {
        String::new()
    };
    let room = width.saturating_sub(2 + suffix.chars().count()).max(8);
    if has_output {
        layout.toggles.push(Toggle {
            line: layout.lines.len(),
            entry: index,
            block: Block::Output,
        });
    }
    push(
        layout,
        view,
        Line::from(vec![
            Span::styled(format!("{mark} "), mark_style),
            Span::styled(
                format::shorten(&format::tool_action(name, arguments), room),
                action_style,
            ),
            Span::styled(suffix, theme.dim()),
        ]),
    );
    if let Some((text, style)) = detail {
        let text = format::shorten(&text, 300);
        for row in wrap(&text, width.saturating_sub(2)).into_iter().take(3) {
            push(
                layout,
                view,
                Line::from(vec![Span::raw("  "), Span::styled(row, style)]),
            );
        }
    }
    if open {
        for row in output.split('\n') {
            for piece in wrap(row, width.saturating_sub(4)) {
                push(
                    layout,
                    view,
                    Line::from(vec![
                        Span::raw("  "),
                        Span::styled("│ ", theme.border()),
                        Span::styled(piece, theme.text()),
                    ]),
                );
            }
        }
    }
}

/// Lines of a change shown under a question that is still open.
const PREVIEW_CARD_LINES: usize = 30;

/// A question Typic asked. While it is open it shows what would change; once answered it
/// shrinks to one line, so the conversation keeps only the outcome.
fn decision(
    layout: &mut Layout,
    view: &View<'_>,
    what: &str,
    answer: Option<bool>,
    preview: Option<&str>,
) {
    let theme = view.theme;
    let width = body_width(view);
    let (mark, mark_style, text_style, tail) = match answer {
        None => ("◆", theme.signal(), theme.text(), "  waiting for you"),
        Some(true) => ("✓", theme.dim(), theme.dim(), "  allowed"),
        Some(false) => ("✕", theme.bad(), theme.dim(), "  denied"),
    };
    let tail_style = match answer {
        None => theme.signal(),
        Some(true) => theme.dim(),
        Some(false) => theme.frame(theme.red()),
    };
    if answer.is_none() {
        // A command or a diff must be readable before it is approved. Show it wrapped rather
        // than shortening the most security-relevant text on screen.
        let rows: Vec<String> = wrap(what, width.saturating_sub(2));
        for (index, row) in rows.iter().take(40).enumerate() {
            let mut spans = Vec::new();
            if index == 0 {
                spans.push(Span::styled(format!("{mark} "), mark_style));
            } else {
                spans.push(Span::raw("  "));
            }
            spans.push(Span::styled(row.clone(), text_style));
            if index == 0 {
                spans.push(Span::styled(tail, tail_style));
            }
            push(layout, view, Line::from(spans));
        }
        if rows.len() > 40 {
            push(
                layout,
                view,
                Line::from(Span::styled(
                    format!("  … {} more lines", rows.len() - 40),
                    theme.dim(),
                )),
            );
        }
    } else {
        let room = width.saturating_sub(2 + tail.chars().count()).max(8);
        push(
            layout,
            view,
            Line::from(vec![
                Span::styled(format!("{mark} "), mark_style),
                Span::styled(format::shorten(what, room), text_style),
                Span::styled(tail, tail_style),
            ]),
        );
    }
    if answer.is_none()
        && let Some(preview) = preview
    {
        for row in preview.lines().take(PREVIEW_CARD_LINES) {
            let style = match row.chars().next() {
                Some('+') => theme.good(),
                Some('-') => theme.frame(theme.red()),
                _ => theme.dim(),
            };
            push(
                layout,
                view,
                Line::from(vec![
                    Span::raw("  "),
                    Span::styled("│ ", theme.border()),
                    Span::styled(format::shorten(row, width.saturating_sub(4)), style),
                ]),
            );
        }
    }
}

/// Something Typic says about the chat itself, such as a changed setting.
fn notice(layout: &mut Layout, view: &View<'_>, text: &str) {
    let theme = view.theme;
    for (index, row) in wrap(text, body_width(view).saturating_sub(2))
        .into_iter()
        .enumerate()
    {
        let mark = if index == 0 { "· " } else { "  " };
        push(
            layout,
            view,
            Line::from(vec![
                Span::styled(mark, theme.dim()),
                Span::styled(row, theme.dim()),
            ]),
        );
    }
}

fn error(layout: &mut Layout, view: &View<'_>, text: &str) {
    let theme = view.theme;
    for (index, row) in wrap(text, body_width(view).saturating_sub(2))
        .into_iter()
        .enumerate()
    {
        let mark = if index == 0 {
            Span::styled("✕ ", theme.bad())
        } else {
            Span::raw("  ")
        };
        push(
            layout,
            view,
            Line::from(vec![mark, Span::styled(row, theme.text())]),
        );
    }
}

/// A line that opens or folds a block, registered as clickable. Returns whether it is open.
fn fold(
    layout: &mut Layout,
    view: &View<'_>,
    entry: usize,
    block: Block,
    label: Vec<Span<'static>>,
) -> bool {
    let open = view.expanded.contains(&(entry, block));
    layout.toggles.push(Toggle {
        line: layout.lines.len(),
        entry,
        block,
    });
    let mark = if open { "▾ " } else { "▸ " };
    let mut spans = vec![Span::styled(mark, view.theme.dim())];
    spans.extend(label);
    push(layout, view, Line::from(spans));
    open
}

/// Greedy word wrap on character counts. Words longer than a line are split.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut out = Vec::new();
    for line in text.split('\n') {
        if line.is_empty() {
            out.push(String::new());
            continue;
        }
        let first_row = out.len();
        let mut current = String::new();
        let mut count = 0usize;
        for word in line.split(' ') {
            let length = word.chars().count();
            if length > width {
                if count > 0 {
                    out.push(std::mem::take(&mut current));
                    count = 0;
                }
                let chars: Vec<char> = word.chars().collect();
                for chunk in chars.chunks(width) {
                    out.push(chunk.iter().collect());
                }
                continue;
            }
            let needed = if count == 0 {
                length
            } else {
                count + 1 + length
            };
            if needed > width {
                out.push(std::mem::take(&mut current));
                current.push_str(word);
                count = length;
            } else {
                if count > 0 {
                    current.push(' ');
                }
                current.push_str(word);
                count = needed;
            }
        }
        // A long word may already have produced its rows, leaving nothing pending.
        if !current.is_empty() || out.len() == first_row {
            out.push(current);
        }
    }
    out
}

/// Seconds, to two places: `2.31s`.
fn seconds(ms: u64) -> String {
    format!("{:.2}s", ms as f64 / 1000.0)
}

/// Milliseconds below a second, seconds above: `420ms`, `1.25s`.
fn latency(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        seconds(ms)
    }
}

/// A count as people read it: `999`, `2.1k`, `128k`, `1.5M`.
pub fn count(n: u64) -> String {
    fn short(value: f64, unit: &str) -> String {
        // Three figures are enough: 131k, not 131.1k.
        let rounded = if value >= 100.0 {
            format!("{value:.0}")
        } else {
            format!("{value:.1}")
        };
        let trimmed = rounded.strip_suffix(".0").unwrap_or(&rounded);
        format!("{trimmed}{unit}")
    }
    if n >= 1_000_000 {
        short(n as f64 / 1_000_000.0, "M")
    } else if n >= 1_000 {
        short(n as f64 / 1_000.0, "k")
    } else {
        n.to_string()
    }
}

/// Time spent writing the reply, after the first word arrived.
fn generation_ms(stats: &ModelStats) -> u64 {
    stats.total_ms.saturating_sub(stats.ttft_ms.unwrap_or(0))
}

/// Output tokens per second while the reply was being written. `None` when there is nothing to
/// measure.
pub fn tokens_per_second(stats: &ModelStats) -> Option<f64> {
    let ms = generation_ms(stats);
    if stats.output_tokens == 0 || ms == 0 {
        None
    } else {
        Some(stats.output_tokens as f64 * 1000.0 / ms as f64)
    }
}

/// How full the context window was for this reply, as a percentage.
fn context_share(stats: &ModelStats, window: Option<u64>) -> Option<f64> {
    let window = window.filter(|w| *w > 0)?;
    Some(stats.input_tokens as f64 * 100.0 / window as f64)
}

/// The footer's parts, in reading order. Estimated counts are marked with `~`.
fn footer_parts(stats: &ModelStats, window: Option<u64>) -> Vec<String> {
    let mut parts = vec![seconds(stats.total_ms)];
    if let Some(ttft) = stats.ttft_ms {
        parts.push(format!("ttft {}", latency(ttft)));
    }
    if let Some(speed) = tokens_per_second(stats) {
        parts.push(format!("{speed:.0} tok/s"));
    }
    let mark = if stats.estimated { "~" } else { "" };
    parts.push(format!("{mark}{} out", stats.output_tokens));
    if let Some(share) = context_share(stats, window) {
        parts.push(format!("ctx {share:.0}%"));
    }
    parts
}

/// The footer on screen: time, speed and output, in grey. The header already shows how full
/// the context is.
fn footer_spans(stats: &ModelStats, theme: &Theme) -> Vec<Span<'static>> {
    let mut parts = vec![seconds(stats.total_ms)];
    if let Some(speed) = tokens_per_second(stats) {
        parts.push(format!("{speed:.0} tok/s"));
    }
    let mark = if stats.estimated { "~" } else { "" };
    parts.push(format!("{mark}{} out", stats.output_tokens));
    vec![Span::styled(parts.join("   "), theme.dim())]
}

/// The footer as plain text, for a copied or exported reply.
pub fn stats_summary(stats: &ModelStats, window: Option<u64>) -> String {
    footer_parts(stats, window).join(" | ")
}

/// The rows of the stats block that opens under a reply's footer.
fn stats_details(stats: &ModelStats, window: Option<u64>) -> Vec<String> {
    let mut rows = vec![format!("total {}", seconds(stats.total_ms))];
    if let Some(ttft) = stats.ttft_ms {
        rows.push(format!("ttft {}", latency(ttft)));
    }
    if let Some(speed) = tokens_per_second(stats) {
        rows.push(format!("{speed:.1} tok/s while generating"));
    }
    let mark = if stats.estimated { "~" } else { "" };
    rows.push(format!("{mark}{} tokens out", stats.output_tokens));
    rows.push(format!("{} tokens sent", stats.input_tokens));
    if let (Some(share), Some(window)) = (context_share(stats, window), window) {
        rows.push(format!(
            "{} of {} in the window ({share:.1}%)",
            count(stats.input_tokens),
            count(window)
        ));
    }
    if stats.estimated {
        rows.push("counts are estimates: the provider sent no usage figures".to_owned());
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text_of(layout: &Layout) -> Vec<String> {
        layout
            .lines
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    fn stats(total: u64, ttft: Option<u64>, input: u64, output: u64) -> ModelStats {
        ModelStats {
            ttft_ms: ttft,
            total_ms: total,
            input_tokens: input,
            output_tokens: output,
            estimated: true,
        }
    }

    fn view<'a>(
        theme: &'a Theme,
        expanded: &'a HashSet<(usize, Block)>,
        cache: &'a Cache,
        verbose: bool,
    ) -> View<'a> {
        View {
            width: 60,
            theme,
            verbose,
            expanded,
            context_window: Some(1000),
            cache,
        }
    }

    #[test]
    fn wraps_on_words_and_splits_long_words() {
        assert_eq!(
            wrap("the quick brown fox", 10),
            vec!["the quick", "brown fox"]
        );
        assert_eq!(wrap("abcdefghijklmnop", 8), vec!["abcdefgh", "ijklmnop"]);
        assert_eq!(wrap("a\n\nb", 10), vec!["a", "", "b"]);
    }

    #[test]
    fn replies_render_their_markdown_inside_the_indent() {
        let theme = Theme::mono();
        let cache = Cache::default();
        let expanded = HashSet::new();
        let layout = render(
            &[Entry::Assistant {
                text: "Here:\n```rust\nlet x = 1;\n```\n- one".into(),
                reasoning: String::new(),
                finished: true,
                stats: None,
            }],
            &view(&theme, &expanded, &cache, false),
        );
        let text = text_of(&layout);
        assert!(text.iter().any(|l| l.contains("let x = 1;")), "{text:?}");
        assert!(text.iter().any(|l| l.contains("• one")), "{text:?}");
        assert!(!text.iter().any(|l| l.contains("```")));
    }

    #[test]
    fn reasoning_and_output_fold_until_opened_in_verbose_mode() {
        let theme = Theme::mono();
        let cache = Cache::default();
        let entries = [
            Entry::Assistant {
                text: "answer".into(),
                reasoning: "step one".into(),
                finished: true,
                stats: None,
            },
            Entry::Tool {
                id: "1".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
                state: ToolState::Done,
                output: "alpha\nbeta".into(),
            },
        ];
        let closed = HashSet::new();
        let quiet = render(&entries, &view(&theme, &closed, &cache, false));
        assert!(
            !text_of(&quiet)
                .iter()
                .any(|l| l.contains("step one") || l.contains("alpha"))
        );

        let folded = render(&entries, &view(&theme, &closed, &cache, true));
        assert!(
            folded
                .toggles
                .iter()
                .any(|t| t.block == Block::Reasoning && t.entry == 0)
        );
        assert!(
            folded
                .toggles
                .iter()
                .any(|t| t.block == Block::Output && t.entry == 1)
        );
        assert!(!text_of(&folded).iter().any(|l| l.contains("step one")));

        let mut opened = HashSet::new();
        opened.insert((0, Block::Reasoning));
        opened.insert((1, Block::Output));
        let open = text_of(&render(&entries, &view(&theme, &opened, &cache, true)));
        assert!(open.iter().any(|l| l.contains("step one")));
        assert!(open.iter().any(|l| l.contains("alpha")));
        assert!(open.iter().any(|l| l.contains("▾")));
    }

    #[test]
    fn tool_cards_show_their_state_and_refusals_apart_from_failures() {
        let theme = Theme::mono();
        let cache = Cache::default();
        let expanded = HashSet::new();
        let entries = [
            Entry::Tool {
                id: "a".into(),
                name: "exec".into(),
                arguments: r#"{"command":"sudo id"}"#.into(),
                state: ToolState::Blocked("sudo is never allowed".into()),
                output: String::new(),
            },
            Entry::Tool {
                id: "b".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
                state: ToolState::Failed("no such file".into()),
                output: String::new(),
            },
        ];
        let text = text_of(&render(&entries, &view(&theme, &expanded, &cache, false)));
        assert!(text.iter().any(|l| l.contains("⊘ run sudo id")), "{text:?}");
        assert!(
            text.iter()
                .any(|l| l.contains("refused before it ran: sudo is never allowed"))
        );
        assert!(text.iter().any(|l| l.contains("✕ read")), "{text:?}");
        assert!(text.iter().any(|l| l.contains("no such file")), "{text:?}");
    }

    #[test]
    fn steps_of_a_turn_sit_on_consecutive_lines_under_the_request() {
        let theme = Theme::mono();
        let cache = Cache::default();
        let expanded = HashSet::new();
        let entries = [
            Entry::User {
                text: "tidy the notes".into(),
                queued: false,
            },
            Entry::Tool {
                id: "a".into(),
                name: "read_file".into(),
                arguments: r#"{"path":"notes.txt"}"#.into(),
                state: ToolState::Done,
                output: String::new(),
            },
            Entry::Tool {
                id: "b".into(),
                name: "write_file".into(),
                arguments: r#"{"path":"notes.txt"}"#.into(),
                state: ToolState::Done,
                output: String::new(),
            },
        ];
        let text = text_of(&render(&entries, &view(&theme, &expanded, &cache, false)));
        assert_eq!(text[0].trim(), "› tidy the notes");
        assert_eq!(text[1], "");
        assert_eq!(text[2].trim(), "✓ read notes.txt");
        assert_eq!(text[3].trim(), "✓ write notes.txt");
    }

    #[test]
    fn a_wide_terminal_gets_a_centred_column_and_a_narrow_one_the_whole_width() {
        assert_eq!(column(80), (2, 76));
        assert_eq!(column(200), (50, MAX_COLUMN));
        assert_eq!(column(20), (2, 16));
    }

    #[test]
    fn a_turn_with_several_model_calls_has_one_footer_with_their_sum() {
        let theme = Theme::mono();
        let cache = Cache::default();
        let expanded = HashSet::new();
        let reply = |text: &str, total: u64| Entry::Assistant {
            text: text.into(),
            reasoning: String::new(),
            finished: true,
            stats: Some(stats(total, Some(100), 500, 10)),
        };
        let entries = [
            Entry::User {
                text: "go".into(),
                queued: false,
            },
            reply("", 1000),
            Entry::Tool {
                id: "a".into(),
                name: "list_dir".into(),
                arguments: "{}".into(),
                state: ToolState::Done,
                output: String::new(),
            },
            reply("Done.", 1500),
        ];
        let text = text_of(&render(&entries, &view(&theme, &expanded, &cache, false)));
        let footers: Vec<&String> = text.iter().filter(|l| l.contains(" out")).collect();
        assert_eq!(footers.len(), 1, "{text:?}");
        assert!(footers[0].contains("2.50s"), "{text:?}");
        assert!(footers[0].contains("~20 out"), "{text:?}");
    }

    #[test]
    fn footer_reports_speed_latency_and_context() {
        let s = stats(2310, Some(420), 2100, 134);
        let summary = stats_summary(&s, Some(128_000));
        assert!(summary.starts_with("2.31s | ttft 420ms"), "{summary}");
        assert!(summary.contains("tok/s"), "{summary}");
        assert!(
            summary.contains("~134 out"),
            "estimated counts are marked: {summary}"
        );
        assert!(summary.contains("ctx 2%"), "{summary}");

        let details = stats_details(&s, Some(128_000));
        assert!(details.iter().any(|r| r.starts_with("ttft")));
        assert!(details.iter().any(|r| r.contains("tok/s while generating")));
        assert!(
            details.iter().any(|r| r.contains("window (1.6%)")),
            "{details:?}"
        );
    }

    #[test]
    fn history_restores_a_refused_call_as_blocked() {
        let theme = Theme::mono();
        let cache = Cache::default();
        let expanded = HashSet::new();
        let layout = render(
            &[Entry::Tool {
                id: "c".into(),
                name: "exec".into(),
                arguments: "{}".into(),
                state: ToolState::Blocked("nope".into()),
                output: "blocked: nope".into(),
            }],
            &view(&theme, &expanded, &cache, true),
        );
        assert!(
            text_of(&layout)
                .iter()
                .any(|l| l.contains("refused before it ran: nope"))
        );
    }

    #[test]
    fn the_fingerprint_changes_when_the_layout_would_and_not_otherwise() {
        let theme = Theme::mono();
        let cache = Cache::default();
        let expanded = HashSet::new();
        let view = View {
            width: 60,
            theme: &theme,
            verbose: false,
            expanded: &expanded,
            context_window: None,
            cache: &cache,
        };
        let mut entries = vec![Entry::Tool {
            id: "a".into(),
            name: "read_file".into(),
            arguments: "{}".into(),
            state: ToolState::Running,
            output: String::new(),
        }];
        let before = fingerprint(&entries, &view);
        assert_eq!(
            before,
            fingerprint(&entries, &view),
            "the same entries give the same key"
        );
        if let Entry::Tool { state, .. } = &mut entries[0] {
            *state = ToolState::Done;
        }
        assert_ne!(
            before,
            fingerprint(&entries, &view),
            "a finished tool is laid out differently"
        );
        let verbose = View {
            verbose: true,
            ..view
        };
        assert_ne!(
            fingerprint(&entries, &view),
            fingerprint(&entries, &verbose),
            "verbose mode changes the layout"
        );
    }
}
