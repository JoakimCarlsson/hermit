//! Snapshot diffs: unified-diff-like hunks with one line of context.

use serde::Deserialize;

use crate::output::{DIFF_INLINE, OutputStore, SNAPSHOT_INLINE};
use crate::snapshot::Rendered;

/// Lines of context around each structural change.
pub const CONTEXT: usize = 1;

/// Largest middle section (product of lengths) diffed exactly.
const MAX_EXACT_CELLS: usize = 16_000_000;

/// How much of the page change an action response carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffMode {
    /// The diff or the full snapshot (default).
    #[default]
    Full,
    /// One line: counts of added and removed lines, url change, dialogs.
    Summary,
    /// No snapshot or diff work beyond settling.
    None,
}

/// Result of comparing the page before and after an action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Diff {
    /// The layout signature did not change.
    Unchanged,
    /// The layout changed; the hunks of changed lines.
    Hunks(String),
    /// The URL changed; the whole new snapshot.
    Full(String),
    /// Only the sizes of the change ([`DiffMode::Summary`]).
    Summary {
        /// Lines added.
        added: usize,
        /// Lines removed.
        removed: usize,
    },
    /// No diff was computed ([`DiffMode::None`]); renders as nothing.
    Skipped,
}

impl Diff {
    /// Renders the diff for a response: `no change`, hunks, or the full
    /// snapshot under a `snapshot:` header; a summary as `+A -R lines`;
    /// nothing for a skipped diff.
    pub fn render(&self) -> String {
        match self {
            Diff::Unchanged => "no change".to_string(),
            Diff::Hunks(h) => format!("diff:\n{h}"),
            Diff::Full(s) => format!("snapshot:\n{s}"),
            Diff::Summary {
                added: 0,
                removed: 0,
            } => "no change".to_string(),
            Diff::Summary { added, removed } => format!("+{added} -{removed} lines"),
            Diff::Skipped => String::new(),
        }
    }

    /// Like [`Diff::render`], but a diff above [`DIFF_INLINE`] bytes or a
    /// snapshot above [`SNAPSHOT_INLINE`] bytes is cut at a line boundary and
    /// stored whole in `store` (see [`OutputStore::cap`]).
    pub fn render_capped(&self, store: &OutputStore) -> String {
        match self {
            Diff::Hunks(h) => format!("diff:\n{}", store.cap(h, DIFF_INLINE)),
            Diff::Full(s) => format!("snapshot:\n{}", store.cap(s, SNAPSHOT_INLINE)),
            other => other.render(),
        }
    }

    /// Condenses a diff into [`Diff::Summary`] counts; `old_lines` and
    /// `new_lines` are the sizes of the two snapshots, used when the whole
    /// snapshot changed. An unchanged diff becomes a zero summary.
    pub fn summarize(self, old_lines: usize, new_lines: usize) -> Diff {
        match self {
            Diff::Hunks(h) => Diff::Summary {
                added: h.lines().filter(|l| l.starts_with('+')).count(),
                removed: h.lines().filter(|l| l.starts_with('-')).count(),
            },
            Diff::Full(_) => Diff::Summary {
                added: new_lines,
                removed: old_lines,
            },
            Diff::Unchanged => Diff::Summary {
                added: 0,
                removed: 0,
            },
            other => other,
        }
    }
}

/// One step of an edit script.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    /// Line present on both sides.
    Eq,
    /// Line only in the old text.
    Del,
    /// Line only in the new text.
    Ins,
}

/// Computes an edit script turning `old` into `new`.
///
/// Returns each step with the line it concerns (old line for `Eq`/`Del`,
/// new line for `Ins`).
fn edit_script<'a, S: AsRef<str>>(old: &'a [S], new: &'a [S]) -> Vec<(Op, &'a str)> {
    let prefix = old
        .iter()
        .zip(new)
        .take_while(|(a, b)| a.as_ref() == b.as_ref())
        .count();
    let max_suffix = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(max_suffix)
        .take_while(|(a, b)| a.as_ref() == b.as_ref())
        .count();
    let a = &old[prefix..old.len() - suffix];
    let b = &new[prefix..new.len() - suffix];
    let mut ops: Vec<(Op, &str)> = old[..prefix].iter().map(|l| (Op::Eq, l.as_ref())).collect();
    if a.len().saturating_mul(b.len()) > MAX_EXACT_CELLS {
        ops.extend(a.iter().map(|l| (Op::Del, l.as_ref())));
        ops.extend(b.iter().map(|l| (Op::Ins, l.as_ref())));
    } else {
        let w = b.len() + 1;
        let mut lcs = vec![0u32; (a.len() + 1) * w];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                lcs[i * w + j] = if a[i].as_ref() == b[j].as_ref() {
                    lcs[(i + 1) * w + j + 1] + 1
                } else {
                    lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < a.len() && j < b.len() {
            if a[i].as_ref() == b[j].as_ref() {
                ops.push((Op::Eq, a[i].as_ref()));
                i += 1;
                j += 1;
            } else if lcs[(i + 1) * w + j] >= lcs[i * w + j + 1] {
                ops.push((Op::Del, a[i].as_ref()));
                i += 1;
            } else {
                ops.push((Op::Ins, b[j].as_ref()));
                j += 1;
            }
        }
        ops.extend(a[i..].iter().map(|l| (Op::Del, l.as_ref())));
        ops.extend(b[j..].iter().map(|l| (Op::Ins, l.as_ref())));
    }
    ops.extend(
        old[old.len() - suffix..]
            .iter()
            .map(|l| (Op::Eq, l.as_ref())),
    );
    ops
}

/// Renders the changes between two line lists as hunks with `context` lines
/// of context. Returns an empty string when the lists are equal.
pub fn hunks<S: AsRef<str>>(old: &[S], new: &[S], context: usize) -> String {
    let ops = edit_script(old, new);
    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter(|(_, (op, _))| *op != Op::Eq)
        .map(|(i, _)| i)
        .collect();
    if changed.is_empty() {
        return String::new();
    }
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for &c in &changed {
        let start = c.saturating_sub(context);
        let end = (c + context + 1).min(ops.len());
        match ranges.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => ranges.push((start, end)),
        }
    }
    let mut out: Vec<String> = Vec::new();
    for (start, end) in ranges {
        let before = &ops[..start];
        let old_start = before.iter().filter(|(o, _)| *o != Op::Ins).count() + 1;
        let new_start = before.iter().filter(|(o, _)| *o != Op::Del).count() + 1;
        let body = &ops[start..end];
        let old_len = body.iter().filter(|(o, _)| *o != Op::Ins).count();
        let new_len = body.iter().filter(|(o, _)| *o != Op::Del).count();
        out.push(format!(
            "@@ -{old_start},{old_len} +{new_start},{new_len} @@"
        ));
        for (op, line) in body {
            let prefix = match op {
                Op::Eq => ' ',
                Op::Del => '-',
                Op::Ins => '+',
            };
            out.push(format!("{prefix}{line}"));
        }
    }
    out.join("\n")
}

/// Compares two snapshots of the same page, reporting the value change of
/// at most one addressed control.
///
/// See [`compute_many`] for the rule.
pub fn compute(old: &Rendered, new: &Rendered, target: Option<u32>) -> Diff {
    compute_many(old, new, target.as_slice())
}

/// Compares two snapshots of the same page.
///
/// The rule, in order:
/// 1. different URL: [`Diff::Full`] with the whole new snapshot;
/// 2. different layout signature (sequence of ref, role, frame, depth):
///    [`Diff::Hunks`] of all changed lines, or [`Diff::Full`] when the hunks
///    would be at least as long as the new snapshot;
/// 3. same signature: only the lines of `targets` (the controls the action
///    addressed) may be reported, as their new lines with a `+` prefix, when
///    their text (value, checked state, name) changed; anything else, such as
///    a ticking clock, is [`Diff::Unchanged`].
pub fn compute_many(old: &Rendered, new: &Rendered, targets: &[u32]) -> Diff {
    if old.url != new.url {
        return Diff::Full(new.text());
    }
    if old.signature() != new.signature() {
        let old_lines: Vec<&str> = old.lines.iter().map(|l| l.text.as_str()).collect();
        let new_lines: Vec<&str> = new.lines.iter().map(|l| l.text.as_str()).collect();
        let h = hunks(&old_lines, &new_lines, CONTEXT);
        if h.is_empty() {
            return Diff::Unchanged;
        }
        let snapshot = new.text();
        return if h.len() < snapshot.len() {
            Diff::Hunks(h)
        } else {
            Diff::Full(snapshot)
        };
    }
    let changed: Vec<String> = old
        .lines
        .iter()
        .zip(&new.lines)
        .filter(|(o, n)| targets.contains(&o.ref_id) && o.text != n.text)
        .map(|(_, n)| format!("+{}", n.text))
        .collect();
    if changed.is_empty() {
        Diff::Unchanged
    } else {
        Diff::Hunks(changed.join("\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::{Line, SnapshotOptions};

    /// Splits text into owned lines.
    fn lines(s: &str) -> Vec<String> {
        s.lines().map(str::to_string).collect()
    }

    /// Builds a rendered snapshot from `(ref, role, text)` triples.
    fn rendered(url: &str, items: &[(u32, &str, &str)]) -> Rendered {
        Rendered {
            lines: items
                .iter()
                .map(|(r, role, text)| Line {
                    depth: 0,
                    ref_id: *r,
                    role: role.to_string(),
                    frame: "f".into(),
                    text: text.to_string(),
                })
                .collect(),
            url: url.into(),
            opts: SnapshotOptions::default(),
        }
    }

    /// An insertion shows three lines of context on each side.
    #[test]
    fn context_of_three() {
        let old = lines("1\n2\n3\n4\n5\n6\n7\n8\n9\n10");
        let new = lines("1\n2\n3\n4\n5\nX\n6\n7\n8\n9\n10");
        let out = hunks(&old, &new, 3);
        assert_eq!(out, "@@ -3,6 +3,7 @@\n 3\n 4\n 5\n+X\n 6\n 7\n 8");
    }

    /// Far apart changes make separate hunks.
    #[test]
    fn separate_hunks() {
        let old: Vec<String> = (0..30).map(|i| i.to_string()).collect();
        let mut new = old.clone();
        new[2] = "a".into();
        new[25] = "b".into();
        let out = hunks(&old, &new, 3);
        assert_eq!(out.matches("@@ ").count(), 2);
    }

    /// Equal inputs produce nothing.
    #[test]
    fn equal_is_empty() {
        let a = lines("a\nb");
        assert!(hunks(&a, &a, 3).is_empty());
    }

    /// A different URL yields the full snapshot.
    #[test]
    fn url_change_is_full() {
        let a = rendered("u1", &[(1, "button", "- button [ref=e1]")]);
        let b = rendered("u2", &[(1, "button", "- button [ref=e1]")]);
        assert!(matches!(compute(&a, &b, None), Diff::Full(_)));
    }

    /// Text-only changes are not a layout change.
    #[test]
    fn text_change_is_unchanged() {
        let a = rendered("u", &[(1, "text", "- text \"12:00:01\" [ref=e1]")]);
        let b = rendered("u", &[(1, "text", "- text \"12:00:02\" [ref=e1]")]);
        assert_eq!(compute(&a, &b, None), Diff::Unchanged);
    }

    /// The targeted control's value change is reported, others are not.
    #[test]
    fn target_value_change_reported() {
        let a = rendered(
            "u",
            &[
                (1, "textbox", "- textbox [ref=e1] [value=\"a\"]"),
                (2, "text", "- text \"t1\" [ref=e2]"),
            ],
        );
        let b = rendered(
            "u",
            &[
                (1, "textbox", "- textbox [ref=e1] [value=\"ab\"]"),
                (2, "text", "- text \"t2\" [ref=e2]"),
            ],
        );
        match compute(&a, &b, Some(1)) {
            Diff::Hunks(h) => {
                assert!(h.contains("+- textbox [ref=e1] [value=\"ab\"]"));
                assert!(!h.contains("t2"));
                assert!(!h.contains("value=\"a\""));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    /// A structural change reports hunks, or the new snapshot when that is
    /// no longer than the hunks.
    #[test]
    fn structure_change_reports() {
        let filler: Vec<(u32, &str, &str)> = (10..20)
            .map(|n| (n, "button", "- button \"Filler\""))
            .collect();
        let a = rendered(
            "u",
            &[&[(1, "button", "- button [ref=e1]")], &filler[..]].concat(),
        );
        let b = rendered(
            "u",
            &[
                &[
                    (1, "button", "- button [ref=e1]"),
                    (2, "text", "- text \"new\" [ref=e2]"),
                ],
                &filler[..],
            ]
            .concat(),
        );
        match compute(&a, &b, None) {
            Diff::Hunks(h) => assert!(h.contains("+- text \"new\" [ref=e2]")),
            other => panic!("unexpected {other:?}"),
        }
        let small_a = rendered("u", &[(1, "button", "- button [ref=e1]")]);
        let small_b = rendered("u", &[(2, "text", "- text \"new\" [ref=e2]")]);
        assert_eq!(
            compute(&small_a, &small_b, None),
            Diff::Full(small_b.text())
        );
    }

    /// Summaries count added and removed lines of hunks, whole snapshots on
    /// a URL change, and render as one phrase.
    #[test]
    fn summaries() {
        let hunks = Diff::Hunks("@@ -1,2 +1,3 @@\n a\n+b\n+c\n-d".into());
        let summary = hunks.summarize(0, 0);
        assert_eq!(summary.render(), "+2 -1 lines");
        assert_eq!(
            Diff::Full("x".into()).summarize(4, 9).render(),
            "+9 -4 lines"
        );
        assert_eq!(Diff::Unchanged.summarize(1, 1).render(), "no change");
        assert_eq!(Diff::Skipped.render(), "");
    }

    /// Text below a live region counts as an announcement, so a change of it
    /// is a diff even when the text node keeps its ref; text elsewhere stays quiet.
    #[test]
    fn live_region_children_are_announcements() {
        let build = |status: &str, para: &str| {
            let mut r = rendered(
                "u",
                &[
                    (1, "status", "- status"),
                    (2, "text", status),
                    (3, "paragraph", "- paragraph"),
                    (4, "text", para),
                ],
            );
            r.lines[1].depth = 1;
            r.lines[3].depth = 1;
            r
        };
        let old = build("  - text \"Count 0\"", "  - text \"clock 1\"");
        let clock = build("  - text \"Count 0\"", "  - text \"clock 2\"");
        assert_eq!(compute(&old, &clock, None), Diff::Unchanged);
        let announced = build("  - text \"Count 1\"", "  - text \"clock 1\"");
        match compute(&old, &announced, None) {
            Diff::Hunks(h) | Diff::Full(h) => assert!(h.contains("Count 1"), "{h}"),
            other => panic!("unexpected {other:?}"),
        }
    }
}
