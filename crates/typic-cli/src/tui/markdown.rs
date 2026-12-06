//! Markdown rendering for the transcript.
//!
//! The parser is `pulldown-cmark` with every extension it offers switched on: CommonMark, the
//! GitHub additions (tables, strikethrough, task lists, alerts), footnotes, definition lists,
//! superscript and subscript, math, wiki links, smart punctuation, and front matter. The
//! output is styled text wrapped to the width it is given. Nothing is dropped: raw HTML is
//! shown as written, and unknown constructs fall back to their text.

use pulldown_cmark::{
    Alignment, BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd,
};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

use super::highlight;
use super::theme::Theme;

/// Every extension the parser knows about, except the ones that only change HTML output.
pub fn options() -> Options {
    Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_SMART_PUNCTUATION
        | Options::ENABLE_HEADING_ATTRIBUTES
        | Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
        | Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS
        | Options::ENABLE_MATH
        | Options::ENABLE_GFM
        | Options::ENABLE_DEFINITION_LIST
        | Options::ENABLE_SUPERSCRIPT
        | Options::ENABLE_SUBSCRIPT
        | Options::ENABLE_WIKILINKS
}

/// Renders `source` as lines no wider than `width`.
pub fn render(source: &str, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    let mut renderer = Renderer::new(width.max(12), *theme);
    for event in Parser::new_ext(source, options()) {
        renderer.event(event);
    }
    renderer.finish()
}

#[derive(Debug, Clone)]
struct Run {
    text: String,
    style: Style,
}

#[derive(Debug)]
enum Container {
    Quote,
    List {
        ordered: Option<u64>,
        next: u64,
        depth: usize,
    },
    /// A list item, a footnote, or a definition. `width` is the indentation it adds.
    Item {
        width: usize,
    },
}

#[derive(Debug, Default)]
struct CodeBuf {
    language: String,
    text: String,
}

#[derive(Debug, Default)]
struct TableBuf {
    alignments: Vec<Alignment>,
    header: Vec<Vec<Run>>,
    rows: Vec<Vec<Vec<Run>>>,
    current_row: Vec<Vec<Run>>,
    in_head: bool,
}

struct Renderer {
    width: usize,
    theme: Theme,
    lines: Vec<Line<'static>>,
    inline: Vec<Run>,
    styles: Vec<Style>,
    containers: Vec<Container>,
    /// A bullet or number waiting to be placed on the first line of the next paragraph.
    marker: Option<String>,
    heading: Option<HeadingLevel>,
    code: Option<CodeBuf>,
    /// Destinations of open links and images, with whether each is an image.
    links: Vec<(String, bool)>,
    table: Option<TableBuf>,
    in_metadata: bool,
}

impl Renderer {
    fn new(width: usize, theme: Theme) -> Self {
        Self {
            width,
            theme,
            lines: Vec::new(),
            inline: Vec::new(),
            styles: Vec::new(),
            containers: Vec::new(),
            marker: None,
            heading: None,
            code: None,
            links: Vec::new(),
            table: None,
            in_metadata: false,
        }
    }

    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }

    fn push_style(&mut self, extra: Style) {
        let combined = self.style().patch(extra);
        self.styles.push(combined);
    }

    fn pop_style(&mut self) {
        self.styles.pop();
    }

    fn push_run(&mut self, text: impl Into<String>, style: Style) {
        self.inline.push(Run {
            text: text.into(),
            style,
        });
    }

    fn event(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(end) => self.end(end),
            Event::Text(text) => self.text(&text),
            Event::Code(code) => {
                let style = self.theme.code();
                self.push_run(code.to_string(), style);
            }
            Event::InlineMath(math) => {
                let style = self.theme.code();
                self.push_run(format!("${math}$"), style);
            }
            Event::DisplayMath(math) => self.code_block("math", &math),
            Event::Html(html) | Event::InlineHtml(html) => {
                let style = self.theme.dim();
                self.push_run(html.to_string(), style);
            }
            Event::FootnoteReference(label) => {
                let style = self.theme.dim();
                self.push_run(format!("[^{label}]"), style);
            }
            Event::SoftBreak => {
                let style = self.style();
                self.push_run(" ", style);
            }
            Event::HardBreak => {
                let style = self.style();
                self.push_run("\n", style);
            }
            Event::Rule => self.rule(),
            Event::TaskListMarker(checked) => self.task_marker(checked),
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        // A block starting while text is pending ends that text: in a tight list the parent
        // item's words are not followed by a paragraph end before a nested list begins.
        if matches!(
            tag,
            Tag::Item
                | Tag::List(_)
                | Tag::BlockQuote(_)
                | Tag::CodeBlock(_)
                | Tag::Heading { .. }
                | Tag::Table(_)
                | Tag::FootnoteDefinition(_)
                | Tag::DefinitionList
                | Tag::HtmlBlock
        ) {
            self.flush_inline();
        }
        match tag {
            Tag::Paragraph => {}
            Tag::Heading { level, .. } => {
                self.heading = Some(level);
                // Weight carries the hierarchy; teal is kept for what you wrote.
                let style = match level {
                    HeadingLevel::H1 => self.theme.strong().add_modifier(Modifier::UNDERLINED),
                    HeadingLevel::H2 | HeadingLevel::H3 => self.theme.strong(),
                    _ => self.theme.soft().add_modifier(Modifier::ITALIC),
                };
                self.push_style(style);
            }
            Tag::BlockQuote(kind) => {
                self.containers.push(Container::Quote);
                if let Some(kind) = kind {
                    self.alert(kind);
                }
            }
            Tag::CodeBlock(kind) => {
                let language = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(32)
                        .collect(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some(CodeBuf {
                    language,
                    text: String::new(),
                });
            }
            Tag::HtmlBlock => {}
            Tag::List(start) => {
                let depth = self
                    .containers
                    .iter()
                    .filter(|c| matches!(c, Container::List { .. }))
                    .count();
                self.containers.push(Container::List {
                    ordered: start,
                    next: start.unwrap_or(1),
                    depth,
                });
            }
            Tag::Item => {
                let marker = match self.containers.iter_mut().rev().find_map(|c| match c {
                    Container::List {
                        ordered,
                        next,
                        depth,
                    } => Some((ordered, next, *depth)),
                    _ => None,
                }) {
                    Some((Some(_), next, _)) => {
                        let text = format!("{next}. ");
                        *next += 1;
                        text
                    }
                    Some((None, _, depth)) => ["• ", "◦ ", "▪ "][depth % 3].to_owned(),
                    None => "• ".to_owned(),
                };
                let width = marker.chars().count();
                self.marker = Some(marker);
                self.containers.push(Container::Item { width });
            }
            Tag::FootnoteDefinition(label) => {
                let marker = format!("[^{label}]: ");
                let width = marker.chars().count();
                self.marker = Some(marker);
                self.containers.push(Container::Item { width });
            }
            Tag::DefinitionList => {}
            Tag::DefinitionListTitle => {
                self.push_style(Style::default().add_modifier(Modifier::BOLD))
            }
            Tag::DefinitionListDefinition => self.containers.push(Container::Item { width: 2 }),
            Tag::Table(alignments) => {
                self.table = Some(TableBuf {
                    alignments,
                    ..Default::default()
                });
            }
            Tag::TableHead => {
                if let Some(table) = &mut self.table {
                    table.in_head = true;
                    table.current_row = Vec::new();
                }
            }
            Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.current_row = Vec::new();
                }
            }
            Tag::TableCell => self.inline.clear(),
            Tag::Emphasis => self.push_style(Style::default().add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.push_style(Style::default().add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => {
                self.push_style(Style::default().add_modifier(Modifier::CROSSED_OUT))
            }
            Tag::Superscript => {
                self.push_run("^", self.theme.dim());
                self.push_style(Style::default().add_modifier(Modifier::ITALIC));
            }
            Tag::Subscript => {
                self.push_run("_", self.theme.dim());
                self.push_style(Style::default().add_modifier(Modifier::ITALIC));
            }
            Tag::Link { dest_url, .. } => {
                self.links.push((dest_url.to_string(), false));
                self.push_style(self.theme.text().add_modifier(Modifier::UNDERLINED));
            }
            Tag::Image { dest_url, .. } => {
                self.links.push((dest_url.to_string(), true));
                self.push_run("[image: ", self.theme.dim());
            }
            Tag::MetadataBlock(_) => self.in_metadata = true,
        }
    }

    fn end(&mut self, end: TagEnd) {
        match end {
            TagEnd::Paragraph => {
                self.flush_inline();
                if !self.in_item() {
                    self.gap();
                }
            }
            TagEnd::Heading(_) => {
                self.flush_inline();
                self.pop_style();
                self.heading = None;
                self.gap();
            }
            TagEnd::BlockQuote(_) => {
                self.flush_inline();
                self.pop_container(|c| matches!(c, Container::Quote));
                self.gap();
            }
            TagEnd::CodeBlock => {
                if let Some(code) = self.code.take() {
                    self.code_block(&code.language, &code.text);
                }
            }
            TagEnd::HtmlBlock => {
                self.flush_inline();
            }
            TagEnd::List(_) => {
                self.flush_inline();
                self.pop_container(|c| matches!(c, Container::List { .. }));
                if !self.in_list() {
                    self.gap();
                }
            }
            TagEnd::Item | TagEnd::FootnoteDefinition | TagEnd::DefinitionListDefinition => {
                self.flush_inline();
                if let Some(marker) = self.marker.take() {
                    // An item with no text still shows its marker.
                    let line = self.prefixed_line(&marker, Vec::new());
                    self.lines.push(line);
                }
                self.pop_container(|c| matches!(c, Container::Item { .. }));
            }
            TagEnd::DefinitionListTitle => {
                self.flush_inline();
                self.pop_style();
            }
            TagEnd::DefinitionList => self.gap(),
            TagEnd::Table => {
                if let Some(table) = self.table.take() {
                    self.render_table(table);
                }
                self.gap();
            }
            TagEnd::TableHead => {
                if let Some(table) = &mut self.table {
                    table.header = std::mem::take(&mut table.current_row);
                    table.in_head = false;
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.current_row);
                    table.rows.push(row);
                }
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inline);
                if let Some(table) = &mut self.table {
                    table.current_row.push(cell);
                }
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => self.pop_style(),
            TagEnd::Superscript | TagEnd::Subscript => self.pop_style(),
            TagEnd::Link => {
                self.pop_style();
                if let Some((url, _)) = self.links.pop() {
                    if !url.is_empty() {
                        let style = self.theme.dim();
                        self.push_run(format!(" ({url})"), style);
                    }
                }
            }
            TagEnd::Image => {
                if let Some((url, _)) = self.links.pop() {
                    let style = self.theme.dim();
                    self.push_run(format!("] ({url})"), style);
                }
            }
            TagEnd::MetadataBlock(_) => self.in_metadata = false,
        }
    }

    fn text(&mut self, text: &str) {
        if let Some(code) = &mut self.code {
            code.text.push_str(text);
            return;
        }
        if self.in_metadata {
            let style = self.theme.dim();
            self.push_run(text, style);
            return;
        }
        let style = self.style();
        self.push_run(text, style);
    }

    fn task_marker(&mut self, checked: bool) {
        let marker = if checked { "✔ " } else { "☐ " };
        self.marker = Some(marker.to_owned());
        // The item was given a bullet's width; a checkbox is wider, so the indentation follows.
        if let Some(Container::Item { width }) = self
            .containers
            .iter_mut()
            .rev()
            .find(|c| matches!(c, Container::Item { .. }))
        {
            *width = marker.chars().count();
        }
    }

    fn in_item(&self) -> bool {
        self.containers
            .iter()
            .any(|c| matches!(c, Container::Item { .. }))
    }

    fn in_list(&self) -> bool {
        self.containers
            .iter()
            .any(|c| matches!(c, Container::List { .. }))
    }

    fn pop_container(&mut self, matches: impl Fn(&Container) -> bool) {
        if let Some(index) = self.containers.iter().rposition(matches) {
            self.containers.remove(index);
        }
    }

    /// The quote bars and the indentation the current containers add.
    fn prefixes(&self) -> (Vec<Span<'static>>, usize) {
        let mut bars = Vec::new();
        let mut indent = 0;
        for container in &self.containers {
            match container {
                Container::Quote => bars.push(Span::styled("▎ ", self.theme.dim())),
                Container::Item { width } => indent += width,
                Container::List { .. } => {}
            }
        }
        (bars, indent)
    }

    /// Wraps the pending inline text into lines, with the first line carrying any marker.
    fn flush_inline(&mut self) {
        if self.inline.is_empty() {
            return;
        }
        let (bars, indent) = self.prefixes();
        let runs = std::mem::take(&mut self.inline);
        let (first, rest) = match self.marker.take() {
            Some(marker) => {
                let marker_width = marker.chars().count();
                let mut first = bars.clone();
                first.push(Span::raw(" ".repeat(indent.saturating_sub(marker_width))));
                first.push(Span::styled(marker, self.theme.dim()));
                let mut rest = bars;
                rest.push(Span::raw(" ".repeat(indent)));
                (first, rest)
            }
            None => {
                let mut first = bars.clone();
                first.push(Span::raw(" ".repeat(indent)));
                let mut rest = bars;
                rest.push(Span::raw(" ".repeat(indent)));
                (first, rest)
            }
        };
        let wrapped = wrap(&runs, self.width, first, rest);
        self.lines.extend(wrapped);
    }

    fn prefixed_line(&self, text: &str, mut spans: Vec<Span<'static>>) -> Line<'static> {
        let (bars, indent) = self.prefixes();
        let mut line = bars;
        line.push(Span::raw(" ".repeat(indent)));
        line.push(Span::styled(text.to_owned(), self.theme.dim()));
        line.append(&mut spans);
        Line::from(line)
    }

    /// A blank line between blocks, unless one is already there.
    fn gap(&mut self) {
        let blank = self
            .lines
            .last()
            .is_none_or(|l| l.spans.iter().all(|s| s.content.trim().is_empty()));
        if !self.lines.is_empty() && !blank {
            self.lines.push(Line::default());
        }
    }

    fn rule(&mut self) {
        self.flush_inline();
        self.gap();
        let line = Line::from(Span::styled("─".repeat(self.width), self.theme.dim()));
        self.lines.push(line);
        self.gap();
    }

    /// A fenced code block, drawn as a box with its language in the top edge.
    /// A fenced code block: a square card on the surface colour, with its language in the top
    /// edge and its tokens coloured.
    fn code_block(&mut self, language: &str, text: &str) {
        self.flush_inline();
        let (bars, indent) = self.prefixes();
        let width = self.width.saturating_sub(indent).max(8);
        let inner = width.saturating_sub(2).max(4);
        let rule = self.theme.border();
        // No background, which would clash with the terminal's: a rule down the left marks the
        // block, and the language sits above it in grey.
        if !language.is_empty() {
            let mut top = bars.clone();
            top.push(Span::raw(" ".repeat(indent)));
            top.push(Span::styled(language.to_owned(), self.theme.dim()));
            self.lines.push(Line::from(top));
        }
        let body = text.strip_suffix('\n').unwrap_or(text);
        let mut rows: Vec<String> = Vec::new();
        for line in body.split('\n') {
            rows.extend(hard_wrap(line, inner));
        }
        if rows.is_empty() {
            rows.push(String::new());
        }
        for row in rows {
            let mut spans = bars.clone();
            spans.push(Span::raw(" ".repeat(indent)));
            spans.push(Span::styled("│ ", rule));
            spans.extend(highlight::highlight(&row, language, &self.theme));
            self.lines.push(Line::from(spans));
        }
        self.gap();
    }

    /// A GitHub alert: a labelled first line for a blockquote such as `> [!NOTE]`.
    fn alert(&mut self, kind: BlockQuoteKind) {
        let (name, style) = match kind {
            BlockQuoteKind::Note => ("note", self.theme.strong()),
            BlockQuoteKind::Tip => ("tip", self.theme.good()),
            BlockQuoteKind::Important => ("important", self.theme.strong()),
            BlockQuoteKind::Warning => ("warning", self.theme.warn()),
            BlockQuoteKind::Caution => ("caution", self.theme.bad()),
        };
        let (bars, indent) = self.prefixes();
        let mut spans = bars;
        spans.push(Span::raw(" ".repeat(indent)));
        spans.push(Span::styled(format!("◆ {name}"), style));
        self.lines.push(Line::from(spans));
    }

    fn render_table(&mut self, table: TableBuf) {
        const MAX_TABLE_COLUMNS: usize = 16;
        const MAX_TABLE_ROWS: usize = 200;
        let has_header = !table.header.is_empty();
        let mut rows: Vec<Vec<Vec<Run>>> = Vec::new();
        if !table.header.is_empty() {
            let header = table
                .header
                .into_iter()
                .map(|cell| {
                    cell.into_iter()
                        .map(|r| Run {
                            style: r.style.add_modifier(Modifier::BOLD),
                            ..r
                        })
                        .collect()
                })
                .collect();
            rows.push(header);
        }
        rows.extend(table.rows);
        rows.truncate(MAX_TABLE_ROWS);
        let columns = rows
            .iter()
            .map(Vec::len)
            .max()
            .unwrap_or(0)
            .min(MAX_TABLE_COLUMNS);
        if columns == 0 {
            return;
        }
        let (bars, indent) = self.prefixes();
        let mut widths: Vec<usize> = (0..columns)
            .map(|c| {
                rows.iter()
                    .filter_map(|row| row.get(c))
                    .map(|cell| cell.iter().map(|r| r.text.chars().count()).sum::<usize>())
                    .max()
                    .unwrap_or(0)
                    .max(3)
            })
            .collect();
        let available = self
            .width
            .saturating_sub(indent + 3 * columns.saturating_sub(1))
            .max(columns * 3);
        while widths.iter().sum::<usize>() > available {
            if let Some(widest) = widths.iter_mut().max_by_key(|w| **w) {
                if *widest <= 3 {
                    break;
                }
                *widest -= 1;
            }
        }

        let dim = self.theme.dim();
        for (row_index, row) in rows.iter().enumerate() {
            let cell_lines: Vec<Vec<Line<'static>>> = (0..columns)
                .map(|c| {
                    let runs: Vec<Run> = row.get(c).cloned().unwrap_or_default();
                    wrap(&runs, widths[c], Vec::new(), Vec::new())
                })
                .collect();
            let height = cell_lines.iter().map(Vec::len).max().unwrap_or(1).max(1);
            for line_index in 0..height {
                let mut spans = bars.clone();
                spans.push(Span::raw(" ".repeat(indent)));
                for (c, lines) in cell_lines.iter().enumerate() {
                    let content = lines.get(line_index).cloned().unwrap_or_default();
                    let used: usize = content
                        .spans
                        .iter()
                        .map(|s| s.content.chars().count())
                        .sum();
                    let spare = widths[c].saturating_sub(used);
                    let alignment = table.alignments.get(c).copied().unwrap_or(Alignment::None);
                    let (left_pad, right_pad) = match alignment {
                        Alignment::Right => (spare, 0),
                        Alignment::Center => (spare / 2, spare - spare / 2),
                        _ => (0, spare),
                    };
                    if c > 0 {
                        spans.push(Span::raw("   "));
                    }
                    spans.push(Span::raw(" ".repeat(left_pad)));
                    spans.extend(content.spans);
                    spans.push(Span::raw(" ".repeat(right_pad)));
                }
                self.lines.push(Line::from(spans));
            }
            if row_index == 0 && has_header {
                let text = widths
                    .iter()
                    .map(|w| "─".repeat(*w))
                    .collect::<Vec<_>>()
                    .join("   ");
                let mut spans = bars.clone();
                spans.push(Span::raw(" ".repeat(indent)));
                spans.push(Span::styled(text, dim));
                self.lines.push(Line::from(spans));
            }
        }
    }

    fn finish(mut self) -> Vec<Line<'static>> {
        self.flush_inline();
        while self
            .lines
            .last()
            .is_some_and(|l| l.spans.iter().all(|s| s.content.trim().is_empty()))
        {
            self.lines.pop();
        }
        self.lines
    }
}

/// Splits a line into pieces of at most `width` characters, keeping whitespace.
fn hard_wrap(line: &str, width: usize) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return vec![String::new()];
    }
    chars
        .chunks(width.max(1))
        .map(|chunk| chunk.iter().collect())
        .collect()
}

/// Word-wraps styled runs. Explicit newlines in the runs start new lines.
fn wrap(
    runs: &[Run],
    width: usize,
    first: Vec<Span<'static>>,
    rest: Vec<Span<'static>>,
) -> Vec<Line<'static>> {
    #[derive(Clone)]
    enum Token {
        Word(String, Style),
        Space(Style),
        Break,
    }
    let mut tokens = Vec::new();
    for run in runs {
        for (segment_index, segment) in run.text.split('\n').enumerate() {
            if segment_index > 0 {
                tokens.push(Token::Break);
            }
            let mut word = String::new();
            for c in segment.chars() {
                if c == ' ' || c == '\t' {
                    if !word.is_empty() {
                        tokens.push(Token::Word(std::mem::take(&mut word), run.style));
                    }
                    tokens.push(Token::Space(run.style));
                } else {
                    word.push(c);
                }
            }
            if !word.is_empty() {
                tokens.push(Token::Word(word, run.style));
            }
        }
    }

    let prefix_width = |spans: &[Span<'static>]| -> usize {
        spans.iter().map(|s| s.content.chars().count()).sum()
    };
    let width = width.max(4);
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut current: Vec<Span<'static>> = first.clone();
    let mut column = prefix_width(&first);
    let mut has_word = false;
    let mut pending_space: Option<Style> = None;

    for token in tokens {
        match token {
            Token::Break => {
                out.push(Line::from(std::mem::take(&mut current)));
                current = rest.clone();
                column = prefix_width(&rest);
                has_word = false;
                pending_space = None;
            }
            Token::Space(style) => {
                if has_word {
                    pending_space = Some(style);
                }
            }
            Token::Word(text, style) => {
                let length = text.chars().count();
                let space = usize::from(has_word && pending_space.is_some());
                if has_word && column + space + length > width {
                    out.push(Line::from(std::mem::take(&mut current)));
                    current = rest.clone();
                    column = prefix_width(&rest);
                    has_word = false;
                    pending_space = None;
                }
                let space = usize::from(has_word && pending_space.is_some());
                if has_word {
                    if let Some(style) = pending_space.take() {
                        current.push(Span::styled(" ", style));
                        column += space;
                    }
                }
                let room = width.saturating_sub(column).max(1);
                if length > room {
                    // A word wider than the line is split across lines.
                    let chars: Vec<char> = text.chars().collect();
                    let (head, tail) = chars.split_at(room.min(chars.len()));
                    current.push(Span::styled(head.iter().collect::<String>(), style));
                    let mut remaining: Vec<char> = tail.to_vec();
                    while !remaining.is_empty() {
                        out.push(Line::from(std::mem::take(&mut current)));
                        current = rest.clone();
                        let take = width
                            .saturating_sub(prefix_width(&rest))
                            .max(1)
                            .min(remaining.len());
                        let piece: String = remaining.drain(..take).collect();
                        current.push(Span::styled(piece, style));
                        column = prefix_width(&rest) + take;
                    }
                } else {
                    current.push(Span::styled(text, style));
                    column += length;
                }
                has_word = true;
            }
        }
    }
    if !current.is_empty() || out.is_empty() {
        out.push(Line::from(current));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain(lines: &[Line<'static>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect()
    }

    fn theme() -> Theme {
        Theme::mono()
    }

    #[test]
    fn paragraphs_wrap_to_the_width() {
        let lines = render("the quick brown fox jumps over the lazy dog", 16, &theme());
        let text = plain(&lines);
        assert!(text.iter().all(|l| l.chars().count() <= 16), "{text:?}");
        assert_eq!(text.join(" ").split_whitespace().count(), 9);
    }

    #[test]
    fn headings_bullets_and_numbers() {
        let lines = plain(&render(
            "# Title\n\n- one\n- two\n\n1. first\n2. second",
            40,
            &theme(),
        ));
        assert!(
            lines.iter().any(|l| l == "Title"),
            "H1 is set by weight, not a bar: {lines:?}"
        );
        assert!(lines.iter().any(|l| l.starts_with("• one")), "{lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("1. first")), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.starts_with("2. second")),
            "{lines:?}"
        );
    }

    #[test]
    fn nested_lists_indent_under_their_parent() {
        let lines = plain(&render("- outer\n  - inner\n    - deepest", 40, &theme()));
        assert!(lines.iter().any(|l| l.starts_with("• outer")), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.starts_with("  ◦ inner")),
            "{lines:?}"
        );
        assert!(
            lines.iter().any(|l| l.starts_with("    ▪ deepest")),
            "{lines:?}"
        );
    }

    #[test]
    fn task_lists_show_their_boxes() {
        let lines = plain(&render("- [x] done\n- [ ] todo", 40, &theme()));
        assert!(lines.iter().any(|l| l.starts_with("✔ done")), "{lines:?}");
        assert!(lines.iter().any(|l| l.starts_with("☐ todo")), "{lines:?}");
    }

    #[test]
    fn code_blocks_have_a_rule_and_their_language_above_them() {
        let lines = plain(&render("```rust\nlet x = 1;\n```", 40, &theme()));
        assert!(lines.iter().any(|l| l.trim() == "rust"), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.starts_with("│ let x = 1;")),
            "{lines:?}"
        );
        assert!(!lines.iter().any(|l| l.contains('┌')), "{lines:?}");
    }

    #[test]
    fn quotes_get_a_bar() {
        let lines = plain(&render("> quoted words", 40, &theme()));
        assert!(lines.iter().any(|l| l.starts_with("▎ quoted")), "{lines:?}");
    }

    #[test]
    fn tables_are_open_columns_with_an_underlined_header_that_fit_the_width() {
        let source =
            "| name | value |\n| :--- | ---: |\n| alpha | 1 |\n| a much longer name here | 22 |";
        let lines = plain(&render(source, 30, &theme()));
        assert!(lines.first().unwrap().starts_with("name"), "{lines:?}");
        assert!(
            lines[1].starts_with('─') && !lines.iter().any(|l| l.contains('│')),
            "header underline, no box: {lines:?}"
        );
        assert!(lines.iter().all(|l| l.chars().count() <= 30), "{lines:?}");
    }

    #[test]
    fn inline_formatting_keeps_its_text() {
        let lines = render(
            "**bold** *italic* ~~gone~~ `code` [site](https://example.com)",
            80,
            &theme(),
        );
        let text = plain(&lines).join("\n");
        for word in [
            "bold",
            "italic",
            "gone",
            "code",
            "site",
            "(https://example.com)",
        ] {
            assert!(text.contains(word), "{word} missing from {text}");
        }
        let styled = lines[0]
            .spans
            .iter()
            .any(|s| s.style.add_modifier.contains(Modifier::BOLD));
        assert!(styled, "bold text is bold");
    }

    #[test]
    fn footnotes_rules_and_escapes() {
        let lines = plain(&render(
            "a note[^1]\n\n---\n\n\\*not emphasis\\*\n\n[^1]: the footnote",
            40,
            &theme(),
        ));
        assert!(lines.iter().any(|l| l.contains("[^1]")), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("the footnote")),
            "{lines:?}"
        );
        assert!(lines.iter().any(|l| l.contains('─')), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("*not emphasis*")),
            "{lines:?}"
        );
    }

    #[test]
    fn unfinished_markdown_still_renders_while_streaming() {
        let lines = plain(&render("```python\nprint(1", 40, &theme()));
        assert!(lines.iter().any(|l| l.contains("print(1")), "{lines:?}");
    }
}
