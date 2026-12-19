//! Store for oversized tool results, read back in slices by id, and the
//! inline caps that decide what an agent sees directly.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use crate::cdp::lock;
use crate::error::{Error, Result};

/// Results longer than this many UTF-8 bytes are stored instead of returned.
pub const INLINE_LIMIT: usize = 30_000;

/// Snapshots (and full snapshots inside action responses) show at most this
/// many UTF-8 bytes inline, about 5 000 estimated tokens.
pub const SNAPSHOT_INLINE: usize = 15_000;

/// Diffs inside action responses show at most this many UTF-8 bytes inline.
pub const DIFF_INLINE: usize = 10_000;

/// Page content returned by `read` shows at most this many UTF-8 bytes inline.
pub const READ_INLINE: usize = 15_000;

/// Bytes of a stored result shown as a preview.
pub const PREVIEW_BYTES: usize = 600;

/// Largest slice `read` returns in one call.
pub const MAX_READ: usize = 20_000;

/// In-memory store of large outputs, optionally mirrored to disk.
#[derive(Debug, Default)]
pub struct OutputStore {
    /// Stored texts by id.
    items: Mutex<HashMap<String, String>>,
    /// Counter for ids.
    counter: Mutex<u64>,
    /// Directory the outputs are also written to.
    dir: Option<PathBuf>,
}

/// A slice read back from the store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slice {
    /// The text of the slice.
    pub text: String,
    /// Byte offset the slice starts at.
    pub start: usize,
    /// Byte offset just past the slice.
    pub end: usize,
    /// Total size of the stored output in bytes.
    pub total: usize,
}

/// Moves `i` down to the nearest UTF-8 character boundary of `s`.
fn floor_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Cuts `text` to at most `limit` bytes at a line boundary.
///
/// When the first `limit` bytes hold no line break (one huge line) the cut
/// falls on a character boundary instead.
pub fn cut_lines(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let hard = floor_boundary(text, limit);
    match text[..hard].rfind('\n') {
        Some(i) => &text[..i],
        None => &text[..hard],
    }
}

impl OutputStore {
    /// Creates a memory-only store.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a store that also writes every output under `dir`
    /// (best effort; failures to write are ignored).
    pub fn with_dir(dir: PathBuf) -> Self {
        Self {
            dir: Some(dir),
            ..Self::default()
        }
    }

    /// Stores a text and returns its id (`out-1`, `out-2`, ...).
    pub fn put(&self, text: String) -> String {
        let id = {
            let mut c = lock(&self.counter);
            *c += 1;
            format!("out-{}", *c)
        };
        if let Some(dir) = &self.dir {
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(dir.join(format!("{id}.txt")), &text);
        }
        lock(&self.items).insert(id.clone(), text);
        id
    }

    /// Reads up to `limit` bytes of output `id` starting at byte `offset`.
    ///
    /// Slice edges are moved to character boundaries; `limit` is clamped to
    /// [`MAX_READ`].
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] for an unknown id.
    pub fn read(&self, id: &str, offset: usize, limit: usize) -> Result<Slice> {
        let items = lock(&self.items);
        let text = items
            .get(id)
            .ok_or_else(|| Error::NotFound(format!("output {id}")))?;
        let start = floor_boundary(text, offset);
        let end = floor_boundary(text, start.saturating_add(limit.clamp(1, MAX_READ)));
        let end = if end == start && start < text.len() {
            (start + 1..=text.len())
                .find(|i| text.is_char_boundary(*i))
                .unwrap_or(text.len())
        } else {
            end
        };
        Ok(Slice {
            text: text[start..end].to_string(),
            start,
            end,
            total: text.len(),
        })
    }

    /// Returns the first [`PREVIEW_BYTES`] bytes of a text, cut on a character boundary.
    pub fn preview(text: &str) -> &str {
        &text[..floor_boundary(text, PREVIEW_BYTES)]
    }

    /// Caps `text` at `limit` bytes for inline display.
    ///
    /// A longer text is stored whole and replaced by its first lines (cut at
    /// a line boundary) plus one line naming how many lines and estimated
    /// tokens were omitted, the output id, and how to get the rest (`grep`
    /// over the page, or `read_output` from the byte offset where the shown
    /// part ends).
    pub fn cap(&self, text: &str, limit: usize) -> String {
        if text.len() <= limit {
            return text.to_string();
        }
        let head = cut_lines(text, limit);
        let rest = &text[head.len()..];
        let omitted = rest.trim_start_matches('\n');
        let lines = omitted.lines().count();
        let tokens = omitted.len().div_ceil(3);
        let offset = head.len();
        let id = self.put(text.to_string());
        format!(
            "{head}\n… {lines} lines (~{tokens} tokens) omitted; output stored as {id}; use grep or read_output {{\"id\":\"{id}\",\"offset\":{offset}}}"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stored text reads back in slices with correct offsets.
    #[test]
    fn put_and_read() {
        let s = OutputStore::new();
        let id = s.put("héllo world".to_string());
        let a = s.read(&id, 0, 3).unwrap();
        assert_eq!(a.text, "hé");
        assert_eq!(a.end, 3);
        let b = s.read(&id, a.end, 100).unwrap();
        assert_eq!(b.text, "llo world");
        assert_eq!(b.total, "héllo world".len());
    }

    /// Unknown ids are an error.
    #[test]
    fn unknown_id() {
        assert!(OutputStore::new().read("nope", 0, 10).is_err());
    }

    /// Short texts pass through the cap untouched and are not stored.
    #[test]
    fn cap_keeps_short_text() {
        let s = OutputStore::new();
        assert_eq!(s.cap("a\nb", 10), "a\nb");
        assert!(s.read("out-1", 0, 1).is_err());
    }

    /// A long text is cut at a line boundary, stored whole, and the note
    /// names the omitted lines, the id and the offset to continue from.
    #[test]
    fn cap_cuts_at_line_boundary() {
        let s = OutputStore::new();
        let text = (0..100)
            .map(|i| format!("line {i:03}"))
            .collect::<Vec<_>>()
            .join("\n");
        let shown = s.cap(&text, 45);
        let (head, note) = shown.rsplit_once('\n').unwrap();
        assert_eq!(head.lines().count(), 5);
        assert!(head.ends_with("line 004"), "{head}");
        assert!(note.contains("95 lines"), "{note}");
        assert!(note.contains("output stored as out-1"), "{note}");
        assert!(note.contains("grep or read_output"), "{note}");
        let rest = s.read("out-1", head.len(), 20_000).unwrap();
        assert!(rest.text.trim_start().starts_with("line 005"));
        assert_eq!(rest.total, text.len());
    }

    /// One huge line is cut on a character boundary instead.
    #[test]
    fn cap_cuts_single_long_line() {
        let s = OutputStore::new();
        let shown = s.cap(&"é".repeat(100), 11);
        assert!(shown.starts_with(&"é".repeat(5)));
        assert!(shown.contains("output stored as out-1"));
    }
}
