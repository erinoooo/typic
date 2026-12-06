//! Colours code by token: keywords, strings, numbers, comments and calls. The lexer knows the
//! comment forms of the languages models answer in most often (`//`, `#` and `--`). Any other
//! text is shown in plain code colours.

use ratatui::style::Modifier;
use ratatui::text::Span;

use super::theme::Theme;

const KEYWORDS: &[&str] = &[
    "as",
    "async",
    "await",
    "break",
    "case",
    "class",
    "const",
    "continue",
    "def",
    "default",
    "do",
    "elif",
    "else",
    "enum",
    "except",
    "export",
    "extends",
    "false",
    "fn",
    "for",
    "from",
    "function",
    "if",
    "impl",
    "import",
    "in",
    "interface",
    "let",
    "loop",
    "match",
    "mod",
    "move",
    "mut",
    "new",
    "null",
    "pub",
    "return",
    "self",
    "static",
    "struct",
    "switch",
    "this",
    "throw",
    "trait",
    "true",
    "try",
    "type",
    "use",
    "var",
    "where",
    "while",
    "with",
    "yield",
    "None",
    "Some",
    "True",
    "False",
];

/// Splits one line of code into coloured spans. Strings and comments run to the end of the line
/// when they are not closed on it.
pub fn highlight(line: &str, language: &str, theme: &Theme) -> Vec<Span<'static>> {
    let language = language.to_ascii_lowercase();
    let hash_comments = matches!(
        language.as_str(),
        "python" | "py" | "sh" | "bash" | "shell" | "zsh" | "yaml" | "yml" | "toml" | "ruby" | "rb"
    );
    let dash_comments = matches!(language.as_str(), "sql" | "lua" | "haskell" | "hs");
    let chars: Vec<char> = line.chars().collect();
    let len = chars.len();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < len {
        let c = chars[i];
        let is_comment = (!hash_comments && starts(&chars, i, "//"))
            || (hash_comments && c == '#')
            || (dash_comments && starts(&chars, i, "--"));
        if is_comment {
            let text: String = chars[i..].iter().collect();
            spans.push(Span::styled(
                text,
                theme.dim().add_modifier(Modifier::ITALIC),
            ));
            break;
        }
        if c == '"' || c == '\'' || c == '`' {
            let mut end = i + 1;
            while end < len && chars[end] != c {
                if chars[end] == '\\' {
                    end += 1;
                }
                end += 1;
            }
            let end = (end + 1).min(len);
            let text: String = chars[i..end].iter().collect();
            spans.push(Span::styled(
                text,
                theme.good().remove_modifier(Modifier::BOLD),
            ));
            i = end;
            continue;
        }
        if c.is_ascii_digit() {
            let mut end = i;
            while end < len
                && (chars[end].is_ascii_alphanumeric() || chars[end] == '.' || chars[end] == '_')
            {
                end += 1;
            }
            let text: String = chars[i..end].iter().collect();
            spans.push(Span::styled(text, theme.code()));
            i = end;
            continue;
        }
        if c.is_alphabetic() || c == '_' {
            let mut end = i;
            while end < len && (chars[end].is_alphanumeric() || chars[end] == '_') {
                end += 1;
            }
            let word: String = chars[i..end].iter().collect();
            let style = if KEYWORDS.contains(&word.as_str()) {
                theme.violet()
            } else if end < len && chars[end] == '(' {
                theme.strong()
            } else {
                theme.code_block()
            };
            spans.push(Span::styled(word, style));
            i = end;
            continue;
        }
        spans.push(Span::styled(c.to_string(), theme.code_block()));
        i += 1;
    }
    spans
}

fn starts(chars: &[char], at: usize, pattern: &str) -> bool {
    pattern
        .chars()
        .enumerate()
        .all(|(k, c)| chars.get(at + k) == Some(&c))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(line: &str, language: &str) -> Vec<(String, bool)> {
        let theme = Theme::colour_only();
        highlight(line, language, &theme)
            .into_iter()
            .map(|s| {
                (
                    s.content.to_string(),
                    s.style.fg == Some(theme.violet_colour()),
                )
            })
            .collect()
    }

    #[test]
    fn keywords_are_marked_and_comments_run_to_the_end() {
        let spans = kinds("let x = 1; // note", "rust");
        assert!(spans.iter().any(|(t, violet)| t == "let" && *violet));
        assert_eq!(spans.last().unwrap().0, "// note");
    }

    #[test]
    fn hash_comments_follow_the_language() {
        let spans = kinds("x = 1  # note", "python");
        assert_eq!(spans.last().unwrap().0, "# note");
        let rust = kinds("x = 1  # not a comment", "rust");
        assert!(rust.iter().any(|(t, _)| t == "#"));
    }

    #[test]
    fn strings_are_kept_whole() {
        let spans = kinds(r#"print("a b")"#, "python");
        assert!(spans.iter().any(|(t, _)| t == r#""a b""#));
    }
}
