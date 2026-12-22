//! How the recorded requests and console messages are filtered and told to an
//! agent: pure functions that need no page.

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use crate::console::Line;

/// The most characters of a response body that are given back.
pub(crate) const MOST_BODY: usize = 8000;

/// The most characters of a request body that are given back.
pub(crate) const MOST_REQUEST_BODY: usize = 4000;

/// The most frames of a call stack that are kept.
const MOST_FRAMES: usize = 12;

/// The names of headers whose values are replaced.
const SECRET_HEADERS: [&str; 7] = [
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "set-cookie2",
    "x-api-key",
    "x-auth-token",
];

/// The console levels an agent may ask for.
pub(crate) const LEVELS: [&str; 5] = ["error", "warning", "info", "log", "debug"];

/// The resource types an agent may filter requests by, as the browser names
/// them, in lower case.
pub(crate) const TYPES: [&str; 14] = [
    "document",
    "stylesheet",
    "image",
    "media",
    "font",
    "script",
    "xhr",
    "fetch",
    "websocket",
    "eventsource",
    "manifest",
    "ping",
    "preflight",
    "other",
];

/// One request the network recorder kept.
#[derive(Clone, Debug)]
pub(crate) struct NetEntry {
    /// The number the agent uses to ask for it.
    pub id: u64,
    /// The browser's id for the request.
    pub request_id: String,
    /// The HTTP method.
    pub method: String,
    /// The address.
    pub url: String,
    /// The resource type, such as `Document` or `XHR`.
    pub kind: String,
    /// The HTTP status, once answered.
    pub status: Option<i64>,
    /// Why it failed, when it did.
    pub failure: Option<String>,
    /// The headers sent, as a JSON object.
    pub request_headers: Value,
    /// The headers received, as a JSON object.
    pub response_headers: Value,
    /// The response's media type.
    pub mime_type: String,
    /// The bytes that came over the network, once finished.
    pub size: Option<f64>,
    /// When it was sent, in the browser's seconds.
    pub started: f64,
    /// When it finished, in the browser's seconds.
    pub finished: Option<f64>,
    /// The browser's timing of the response, in milliseconds from its request
    /// time.
    pub timing: Option<Value>,
    /// Whether the cache answered.
    pub cached: bool,
    /// When it finished or failed, in milliseconds since the epoch.
    pub ended_at: Option<u64>,
    /// The response body as text, once read and while kept.
    pub body: Option<String>,
    /// Why there is no body when the reason is known; empty otherwise.
    pub body_note: String,
    /// What was sent with the request, cut short; nothing when nothing was
    /// sent.
    pub request_body: Option<String>,
}

/// The milliseconds since the epoch, now.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// The console level a protocol type or log level stands for.
pub(crate) fn level_of(kind: &str) -> &'static str {
    match kind {
        "error" | "assert" => "error",
        "warning" | "warn" => "warning",
        "info" => "info",
        "debug" | "verbose" | "trace" => "debug",
        _ => "log",
    }
}

/// Parses what an agent gave as `level`: levels separated by commas, nothing
/// or an empty text for all.
///
/// # Errors
///
/// Why the value is not a list of levels.
pub(crate) fn parse_levels(level: &Value) -> Result<Option<HashSet<String>>, String> {
    let text = match level {
        Value::Null => return Ok(None),
        Value::String(text) if text.is_empty() => return Ok(None),
        Value::String(text) => text,
        _ => {
            return Err(format!("give level as text: some of {}", LEVELS.join(", ")));
        }
    };
    let mut wanted = HashSet::new();
    for part in text.split(',') {
        let name = part.trim().to_lowercase();
        if !LEVELS.contains(&name.as_str()) && name != "warn" {
            return Err(format!(
                "unknown level \"{}\"; use some of {}",
                part.trim(),
                LEVELS.join(", ")
            ));
        }
        wanted.insert(level_of(&name).to_string());
    }
    Ok(Some(wanted))
}

/// Parses what an agent gave as `type`: resource types separated by commas,
/// nothing or an empty text for all.
///
/// # Errors
///
/// Why the value is not a list of resource types.
pub(crate) fn parse_types(kind: &Value) -> Result<Option<HashSet<String>>, String> {
    let text = match kind {
        Value::Null => return Ok(None),
        Value::String(text) if text.is_empty() => return Ok(None),
        Value::String(text) => text,
        _ => return Err(format!("give type as text: some of {}", TYPES.join(", "))),
    };
    let mut wanted = HashSet::new();
    for part in text.split(',') {
        let name = part.trim().to_lowercase();
        if !TYPES.contains(&name.as_str()) {
            return Err(format!(
                "unknown type \"{}\"; use some of {}",
                part.trim(),
                TYPES.join(", ")
            ));
        }
        wanted.insert(name);
    }
    Ok(Some(wanted))
}

/// Whether a request is of one of the `types` wanted, or of any when there
/// are none.
pub(crate) fn of_type(entry: &NetEntry, types: Option<&HashSet<String>>) -> bool {
    types.is_none_or(|types| {
        let kind = if entry.kind.is_empty() {
            "other".to_string()
        } else {
            entry.kind.to_lowercase()
        };
        types.contains(&kind)
    })
}

/// Whether `url` matches `pattern`: with `*` in it, a wildcard pattern over
/// the whole address, where `*` stands for any run of characters; otherwise,
/// text the address contains. Case does not matter.
pub(crate) fn url_matches(url: &str, pattern: &str) -> bool {
    let wanted = pattern.trim().to_lowercase();
    let address = url.to_lowercase();
    if !wanted.contains('*') {
        return address.contains(&wanted);
    }
    let parts: Vec<&str> = wanted.split('*').collect();
    let (first, last) = (parts[0], parts[parts.len() - 1]);
    if address.len() < first.len() + last.len()
        || !address.starts_with(first)
        || !address.ends_with(last)
    {
        return false;
    }
    let mut rest = &address[first.len()..address.len() - last.len()];
    for middle in &parts[1..parts.len() - 1] {
        match rest.find(middle) {
            Some(at) => rest = &rest[at + middle.len()..],
            None => return false,
        }
    }
    true
}

/// A whole number of a JSON value, also when it is written with a fraction of
/// zero or as text such as `"3"` or `"#3"`.
pub(crate) fn whole_number(value: &Value) -> Option<i64> {
    match value {
        Value::String(text) => text.trim().trim_start_matches('#').parse().ok(),
        other => other.as_i64().or_else(|| {
            other
                .as_f64()
                .filter(|number| number.fract() == 0.0)
                .map(|number| number as i64)
        }),
    }
}

/// A whole number of a JSON value, as the protocol writes line and column
/// numbers.
fn whole(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value
        .as_i64()
        .or_else(|| value.as_f64().map(|number| number as i64))
}

/// A call stack of the protocol as lines: one `at function
/// (address:line:column)` to a line, at most twelve, or empty.
pub(crate) fn stack_text(trace: &Value) -> String {
    let Some(frames) = trace.get("callFrames").and_then(Value::as_array) else {
        return String::new();
    };
    frames
        .iter()
        .take(MOST_FRAMES)
        .map(|frame| {
            let name = frame
                .get("functionName")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or("(anonymous)");
            let url = frame
                .get("url")
                .and_then(Value::as_str)
                .filter(|url| !url.is_empty())
                .unwrap_or("<anonymous>");
            let line = whole(frame.get("lineNumber")).unwrap_or(0) + 1;
            let column = whole(frame.get("columnNumber")).unwrap_or(0) + 1;
            format!("at {name} ({url}:{line}:{column})")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Where a protocol call stack or location points, as
/// `address:line:column`; empty without an address, and only the address
/// without a line. Lines and columns count from 0.
pub(crate) fn source_text(url: &str, line: Option<i64>, column: Option<i64>) -> String {
    if url.is_empty() {
        return String::new();
    }
    match line {
        None => url.to_string(),
        Some(line) => format!("{url}:{}:{}", line + 1, column.unwrap_or(0) + 1),
    }
}

/// A clock time with milliseconds, in UTC, such as `12:04:05.120`, of `at_ms`
/// milliseconds since the epoch.
pub(crate) fn clock(at_ms: u64) -> String {
    let seconds = (at_ms / 1000) % 86_400;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        at_ms % 1000
    )
}

/// One console line as an agent reads it: its number, time, level, text and
/// source, then its stack indented.
pub(crate) fn console_line(entry: &Line) -> String {
    let uncaught = if entry.uncaught { "Uncaught " } else { "" };
    let place = if entry.place.is_empty() {
        String::new()
    } else {
        format!(" ({})", entry.place)
    };
    let head = format!(
        "#{} {} [{}] {uncaught}{}{place}",
        entry.seq,
        clock(entry.at_ms),
        entry.level,
        entry.text
    );
    if entry.stack.is_empty() {
        return head;
    }
    let frames: Vec<String> = entry
        .stack
        .split('\n')
        .map(|frame| format!("    {frame}"))
        .collect();
    format!("{head}\n{}", frames.join("\n"))
}

/// Whether a request is what `filter` asks for: a status class such as `4xx`,
/// an exact status, `failed`, or text in the address or the method.
pub(crate) fn matches(entry: &NetEntry, filter: &str) -> bool {
    let wanted = filter.trim().to_lowercase();
    if wanted.is_empty() {
        return true;
    }
    let bytes = wanted.as_bytes();
    let class = bytes.len() == 3 && (b'1'..=b'5').contains(&bytes[0]);
    if class && wanted.ends_with("xx") {
        return entry
            .status
            .is_some_and(|status| status.to_string().as_bytes()[0] == bytes[0]);
    }
    if wanted == "failed" {
        return entry.failure.is_some();
    }
    if class
        && bytes.iter().all(u8::is_ascii_digit)
        && entry
            .status
            .is_some_and(|status| status.to_string() == wanted)
    {
        return true;
    }
    entry.url.to_lowercase().contains(&wanted) || entry.method.to_lowercase() == wanted
}

/// One request as a line, starting with the number to ask for it by.
pub(crate) fn line(entry: &NetEntry) -> String {
    let outcome = match (&entry.failure, entry.status) {
        (Some(failure), _) => format!("failed: {failure}"),
        (None, Some(status)) => status.to_string(),
        (None, None) => "pending".to_string(),
    };
    let kind = if entry.kind.is_empty() {
        String::new()
    } else {
        format!(" ({})", entry.kind.to_lowercase())
    };
    format!(
        "#{} {} {} -> {outcome}{kind}",
        entry.id, entry.method, entry.url
    )
}

/// Headers with the values of secret ones replaced: a copy that holds no
/// credentials.
pub(crate) fn redact_headers(headers: &Value) -> Value {
    let mut safe = Map::new();
    if let Some(headers) = headers.as_object() {
        for (name, value) in headers {
            let secret = SECRET_HEADERS.contains(&name.to_lowercase().as_str());
            safe.insert(
                name.clone(),
                if secret {
                    Value::String("[redacted]".to_string())
                } else {
                    value.clone()
                },
            );
        }
    }
    Value::Object(safe)
}

/// Whether a media type is text a body can be shown for.
pub(crate) fn text_like(mime: &str) -> bool {
    let lower = mime.to_lowercase();
    let kind = lower.split(';').next().unwrap_or_default().trim();
    kind.starts_with("text/")
        || [
            "json",
            "xml",
            "javascript",
            "ecmascript",
            "x-www-form-urlencoded",
            "graphql",
            "svg",
        ]
        .iter()
        .any(|word| kind.contains(word))
}

/// A number of the browser's timing, when it is one.
fn timing_number(timing: &Value, name: &str) -> Option<f64> {
    timing.get(name).and_then(Value::as_f64)
}

/// The milliseconds between two timing fields, when both are set.
fn span(timing: &Value, start: &str, end: &str) -> Option<i64> {
    let (start, end) = (timing_number(timing, start)?, timing_number(timing, end)?);
    (start >= 0.0 && end >= 0.0).then(|| (end - start).round() as i64)
}

/// How long a request took and where the time went; `unknown` while nothing
/// is known.
pub(crate) fn timing_text(entry: &NetEntry) -> String {
    let mut parts = Vec::new();
    if let Some(finished) = entry.finished {
        parts.push(format!(
            "total {} ms",
            ((finished - entry.started) * 1000.0).round() as i64
        ));
    }
    if let Some(timing) = &entry.timing {
        let send_end = timing_number(timing, "sendEnd");
        let headers_end = timing_number(timing, "receiveHeadersEnd");
        if let (Some(send_end), Some(headers_end)) = (send_end, headers_end)
            && headers_end >= 0.0
        {
            parts.push(format!(
                "waiting for the first byte {} ms",
                (headers_end - send_end).round() as i64
            ));
            if let Some(took) = span(timing, "connectStart", "connectEnd") {
                parts.push(format!("connecting {took} ms"));
            }
            if let Some(took) = span(timing, "dnsStart", "dnsEnd") {
                parts.push(format!("dns {took} ms"));
            }
        }
    }
    if parts.is_empty() {
        "unknown".to_string()
    } else {
        parts.join(", ")
    }
}

/// `value` as JSON text indented by one space per level, nested to `depth`
/// levels already.
fn pretty_at(value: &Value, depth: usize) -> String {
    let inner = " ".repeat(depth + 1);
    let outer = " ".repeat(depth);
    match value {
        Value::Object(map) if !map.is_empty() => {
            let members: Vec<String> = map
                .iter()
                .map(|(name, member)| {
                    format!(
                        "{inner}{}: {}",
                        Value::String(name.clone()),
                        pretty_at(member, depth + 1)
                    )
                })
                .collect();
            format!("{{\n{}\n{outer}}}", members.join(",\n"))
        }
        Value::Array(items) if !items.is_empty() => {
            let members: Vec<String> = items
                .iter()
                .map(|member| format!("{inner}{}", pretty_at(member, depth + 1)))
                .collect();
            format!("[\n{}\n{outer}]", members.join(",\n"))
        }
        other => other.to_string(),
    }
}

/// Text cut to at most `most` characters, with a note of how many more there
/// were where it was cut.
pub(crate) fn cut_text(text: &str, most: usize) -> String {
    let total = text.chars().count();
    if total <= most {
        return text.to_string();
    }
    let kept: String = text.chars().take(most).collect();
    format!("{kept}\n[cut: {} more characters]", total - most)
}

/// One request in full; `body` is what to say of the response body: its text,
/// or why there is none.
pub(crate) fn detail(entry: &NetEntry, body: &str) -> String {
    let mime = if entry.mime_type.is_empty() {
        String::new()
    } else {
        format!(", {}", entry.mime_type)
    };
    let cached = if entry.cached { " (from cache)" } else { "" };
    let size = entry
        .size
        .map_or_else(|| "unknown".to_string(), |size| format!("{size} bytes"));
    let kind = if entry.kind.is_empty() {
        "unknown"
    } else {
        &entry.kind
    };
    [
        line(entry),
        format!("Type: {kind}{mime}{cached}"),
        format!("Size on the wire: {size}"),
        format!("Timing: {}", timing_text(entry)),
        format!(
            "Request headers (secrets redacted; the browser may add some it does not report):\n{}",
            pretty_at(&redact_headers(&entry.request_headers), 0)
        ),
        format!(
            "Response headers (secrets redacted):\n{}",
            pretty_at(&redact_headers(&entry.response_headers), 0)
        ),
        format!(
            "Request body:\n{}",
            entry.request_body.as_deref().unwrap_or("(none)")
        ),
        format!("Response body:\n{body}"),
    ]
    .join("\n")
}

/// The bytes of standard base64 text, ignoring padding and white space; empty
/// when the text is not base64.
pub(crate) fn decode_base64(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut bits = 0u32;
    let mut count = 0u32;
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' | b'\n' | b'\r' | b' ' => continue,
            _ => return Vec::new(),
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// A request with the fields a test cares about.
    fn entry(status: Option<i64>) -> NetEntry {
        NetEntry {
            id: 3,
            request_id: "r".into(),
            method: "GET".into(),
            url: "https://a.test/api/items".into(),
            kind: "XHR".into(),
            status,
            failure: None,
            request_headers: json!({"Accept": "*/*", "Cookie": "s=1"}),
            response_headers: json!({}),
            mime_type: "application/json".into(),
            size: Some(12.0),
            started: 1.0,
            finished: Some(1.25),
            timing: None,
            cached: false,
            ended_at: Some(1),
            body: None,
            body_note: String::new(),
            request_body: None,
        }
    }

    /// Wildcards match the whole address; plain text matches a part of it.
    #[test]
    fn addresses_match_patterns() {
        assert!(url_matches("https://a.test/api/items", "/API/"));
        assert!(url_matches("https://a.test/api/items", "*://*/api/*"));
        assert!(!url_matches("https://a.test/api/items", "*/api"));
        assert!(!url_matches("ab", "ab*b"));
    }

    /// Filters read status classes, exact statuses, failures and text.
    #[test]
    fn filters_pick_requests() {
        let ok = entry(Some(404));
        assert!(matches(&ok, "4xx") && matches(&ok, "404") && matches(&ok, "get"));
        assert!(!matches(&ok, "5xx") && !matches(&ok, "failed"));
        assert!(matches(&ok, "API"));
    }

    /// Levels and types parse, and unknown ones say what is allowed.
    #[test]
    fn levels_and_types_parse() {
        assert!(
            parse_levels(&json!("warn, error"))
                .unwrap()
                .unwrap()
                .contains("warning")
        );
        assert!(
            parse_levels(&json!("loud"))
                .unwrap_err()
                .contains("use some of")
        );
        assert!(
            parse_types(&json!("XHR,fetch"))
                .unwrap()
                .unwrap()
                .contains("xhr")
        );
        assert!(parse_types(&json!(4)).is_err());
    }

    /// The clock reads UTC with milliseconds.
    #[test]
    fn clock_is_utc() {
        assert_eq!(clock(45_845_120), "12:44:05.120");
    }

    /// Secret headers are redacted and the detail indents by one space.
    #[test]
    fn detail_redacts_secrets() {
        let text = detail(&entry(Some(200)), "ok");
        assert!(text.contains("\"Cookie\": \"[redacted]\""));
        assert!(text.contains("\n \"Accept\""));
        assert!(text.contains("Timing: total 250 ms"));
        assert!(text.ends_with("Response body:\nok"));
    }

    /// Stack frames are written with one-based lines and columns.
    #[test]
    fn stacks_are_written() {
        let trace = json!({"callFrames": [{"functionName": "", "url": "u.js", "lineNumber": 1, "columnNumber": 4}]});
        assert_eq!(stack_text(&trace), "at (anonymous) (u.js:2:5)");
        assert_eq!(source_text("u.js", Some(1), None), "u.js:2:1");
    }

    /// Numbers are read from numbers and from text, base64 is decoded.
    #[test]
    fn numbers_and_base64_are_read() {
        assert_eq!(whole_number(&json!("#4")), Some(4));
        assert_eq!(whole_number(&json!(5.0)), Some(5));
        assert_eq!(whole_number(&json!(5.5)), None);
        assert_eq!(decode_base64("aGVsbG8="), b"hello");
    }
}
