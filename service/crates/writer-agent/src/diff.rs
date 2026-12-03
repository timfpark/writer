//! Deterministic bounded paragraph-level diff for revived conversation threads
//! (ADR 0014).
//!
//! Runs in pure Rust with zero model calls, capping output at 500 words and
//! falling back to a compact counts-only summary when changes are larger.

use std::collections::HashSet;

use writer_domain::count_words;

/// Maximum words allowed in a revived-thread diff note (ADR 0014).
pub const MAX_REVIVAL_DIFF_WORDS: usize = 500;

/// Maximum `m * n` dynamic-programming table cells before falling back to a
/// linear set-based paragraph diff so large manuscripts stay under 1 ms.
const MAX_LCS_CELLS: usize = 250_000;

/// Computes a deterministic paragraph-level diff between `previous` and
/// `current` whole-draft text, capped at [`MAX_REVIVAL_DIFF_WORDS`] words.
///
/// Returns `None` when `previous == current`.
pub fn compute_revival_diff(previous: &str, current: &str) -> Option<String> {
    if previous == current {
        return None;
    }

    let prev = split_paragraphs(previous);
    let curr = split_paragraphs(current);
    if prev == curr {
        return Some(
            "Since the previous turn, only minor formatting or whitespace changed in the draft."
                .to_owned(),
        );
    }

    let ops = diff_paragraphs(&prev, &curr);
    let hunks = group_hunks(&ops);
    if hunks.is_empty() {
        return Some(
            "Since the previous turn, only minor formatting or whitespace changed in the draft."
                .to_owned(),
        );
    }

    let mut added = 0usize;
    let mut modified = 0usize;
    let mut removed = 0usize;
    let mut lines = vec!["Changes since the previous turn:".to_owned()];

    for hunk in &hunks {
        match hunk {
            Hunk::Added(text) => {
                added += 1;
                lines.push(format!("+ Added paragraph: {text}"));
            }
            Hunk::Removed(text) => {
                removed += 1;
                lines.push(format!("- Removed paragraph: {text}"));
            }
            Hunk::Modified { before, after } => {
                modified += 1;
                lines.push(format!(
                    "~ Changed paragraph:\n  Before: {before}\n  After: {after}"
                ));
            }
        }
    }

    let formatted = lines.join("\n");
    if count_words(&formatted) <= MAX_REVIVAL_DIFF_WORDS {
        Some(formatted)
    } else {
        Some(format!(
            "Changes since the previous turn exceed {MAX_REVIVAL_DIFF_WORDS} words: {added} paragraph(s) added, {modified} modified, {removed} removed."
        ))
    }
}

fn split_paragraphs(text: &str) -> Vec<String> {
    let mut paragraphs = Vec::new();
    let mut current = Vec::new();
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if !current.is_empty() {
                paragraphs.push(current.join(" "));
                current.clear();
            }
        } else {
            current.push(trimmed);
        }
    }
    if !current.is_empty() {
        paragraphs.push(current.join(" "));
    }
    paragraphs
}

enum DiffOp<'a> {
    Keep,
    Remove(&'a str),
    Add(&'a str),
}

enum Hunk<'a> {
    Added(&'a str),
    Removed(&'a str),
    Modified { before: &'a str, after: &'a str },
}

fn diff_paragraphs<'a>(prev: &'a [String], curr: &'a [String]) -> Vec<DiffOp<'a>> {
    // Trim common prefix and suffix first so small edits in large drafts shrink
    // immediately to a tiny middle slice.
    let mut prefix = 0usize;
    let min_len = prev.len().min(curr.len());
    while prefix < min_len && prev[prefix] == curr[prefix] {
        prefix += 1;
    }

    let mut suffix = 0usize;
    while suffix < (min_len - prefix)
        && prev[prev.len() - 1 - suffix] == curr[curr.len() - 1 - suffix]
    {
        suffix += 1;
    }

    let a = &prev[prefix..prev.len() - suffix];
    let b = &curr[prefix..curr.len() - suffix];

    let mut ops = Vec::with_capacity(a.len() + b.len());
    if a.len().saturating_mul(b.len()) <= MAX_LCS_CELLS {
        let m = a.len();
        let n = b.len();
        let mut dp = vec![0u32; (m + 1) * (n + 1)];
        let stride = n + 1;
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * stride + j] = if a[i] == b[j] {
                    dp[(i + 1) * stride + (j + 1)] + 1
                } else {
                    dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0usize, 0usize);
        while i < m && j < n {
            if a[i] == b[j] {
                ops.push(DiffOp::Keep);
                i += 1;
                j += 1;
            } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
                ops.push(DiffOp::Remove(&a[i]));
                i += 1;
            } else {
                ops.push(DiffOp::Add(&b[j]));
                j += 1;
            }
        }
        while i < m {
            ops.push(DiffOp::Remove(&a[i]));
            i += 1;
        }
        while j < n {
            ops.push(DiffOp::Add(&b[j]));
            j += 1;
        }
    } else {
        // Linear fallback for huge multi-hundred-paragraph diffs.
        let curr_set: HashSet<&str> = b.iter().map(String::as_str).collect();
        let prev_set: HashSet<&str> = a.iter().map(String::as_str).collect();
        for p in a {
            if !curr_set.contains(p.as_str()) {
                ops.push(DiffOp::Remove(p));
            }
        }
        for p in b {
            if !prev_set.contains(p.as_str()) {
                ops.push(DiffOp::Add(p));
            }
        }
    }
    ops
}

fn group_hunks<'a>(ops: &[DiffOp<'a>]) -> Vec<Hunk<'a>> {
    let mut hunks = Vec::new();
    let mut removes: Vec<&'a str> = Vec::new();
    let mut adds: Vec<&'a str> = Vec::new();

    let flush = |removes: &mut Vec<&'a str>, adds: &mut Vec<&'a str>, out: &mut Vec<Hunk<'a>>| {
        let paired = removes.len().min(adds.len());
        for idx in 0..paired {
            out.push(Hunk::Modified {
                before: removes[idx],
                after: adds[idx],
            });
        }
        for text in removes.drain(paired..) {
            out.push(Hunk::Removed(text));
        }
        for text in adds.drain(paired..) {
            out.push(Hunk::Added(text));
        }
        removes.clear();
        adds.clear();
    };

    for op in ops {
        match op {
            DiffOp::Keep => flush(&mut removes, &mut adds, &mut hunks),
            DiffOp::Remove(text) => removes.push(text),
            DiffOp::Add(text) => adds.push(text),
        }
    }
    flush(&mut removes, &mut adds, &mut hunks);
    hunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_text_produces_no_diff() {
        assert_eq!(compute_revival_diff("Same.\n", "Same.\n"), None);
    }

    #[test]
    fn small_paragraph_edit_produces_bounded_diff() {
        let prev = "First paragraph stays.\n\nThe lantern burned dimly.\n\nThird stays.\n";
        let curr = "First paragraph stays.\n\nThe lantern hissed in the salt wind.\n\nThird stays.\n\nA boat bumped the pier.\n";
        let diff = compute_revival_diff(prev, curr).expect("diff expected");
        assert!(count_words(&diff) <= MAX_REVIVAL_DIFF_WORDS);
        assert!(diff.contains("The lantern burned dimly."));
        assert!(diff.contains("The lantern hissed in the salt wind."));
        assert!(diff.contains("A boat bumped the pier."));
        assert!(!diff.contains("First paragraph stays."));
    }

    #[test]
    fn large_edit_falls_back_to_counts_summary_under_500_words() {
        let prev = (0..30)
            .map(|i| format!("Old paragraph {i} {}", "word ".repeat(25)))
            .collect::<Vec<_>>()
            .join("\n\n");
        let curr = (0..35)
            .map(|i| format!("New paragraph {i} {}", "revised ".repeat(25)))
            .collect::<Vec<_>>()
            .join("\n\n");
        let diff = compute_revival_diff(&prev, &curr).expect("diff expected");
        assert!(count_words(&diff) <= MAX_REVIVAL_DIFF_WORDS);
        assert!(diff.contains("exceed 500 words"));
        assert!(diff.contains("5 paragraph(s) added, 30 modified, 0 removed"));
    }
}
