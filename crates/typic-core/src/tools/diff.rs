//! Line diffs for previews: what a write would change, shown before the user approves it.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op<'a> {
    Keep(&'a str),
    Remove(&'a str),
    Add(&'a str),
}

/// Above this many line pairs the table would be too large, so only the sizes are reported.
const MAX_CELLS: usize = 2_000_000;

/// A unified-style diff of `old` against `new`, with `context` unchanged lines around each
/// change, cut to `max_lines` lines. Returns "no changes" when the texts are equal.
pub fn unified(old: &str, new: &str, context: usize, max_lines: usize) -> String {
    if old == new {
        return "no changes".to_owned();
    }
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a.len().saturating_mul(b.len()) > MAX_CELLS {
        return format!(
            "replaces {} lines with {} lines (too large to show line by line)",
            a.len(),
            b.len()
        );
    }
    let ops = diff_ops(&a, &b);

    // An operation is shown when it changes something, or sits near a change. Mark the
    // neighbourhood first: asking every operation whether it is near every change would be
    // quadratic for a file whose lines all change.
    let mut near = vec![false; ops.len()];
    for (index, op) in ops.iter().enumerate() {
        if matches!(op, Op::Keep(_)) {
            continue;
        }
        let start = index.saturating_sub(context);
        let end = (index + context + 1).min(ops.len());
        near[start..end].fill(true);
    }

    let mut lines: Vec<String> = Vec::new();
    let mut last_shown: Option<usize> = None;
    let mut truncated = false;
    for (i, op) in ops.iter().enumerate() {
        let shown = !matches!(op, Op::Keep(_)) || near[i];
        if !shown {
            continue;
        }
        if lines.len() >= max_lines {
            truncated = true;
            break;
        }
        if last_shown.is_some_and(|last| i > last + 1) {
            lines.push("...".to_owned());
        }
        lines.push(match op {
            Op::Keep(text) => format!(" {text}"),
            Op::Remove(text) => format!("-{text}"),
            Op::Add(text) => format!("+{text}"),
        });
        last_shown = Some(i);
    }
    if truncated {
        lines.push("... more lines".to_owned());
    }
    lines.join("\n")
}

/// The longest-common-subsequence alignment of two line lists, as edit operations.
fn diff_ops<'a>(a: &[&'a str], b: &[&'a str]) -> Vec<Op<'a>> {
    let (n, m) = (a.len(), b.len());
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if a[i] == b[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut ops = Vec::new();
    while i < n && j < m {
        if a[i] == b[j] {
            ops.push(Op::Keep(a[i]));
            i += 1;
            j += 1;
        } else if lcs[i + 1][j] >= lcs[i][j + 1] {
            ops.push(Op::Remove(a[i]));
            i += 1;
        } else {
            ops.push(Op::Add(b[j]));
            j += 1;
        }
    }
    ops.extend(a[i..].iter().map(|line| Op::Remove(line)));
    ops.extend(b[j..].iter().map(|line| Op::Add(line)));
    ops
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_texts_have_no_changes() {
        assert_eq!(unified("a\nb", "a\nb", 2, 20), "no changes");
    }

    #[test]
    fn a_changed_line_shows_removal_then_addition_with_context() {
        let old = "one\ntwo\nthree\nfour\nfive";
        let new = "one\ntwo\n3\nfour\nfive";
        assert_eq!(unified(old, new, 1, 20), " two\n-three\n+3\n four");
    }

    #[test]
    fn a_new_file_is_all_additions() {
        assert_eq!(unified("", "x\ny", 2, 20), "+x\n+y");
    }

    #[test]
    fn a_file_where_every_line_changes_stays_bounded() {
        let old: String = (0..1_000).map(|i| format!("old {i}\n")).collect();
        let new: String = (0..1_000).map(|i| format!("new {i}\n")).collect();
        let shown = unified(&old, &new, 2, 10);
        assert!(shown.lines().count() <= 11, "{}", shown.lines().count());
        assert!(shown.contains("more lines"));
    }

    #[test]
    fn distant_changes_are_separated_and_long_output_is_cut() {
        let old: String = (0..20).map(|i| format!("line {i}\n")).collect();
        let new = old
            .replace("line 1\n", "changed\n")
            .replace("line 18\n", "changed\n");
        let shown = unified(&old, &new, 1, 100);
        assert!(shown.contains("\n...\n"), "{shown}");
        let cut = unified(&old, &new, 5, 4);
        assert!(cut.ends_with("more lines"), "{cut}");
    }
}
