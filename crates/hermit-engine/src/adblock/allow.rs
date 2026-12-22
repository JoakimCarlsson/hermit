//! The per-site allowlist: sites on which the blocker does nothing.
//!
//! The embedder owns the list and sends the whole of it with the
//! `adblock_allowlist` host message; hermit keeps it in memory only.

use std::collections::HashSet;

/// Returns the lower-case host of an `http(s)`-style URL, without user
/// information, port or trailing dot, or `None` when the text has no host.
#[must_use]
pub fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = if let Some(inner) = authority.strip_prefix('[') {
        inner.split(']').next()?
    } else {
        authority.split(':').next()?
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// Reports whether `host`, as [`host_of`] gives it, is this machine: `localhost`, a name under `.localhost`, or a loopback or unspecified address. Developers run the sites they build there, so the blocker leaves them alone.
#[must_use]
pub fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host.ends_with(".localhost")
        || host == "::1"
        || host == "0.0.0.0"
        || host.strip_prefix("127.").is_some_and(|rest| {
            rest.split('.').count() == 3 && rest.split('.').all(|part| part.parse::<u8>().is_ok())
        })
}

/// Normalises one allowlist entry: a bare host, a `*.host` wildcard or a URL
/// all become a lower-case host. Returns `None` for an empty entry.
#[must_use]
pub fn normalize_site(entry: &str) -> Option<String> {
    let entry = entry.trim();
    if entry.is_empty() {
        return None;
    }
    let entry = entry.trim_start_matches("*.").trim_start_matches('.');
    host_of(entry)
}

/// A set of sites; a host is allowed when it equals an entry or is a
/// subdomain of one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AllowList {
    /// Normalised entries.
    sites: HashSet<String>,
}

impl AllowList {
    /// Builds the list from raw entries; empty and unparsable ones are dropped.
    #[must_use]
    pub fn new<S: AsRef<str>>(entries: &[S]) -> Self {
        Self {
            sites: entries
                .iter()
                .filter_map(|entry| normalize_site(entry.as_ref()))
                .collect(),
        }
    }

    /// Reports whether the list has no entry.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sites.is_empty()
    }

    /// Returns the number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.sites.len()
    }

    /// Reports whether `host` (lower case) is an entry or a subdomain of one.
    #[must_use]
    pub fn matches(&self, host: &str) -> bool {
        if self.sites.is_empty() {
            return false;
        }
        let mut candidate = host;
        loop {
            if self.sites.contains(candidate) {
                return true;
            }
            match candidate.split_once('.') {
                Some((_, parent)) if !parent.is_empty() => candidate = parent,
                _ => return false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Loopback hosts are told from others.
    #[test]
    fn loopback_hosts_are_found() {
        for host in [
            "localhost",
            "a.localhost",
            "127.0.0.1",
            "127.1.2.3",
            "::1",
            "0.0.0.0",
        ] {
            assert!(is_loopback(host), "{host}");
        }
        for host in [
            "example.com",
            "127.0.0.1.example.com",
            "128.0.0.1",
            "localhost.example",
        ] {
            assert!(!is_loopback(host), "{host}");
        }
    }

    /// Hosts are extracted from URLs of every common shape.
    #[test]
    fn host_of_handles_url_shapes() {
        assert_eq!(
            host_of("https://Example.COM/a?b#c").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            host_of("http://u:p@host.test:8080/x").as_deref(),
            Some("host.test")
        );
        assert_eq!(host_of("http://[::1]:80/").as_deref(), Some("::1"));
        assert_eq!(host_of("https://a.b./").as_deref(), Some("a.b"));
        assert_eq!(host_of("example.org").as_deref(), Some("example.org"));
        assert_eq!(host_of("https:///x"), None);
        assert_eq!(host_of(""), None);
    }

    /// Entries are normalised: wildcards, URLs, case and blanks.
    #[test]
    fn entries_are_normalised() {
        assert_eq!(
            normalize_site(" *.Example.com ").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            normalize_site(".example.com").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            normalize_site("https://news.example.com/path").as_deref(),
            Some("news.example.com")
        );
        assert_eq!(normalize_site("   "), None);
    }

    /// A host matches its own entry and subdomains, on label boundaries only.
    #[test]
    fn matching_is_on_label_boundaries() {
        let list = AllowList::new(&["example.com", "Sub.Other.org", "", "https://third.test/x"]);
        assert_eq!(list.len(), 3);
        assert!(list.matches("example.com"));
        assert!(list.matches("www.example.com"));
        assert!(list.matches("a.b.example.com"));
        assert!(!list.matches("notexample.com"));
        assert!(!list.matches("example.com.evil.test"));
        assert!(list.matches("sub.other.org"));
        assert!(list.matches("x.sub.other.org"));
        assert!(!list.matches("other.org"));
        assert!(list.matches("third.test"));
    }

    /// An empty list matches nothing, including the empty host.
    #[test]
    fn empty_list_matches_nothing() {
        let list = AllowList::new::<&str>(&[]);
        assert!(list.is_empty());
        assert!(!list.matches("example.com"));
        assert!(!list.matches(""));
    }
}
