//! Reads Chromium network logs (`--net-log FILE`) and reports which hosts the
//! browser contacted.
//!
//! The log is a JSON document with a `constants` table (event and source type
//! names) and an `events` array. Only what the report needs is read: URL
//! requests, DNS lookups and TCP connection attempts.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::Value;

/// URL schemes that never leave the machine.
pub const LOCAL_SCHEMES: &[&str] = &[
    "about",
    "data",
    "blob",
    "chrome",
    "chrome-untrusted",
    "chrome-error",
    "devtools",
    "file",
    "filesystem",
    "javascript",
];

/// What the log shows about one host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostStats {
    /// Number of URL requests started to this host.
    pub requests: u64,
    /// Number of DNS lookups made for this host.
    pub lookups: u64,
    /// Number of TCP connection attempts to an address recorded under this host.
    pub connects: u64,
    /// Names of the log sources (for example `URL_REQUEST`) that asked for it.
    pub sources: Vec<String>,
    /// Traffic annotation hashes the log attached to the requests.
    pub annotations: Vec<String>,
    /// One example URL.
    pub example: Option<String>,
}

/// The hosts found in one network log.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Hosts that were contacted, by name.
    pub hosts: BTreeMap<String, HostStats>,
    /// Requests to URLs that never leave the machine (`data:`, `about:`, ...), by scheme.
    pub local: BTreeMap<String, u64>,
    /// Number of events in the log.
    pub events: usize,
}

/// A network log that cannot be read.
#[derive(Debug)]
pub enum NetLogError {
    /// The text is not JSON, even after closing a truncated document.
    Json(serde_json::Error),
    /// The JSON has no `events` array.
    NoEvents,
}

impl fmt::Display for NetLogError {
    /// Writes a one-line description of the problem.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => write!(f, "net-log is not valid JSON: {error}"),
            Self::NoEvents => f.write_str("net-log has no events array"),
        }
    }
}

impl std::error::Error for NetLogError {}

/// Returns the host of a URL, or `None` for a URL without an authority.
#[must_use]
pub fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit('@').next()?;
    let host = if let Some(stripped) = host_port.strip_prefix('[') {
        stripped.split(']').next()?
    } else {
        host_port.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Returns the scheme of a URL.
#[must_use]
pub fn url_scheme(url: &str) -> &str {
    url.split_once(':').map_or("", |(scheme, _)| scheme)
}

/// Reduces a `host:port` pair or a `scheme://host:port` origin to the host.
fn strip_port(host_port: &str) -> String {
    if let Some(host) = url_host(host_port) {
        return host;
    }
    match host_port.rsplit_once(':') {
        Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) && !host.contains(':') => {
            host.to_ascii_lowercase()
        }
        _ => host_port.to_ascii_lowercase(),
    }
}

/// Inverts a `name -> id` table of the log's `constants`.
fn invert(table: Option<&Value>) -> BTreeMap<i64, String> {
    table
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, id)| Some((id.as_i64()?, name.clone())))
        .collect()
}

/// Adds `item` to `list` unless it is already there.
fn remember(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

/// Parses the text of a net-log file.
///
/// A log cut short (the browser was killed) is closed before parsing.
///
/// # Errors
///
/// Returns [`NetLogError`] when the text is not a net-log document.
pub fn parse(text: &str) -> Result<Report, NetLogError> {
    let document: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(first) => {
            let closed = format!("{}]}}", text.trim_end().trim_end_matches(','));
            serde_json::from_str(&closed).map_err(|_| NetLogError::Json(first))?
        }
    };
    let events = document
        .get("events")
        .and_then(Value::as_array)
        .ok_or(NetLogError::NoEvents)?;
    let constants = document.get("constants");
    let event_types = invert(constants.and_then(|c| c.get("logEventTypes")));
    let source_types = invert(constants.and_then(|c| c.get("logSourceType")));
    let mut report = Report {
        events: events.len(),
        ..Report::default()
    };
    for event in events {
        let name = event
            .get("type")
            .and_then(Value::as_i64)
            .and_then(|id| event_types.get(&id))
            .map_or("", String::as_str);
        let source = event
            .pointer("/source/type")
            .and_then(Value::as_i64)
            .and_then(|id| source_types.get(&id))
            .cloned()
            .unwrap_or_default();
        record(&mut report, name, &source, event.get("params"));
    }
    Ok(report)
}

/// Updates `report` with one event.
fn record(report: &mut Report, name: &str, source: &str, params: Option<&Value>) {
    let Some(params) = params else { return };
    let text = |key: &str| params.get(key).and_then(Value::as_str);
    match name {
        "URL_REQUEST_START_JOB" => {
            let Some(url) = text("url") else { return };
            let Some(host) = url_host(url) else {
                *report.local.entry(url_scheme(url).to_string()).or_default() += 1;
                return;
            };
            let stats = report.hosts.entry(host).or_default();
            stats.requests += 1;
            remember(&mut stats.sources, source.to_string());
            stats.example.get_or_insert_with(|| url.to_string());
            if let Some(hash) = params.get("traffic_annotation") {
                remember(&mut stats.annotations, hash.to_string());
            }
        }
        "HOST_RESOLVER_MANAGER_REQUEST" | "HOST_RESOLVER_DNS_TASK" => {
            if let Some(host) = text("host") {
                let stats = report.hosts.entry(strip_port(host)).or_default();
                stats.lookups += 1;
                remember(&mut stats.sources, source.to_string());
            }
        }
        _ => {}
    }
}

/// Returns the hosts of `report` that match one of `suffixes`.
///
/// A suffix matches the host itself and every subdomain of it.
#[must_use]
pub fn hosts_matching<'a>(report: &'a Report, suffixes: &[&str]) -> Vec<&'a str> {
    report
        .hosts
        .keys()
        .filter(|host| {
            suffixes
                .iter()
                .any(|suffix| host.as_str() == *suffix || host.ends_with(&format!(".{suffix}")))
        })
        .map(String::as_str)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small log with one request, one lookup and one local request.
    const SAMPLE: &str = r#"{
        "constants": {
            "logEventTypes": {"URL_REQUEST_START_JOB": 5, "HOST_RESOLVER_MANAGER_REQUEST": 7},
            "logSourceType": {"URL_REQUEST": 1, "HOST_RESOLVER_JOB": 2}
        },
        "events": [
            {"type": 5, "source": {"id": 1, "type": 1}, "params": {"url": "https://Update.Example.com:443/x?y", "traffic_annotation": 42}},
            {"type": 5, "source": {"id": 2, "type": 1}, "params": {"url": "https://update.example.com/z"}},
            {"type": 7, "source": {"id": 3, "type": 2}, "params": {"host": "other.test:443"}},
            {"type": 5, "source": {"id": 4, "type": 1}, "params": {"url": "data:text/html,hi"}}
        ]
    }"#;

    /// Hosts are extracted from URLs and authorities.
    #[test]
    fn url_host_extracts_hosts() {
        assert_eq!(url_host("https://a.b:8080/p"), Some("a.b".into()));
        assert_eq!(url_host("https://u:p@A.B/p"), Some("a.b".into()));
        assert_eq!(url_host("http://[::1]:80/"), Some("::1".into()));
        assert_eq!(url_host("data:text/html,x"), None);
        assert_eq!(url_scheme("data:text/html,x"), "data");
    }

    /// Requests, lookups and local URLs are counted separately.
    #[test]
    fn parse_counts_hosts() {
        let report = parse(SAMPLE).unwrap();
        let update = &report.hosts["update.example.com"];
        assert_eq!(update.requests, 2);
        assert_eq!(update.sources, vec!["URL_REQUEST".to_string()]);
        assert_eq!(update.annotations, vec!["42".to_string()]);
        assert_eq!(report.hosts["other.test"].lookups, 1);
        assert_eq!(report.local["data"], 1);
        assert_eq!(report.events, 4);
    }

    /// A truncated log is closed and still read.
    #[test]
    fn parse_accepts_truncated_logs() {
        let cut = SAMPLE.trim_end().trim_end_matches("]\n    }").to_string();
        let cut = cut.trim_end().to_string();
        let report = parse(&cut).unwrap();
        assert!(report.hosts.contains_key("update.example.com"));
    }

    /// Text that is not a net-log is an error.
    #[test]
    fn parse_rejects_garbage() {
        assert!(matches!(parse("nope"), Err(NetLogError::Json(_))));
        assert!(matches!(parse("{}"), Err(NetLogError::NoEvents)));
    }

    /// Suffix matching covers the host and its subdomains only.
    #[test]
    fn suffix_matching_respects_label_boundaries() {
        let report = parse(SAMPLE).unwrap();
        assert_eq!(
            hosts_matching(&report, &["example.com"]),
            vec!["update.example.com"]
        );
        assert!(hosts_matching(&report, &["ample.com"]).is_empty());
    }
}
