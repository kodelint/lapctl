//! Unified text diff generation for dotfiles and XML plists.

use similar::{ChangeTag, TextDiff};

/// Build a unified diff between `old` and `new`, optionally trimming to `max_lines`.
pub fn unified_diff(old: &str, new: &str, max_lines: Option<usize>) -> String {
    let diff = TextDiff::from_lines(old, new);
    let mut lines = Vec::new();

    for group in diff.grouped_ops(3) {
        for op in group {
            for change in diff.iter_changes(&op) {
                let sign = match change.tag() {
                    ChangeTag::Delete => "-",
                    ChangeTag::Insert => "+",
                    ChangeTag::Equal => " ",
                };
                let text = change.to_string_lossy();
                lines.push(format!("{sign}{}", text.trim_end_matches('\n')));
            }
        }
    }

    if let Some(limit) = max_lines
        && lines.len() > limit
    {
        let omitted = lines.len() - limit;
        lines.truncate(limit);
        lines.push(format!(
            "... ({omitted} more lines; pass --full to see all)"
        ));
    }

    lines.join("\n")
}

/// Count inserted and deleted lines between `old` and `new`.
pub fn count_changed_lines(old: &str, new: &str) -> usize {
    let diff = TextDiff::from_lines(old, new);
    diff.iter_all_changes()
        .filter(|c| matches!(c.tag(), ChangeTag::Insert | ChangeTag::Delete))
        .count()
}
