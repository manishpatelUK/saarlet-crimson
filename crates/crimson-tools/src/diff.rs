//! Diffs of file changes, for approval prompts, the diff view and line counts.

use similar::{ChangeTag, TextDiff};

/// Lines added and removed between two texts.
pub fn counts(before: &str, after: &str) -> (usize, usize) {
    let d = TextDiff::from_lines(before, after);
    let (mut add, mut rem) = (0, 0);
    for c in d.iter_all_changes() {
        match c.tag() {
            ChangeTag::Insert => add += 1,
            ChangeTag::Delete => rem += 1,
            ChangeTag::Equal => {}
        }
    }
    (add, rem)
}

/// A unified diff with 3 lines of context. `before: None` is a new file.
pub fn unified(rel: &str, before: Option<&str>, after: &str) -> String {
    let old_name = if before.is_some() { format!("a/{rel}") } else { "/dev/null".to_string() };
    TextDiff::from_lines(before.unwrap_or(""), after)
        .unified_diff()
        .context_radius(3)
        .header(&old_name, &format!("b/{rel}"))
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_text() {
        assert_eq!(counts("a\nb\nc\n", "a\nB\nc\nd\n"), (2, 1));
        let d = unified("x.txt", None, "new\n");
        assert!(d.starts_with("--- /dev/null\n+++ b/x.txt\n"), "{d}");
        assert!(d.contains("+new"), "{d}");
    }
}
