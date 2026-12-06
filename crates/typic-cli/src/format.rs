//! Small text helpers for showing protocol data to people.

/// Text safe to write to a terminal: control characters and bidirectional overrides become a
/// visible replacement, while newlines and tabs are kept for multi-line messages.
pub fn clean_terminal(text: &str) -> String {
    text.chars()
        .map(|character| {
            let unsafe_character = (character.is_control() && !matches!(character, '\n' | '\t'))
                || matches!(
                    character,
                    '\u{061c}'
                        | '\u{200e}'
                        | '\u{200f}'
                        | '\u{202a}'..='\u{202e}'
                        | '\u{2066}'..='\u{2069}'
                );
            if unsafe_character { '�' } else { character }
        })
        .collect()
}

/// A short phrase for a tool call, such as "read notes.txt" or "run ls -la".
pub fn tool_action(tool: &str, arguments: &str) -> String {
    let args: serde_json::Value =
        serde_json::from_str(arguments).unwrap_or(serde_json::Value::Null);
    let text = |key: &str| {
        args.get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_owned()
    };
    match tool {
        "read_file" => format!("read {}", shorten(&text("path"), 80)),
        "list_dir" => {
            let path = text("path");
            format!(
                "list {}",
                shorten(if path.is_empty() { "." } else { &path }, 80)
            )
        }
        "write_file" => format!("write {}", shorten(&text("path"), 80)),
        "exec" => format!("run {}", shorten(&text("command"), 100)),
        other => other.replace('_', " "),
    }
}

pub fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or("")
}

/// Shortens `text` to `max` characters on one line.
pub fn shorten(text: &str, max: usize) -> String {
    let single: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if single.chars().count() <= max {
        single
    } else if max == 0 {
        String::new()
    } else {
        let mut out: String = single.chars().take(max - 1).collect();
        out.push('…');
        out
    }
}

/// Shows a folder with the home directory written as `~`.
pub fn tilde(path: &str) -> String {
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && path == home => "~".to_owned(),
        Ok(home) if !home.is_empty() && path.starts_with(&format!("{home}/")) => {
            format!("~{}", &path[home.len()..])
        }
        _ => path.to_owned(),
    }
}

/// Names the AI service and model in words, e.g. "OpenAI, gpt-4o-mini".
pub fn describe_model(provider: &str, model: &str) -> String {
    match provider {
        "demo" => "demo mode (no AI connected)".to_owned(),
        "openai" => format!("OpenAI, {model}"),
        "ollama" => format!("Ollama on this computer, {model}"),
        other => match crate::catalog::name_of(other) {
            Some(name) => format!("{name}, {model}"),
            // Not in the catalogue on this computer: the identifier, capitalised.
            None => {
                let mut chars = other.chars();
                let name: String = chars
                    .next()
                    .map(|first| first.to_uppercase().chain(chars).collect())
                    .unwrap_or_default();
                format!("{name}, {model}")
            }
        },
    }
}

/// Formats milliseconds since the epoch as `YYYY-MM-DD HH:MM` in UTC.
pub fn utc_timestamp(millis: u64) -> String {
    let seconds = (millis / 1000) as i64;
    let days = seconds.div_euclid(86_400);
    let secs_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60
    )
}

/// Converts days since 1970-01-01 to a proleptic Gregorian (year, month, day).
/// Howard Hinnant's `civil_from_days` algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// How long ago `millis` was, as people say it: `just now`, `5 min ago`, `3 h ago`,
/// `yesterday`, `4 days ago`, then the date, such as `12 Mar 2026`.
pub fn ago(millis: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    ago_from(millis, now)
}

fn ago_from(millis: u64, now: u64) -> String {
    let seconds = now.saturating_sub(millis) / 1000;
    match seconds {
        0..=59 => "just now".to_owned(),
        60..=3_599 => format!("{} min ago", seconds / 60),
        3_600..=86_399 => format!("{} h ago", seconds / 3_600),
        86_400..=172_799 => "yesterday".to_owned(),
        172_800..=604_799 => format!("{} days ago", seconds / 86_400),
        _ => {
            const MONTHS: [&str; 12] = [
                "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
            ];
            let (year, month, day) = civil_from_days((millis / 1000 / 86_400) as i64);
            format!("{day} {} {year}", MONTHS[(month - 1) as usize])
        }
    }
}

/// A chat title without the markdown marks a first message often carries, such as `**`.
pub fn plain_title(title: &str) -> String {
    let text: String = title
        .chars()
        .filter(|c| !matches!(c, '*' | '`' | '_'))
        .collect();
    text.trim_start_matches(['#', ' ', '>']).trim().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_known_timestamps() {
        assert_eq!(utc_timestamp(0), "1970-01-01 00:00");
        assert_eq!(utc_timestamp(1_700_000_000_000), "2023-11-14 22:13");
        assert_eq!(utc_timestamp(951_782_400_000), "2000-02-29 00:00");
    }

    #[test]
    fn describes_tool_calls_in_words() {
        assert_eq!(
            tool_action("read_file", r#"{"path":"notes.txt"}"#),
            "read notes.txt"
        );
        assert_eq!(tool_action("exec", r#"{"command":"ls -la"}"#), "run ls -la");
        assert_eq!(tool_action("list_dir", "{}"), "list .");
    }

    #[test]
    fn names_the_service_plainly() {
        assert_eq!(
            describe_model("openai", "gpt-4o-mini"),
            "OpenAI, gpt-4o-mini"
        );
        assert_eq!(describe_model("groq", "llama"), "Groq, llama");
        assert!(describe_model("demo", "echo").contains("no AI"));
    }

    #[test]
    fn times_read_the_way_people_say_them() {
        let now = 1_800_000_000_000;
        assert_eq!(ago_from(now - 20_000, now), "just now");
        assert_eq!(ago_from(now - 5 * 60_000, now), "5 min ago");
        assert_eq!(ago_from(now - 3 * 3_600_000, now), "3 h ago");
        assert_eq!(ago_from(now - 30 * 3_600_000, now), "yesterday");
        assert_eq!(ago_from(now - 4 * 86_400_000, now), "4 days ago");
        assert_eq!(ago_from(0, now), "1 Jan 1970");
    }

    #[test]
    fn titles_lose_their_markdown_marks() {
        assert_eq!(
            plain_title("Can you explain what **this project** does?"),
            "Can you explain what this project does?"
        );
        assert_eq!(plain_title("# Fix `main.rs`"), "Fix main.rs");
    }
}
