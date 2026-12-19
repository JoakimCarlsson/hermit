//! Stable element refs (`e1`, `e2`, ...) keyed on document, frame and DOM node.

use std::collections::HashMap;

use crate::error::{Error, Result};

/// Identity of a DOM node: loader (document), frame and backend node id.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct NodeKey {
    /// Loader id of the document the node lives in.
    pub loader: String,
    /// Frame the node belongs to.
    pub frame: String,
    /// Backend DOM node id (negative for synthetic nodes without one).
    pub backend: i64,
}

/// What the table remembers about a ref, used to recover it when stale.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefEntry {
    /// Current node identity of the ref.
    pub key: NodeKey,
    /// Role of the node when last seen.
    pub role: String,
    /// Accessible name of the node when last seen.
    pub name: String,
    /// Position among nodes with the same role and name, in tree order.
    pub ordinal: usize,
}

/// Table mapping node identities to ref numbers.
#[derive(Debug, Default)]
pub struct RefTable {
    /// Ref number by node identity.
    by_key: HashMap<NodeKey, u32>,
    /// Entry by ref number.
    entries: HashMap<u32, RefEntry>,
    /// Last ref number handed out.
    last: u32,
    /// Loader id of the main frame the table belongs to.
    main_loader: Option<String>,
}

impl RefTable {
    /// Creates an empty table.
    pub fn new() -> Self {
        Self::default()
    }

    /// Tells the table which document the main frame currently shows.
    ///
    /// A different loader id means the main frame navigated: all refs are
    /// dropped and numbering restarts at `e1`. Returns whether a reset
    /// happened.
    pub fn sync_main_loader(&mut self, loader: &str) -> bool {
        if self.main_loader.as_deref() == Some(loader) {
            return false;
        }
        let had_refs = self.main_loader.is_some();
        self.by_key.clear();
        self.entries.clear();
        self.last = 0;
        self.main_loader = Some(loader.to_string());
        had_refs
    }

    /// Whether the table belongs to a different main document than `loader`.
    pub fn is_other_document(&self, loader: &str) -> bool {
        self.main_loader.as_deref().is_some_and(|m| m != loader)
    }

    /// Returns the ref of a node, allocating a new one when unseen, and
    /// refreshes the recovery data (role, name, ordinal).
    pub fn assign(&mut self, key: NodeKey, role: &str, name: &str, ordinal: usize) -> u32 {
        let n = match self.by_key.get(&key) {
            Some(n) => *n,
            None => {
                self.last += 1;
                self.by_key.insert(key.clone(), self.last);
                self.last
            }
        };
        self.entries.insert(
            n,
            RefEntry {
                key,
                role: role.to_string(),
                name: name.to_string(),
                ordinal,
            },
        );
        n
    }

    /// Looks up what is known about a ref.
    pub fn entry(&self, n: u32) -> Option<&RefEntry> {
        self.entries.get(&n)
    }

    /// Points an existing ref at a replacement node, keeping its number.
    pub fn rebind(&mut self, n: u32, entry: RefEntry) {
        if let Some(old) = self.entries.get(&n) {
            let old_key = old.key.clone();
            if self.by_key.get(&old_key) == Some(&n) {
                self.by_key.remove(&old_key);
            }
        }
        self.by_key.entry(entry.key.clone()).or_insert(n);
        self.entries.insert(n, entry);
    }
}

/// Formats a ref number as its textual form, `e<n>`.
pub fn format_ref(n: u32) -> String {
    format!("e{n}")
}

/// Parses `e12`, `@e12` or `[ref=e12]` into `12`.
///
/// # Errors
/// Returns [`Error::BadRef`] when the text is not a ref.
pub fn parse_ref(text: &str) -> Result<u32> {
    let t = text.trim();
    let t = t.strip_prefix('[').unwrap_or(t);
    let t = t.strip_suffix(']').unwrap_or(t);
    let t = t.strip_prefix("ref=").unwrap_or(t);
    let t = t.strip_prefix('@').unwrap_or(t);
    let digits = t
        .strip_prefix('e')
        .ok_or_else(|| Error::BadRef(text.to_string()))?;
    digits
        .parse::<u32>()
        .map_err(|_| Error::BadRef(text.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a key for tests.
    fn key(loader: &str, backend: i64) -> NodeKey {
        NodeKey {
            loader: loader.into(),
            frame: "f".into(),
            backend,
        }
    }

    /// The same node keeps its ref and new nodes count up.
    #[test]
    fn assign_is_stable() {
        let mut t = RefTable::new();
        t.sync_main_loader("L1");
        let a = t.assign(key("L1", 5), "button", "Go", 0);
        let b = t.assign(key("L1", 9), "link", "Home", 0);
        assert_eq!((a, b), (1, 2));
        assert_eq!(t.assign(key("L1", 5), "button", "Go!", 0), 1);
        assert_eq!(t.entry(1).map(|e| e.name.as_str()), Some("Go!"));
    }

    /// A new main loader resets numbering.
    #[test]
    fn loader_change_resets() {
        let mut t = RefTable::new();
        t.sync_main_loader("L1");
        t.assign(key("L1", 5), "button", "Go", 0);
        assert!(t.sync_main_loader("L2"));
        assert!(t.entry(1).is_none());
        assert_eq!(t.assign(key("L2", 5), "button", "Go", 0), 1);
    }

    /// Rebinding keeps the number but swaps the node.
    #[test]
    fn rebind_keeps_number() {
        let mut t = RefTable::new();
        t.sync_main_loader("L1");
        let a = t.assign(key("L1", 5), "button", "Go", 0);
        let entry = RefEntry {
            key: key("L1", 77),
            role: "button".into(),
            name: "Go".into(),
            ordinal: 0,
        };
        t.rebind(a, entry);
        assert_eq!(t.assign(key("L1", 77), "button", "Go", 0), a);
    }

    /// Ref text parsing accepts the usual spellings.
    #[test]
    fn parse_forms() {
        assert_eq!(parse_ref("e12").unwrap(), 12);
        assert_eq!(parse_ref("@e3").unwrap(), 3);
        assert_eq!(parse_ref("[ref=e7]").unwrap(), 7);
        assert!(parse_ref("12").is_err());
        assert!(parse_ref("ex").is_err());
    }
}
