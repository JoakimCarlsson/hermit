//! The console view: what pages wrote to their console, for the `console`
//! tool.
//!
//! Each page keeps the latest messages in a bounded buffer, numbered for the
//! page and never reused, so an agent can poll with the cursor an earlier
//! answer ended with.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::answer::Caller;
use crate::cdp::lock;
use crate::error::{Error, Result};
use crate::ext::Body;
use crate::netview::{self, now_ms};
use crate::page::Page;
use crate::tools::{ToolDef, ToolSet};

/// The most lines kept for a page.
const KEPT: usize = 500;

/// The most lines one answer holds.
const MOST_LINES: usize = 200;

/// One line of a console.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Line {
    /// Its number, counting up from 1 for the page and never reused; zero
    /// until the console keeps it.
    pub seq: u64,
    /// When it was written, in milliseconds since the epoch.
    pub at_ms: u64,
    /// How serious it is: `error`, `warning`, `info`, `log` or `debug`.
    pub level: String,
    /// What it says.
    pub text: String,
    /// Where it came from, as `address:line:column`, or nothing.
    pub place: String,
    /// The call stack, one frame to a line, for uncaught exceptions, errors
    /// and traces; empty otherwise.
    pub stack: String,
    /// Whether it is an exception nothing caught.
    pub uncaught: bool,
}

impl Line {
    /// A line of `level` that says `text`, without a place, a stack or a
    /// number.
    fn new(level: &str, text: String) -> Self {
        Self {
            seq: 0,
            at_ms: 0,
            level: level.to_string(),
            text,
            place: String::new(),
            stack: String::new(),
            uncaught: false,
        }
    }
}

/// The lines a page's console holds and the number the last one got.
#[derive(Default)]
struct Log {
    /// The lines, oldest first.
    lines: VecDeque<Line>,
    /// The number the last line got.
    last: u64,
}

/// What is remembered about one page: its console messages.
#[derive(Default)]
pub(crate) struct State {
    /// The page's console.
    log: Mutex<Log>,
}

impl State {
    /// Keeps `line`, numbered and timed, forgetting the oldest when there
    /// are too many.
    fn keep(&self, mut line: Line) {
        let mut log = lock(&self.log);
        log.last += 1;
        line.seq = log.last;
        line.at_ms = now_ms();
        log.lines.push_back(line);
        while log.lines.len() > KEPT {
            log.lines.pop_front();
        }
    }

    /// Notes an event of the page's protocol when it is a console message,
    /// an uncaught exception or a log entry.
    fn heard(&self, method: &str, params: &Value) {
        let line = match method {
            "Runtime.consoleAPICalled" => api_call(params),
            "Runtime.exceptionThrown" => exception(params),
            "Log.entryAdded" => log_entry(params),
            _ => return,
        };
        self.keep(line);
    }

    /// The lines numbered above `since`, of the `levels` wanted (all when
    /// none), among the latest 200 kept, oldest first, and the cursor: the
    /// number the last line got. With `clear` the lines are forgotten after
    /// reading.
    fn since(&self, since: u64, levels: Option<&HashSet<String>>, clear: bool) -> (Vec<Line>, u64) {
        let mut log = lock(&self.log);
        let skip = log.lines.len().saturating_sub(MOST_LINES);
        let shown = log
            .lines
            .iter()
            .skip(skip)
            .filter(|line| {
                line.seq > since && levels.is_none_or(|levels| levels.contains(&line.level))
            })
            .cloned()
            .collect();
        if clear {
            log.lines.clear();
        }
        (shown, log.last)
    }
}

/// What a console argument of the protocol says: its string, its value as
/// JSON, or its description.
fn said(argument: &Value) -> String {
    match argument.get("value") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) | None => argument
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        Some(other) => other.to_string(),
    }
}

/// The first frame of a call stack: its address, and its line and column
/// counted from 0.
fn first_frame(trace: &Value) -> (String, Option<i64>, Option<i64>) {
    let frame = trace.pointer("/callFrames/0");
    let url = frame
        .and_then(|frame| frame.get("url"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let number = |name: &str| {
        frame
            .and_then(|frame| frame.get(name))
            .and_then(Value::as_i64)
    };
    (
        url.to_string(),
        number("lineNumber"),
        number("columnNumber"),
    )
}

/// Where the first frame of a call stack is, as `address:line:column`, or
/// nothing.
fn first_place(trace: &Value) -> String {
    let (url, line, column) = first_frame(trace);
    netview::source_text(&url, line, column)
}

/// The line a `Runtime.consoleAPICalled` event stands for.
fn api_call(params: &Value) -> Line {
    let kind = params.get("type").and_then(Value::as_str).unwrap_or("log");
    let text = params
        .get("args")
        .and_then(Value::as_array)
        .map(|arguments| arguments.iter().map(said).collect::<Vec<_>>().join(" "))
        .unwrap_or_default();
    let trace = params.get("stackTrace").unwrap_or(&Value::Null);
    let level = netview::level_of(kind);
    let mut line = Line::new(level, text);
    line.place = first_place(trace);
    if level == "error" || kind == "trace" {
        line.stack = netview::stack_text(trace);
    }
    line
}

/// The line a `Runtime.exceptionThrown` event stands for.
fn exception(params: &Value) -> Line {
    let details = params.get("exceptionDetails").unwrap_or(&Value::Null);
    let description = details
        .pointer("/exception/description")
        .or_else(|| details.get("text"))
        .and_then(Value::as_str)
        .unwrap_or("an exception");
    let mut parts = description.split('\n');
    let head = parts.next().unwrap_or_default();
    let trace = details.get("stackTrace").unwrap_or(&Value::Null);
    let traced = netview::stack_text(trace);
    let stack = if traced.is_empty() {
        parts
            .map(str::trim)
            .filter(|frame| !frame.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        traced
    };
    let url = details
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let number = |name: &str| details.get(name).and_then(Value::as_i64);
    let line_number = number("lineNumber");
    let mut place = netview::source_text(url, line_number, number("columnNumber"));
    if place.is_empty() {
        place = first_place(trace);
    }
    let text = match head.strip_prefix("Uncaught") {
        Some(rest) if rest.starts_with(char::is_whitespace) => rest.trim_start(),
        _ => head,
    };
    let mut line = Line::new("error", text.to_string());
    line.place = place;
    line.stack = stack;
    line.uncaught = true;
    line
}

/// The line a `Log.entryAdded` event stands for.
fn log_entry(params: &Value) -> Line {
    let entry = params.get("entry").unwrap_or(&Value::Null);
    let level = entry.get("level").and_then(Value::as_str).unwrap_or("info");
    let url = entry.get("url").and_then(Value::as_str).unwrap_or_default();
    let trace = entry.get("stackTrace").unwrap_or(&Value::Null);
    let mut place =
        netview::source_text(url, entry.get("lineNumber").and_then(Value::as_i64), None);
    if place.is_empty() {
        place = first_place(trace);
    }
    let text = entry
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut line = Line::new(netview::level_of(level), text);
    line.place = place;
    line.stack = netview::stack_text(trace);
    line
}

/// Starts listening to `page`, just attached: subscribes to its events, then
/// asks the browser to report its console, which replays what it buffered.
pub(crate) async fn start(page: &Page) {
    let weak = Arc::downgrade(&page.inner);
    let session = page.session().to_string();
    let mut rx = page.cdp().subscribe();
    tokio::spawn(async move {
        loop {
            let event = match rx.recv().await {
                Ok(event) => event,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            };
            if event.session_id.as_deref() != Some(session.as_str()) {
                continue;
            }
            let Some(inner) = weak.upgrade() else {
                break;
            };
            inner.ext.console.heard(&event.method, &event.params);
        }
    });
    for method in ["Runtime.enable", "Log.enable"] {
        let _ = page.call(method, json!({})).await;
    }
}

/// The tools of this family for the tool listing.
pub(crate) fn definitions() -> Vec<ToolDef> {
    vec![ToolDef {
        name: "console".into(),
        description: "The messages and errors the page wrote to its console since it was opened (the latest 200 are kept), oldest first, one per entry as `#number time [level] text (source)`: the number counts up for the page, the time is UTC with milliseconds, and the source is the script's `address:line:column` when known. Uncaught exceptions are `[error] Uncaught ...` with their call stack on the indented lines below; console.error, console.assert and console.trace carry their stack too. `level` keeps only some levels (`error`, `warning`, `info`, `log`, `debug`; several separated by commas). Every answer ends with `[cursor: N]`; pass `since: N` next time to get only the entries written after this answer, to poll without reading old ones again. `clear` true forgets every message after this answer.".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "level": {"type": "string", "description": "Levels to show: some of error, warning, info, log, debug, separated by commas."},
                "since": {"type": "integer", "minimum": 0, "description": "Only entries numbered above this: the cursor an earlier answer ended with."},
                "clear": {"type": "boolean", "description": "Forget all recorded messages after returning the matching ones."},
                "tab": {"type": "string", "description": "Tab id, default the active tab."},
            },
        }),
    }]
}

/// Runs `name` when it is a tool of this family; nothing otherwise.
pub(crate) async fn call(
    set: &ToolSet,
    _caller: &Caller,
    name: &str,
    args: &Value,
) -> Option<Result<Body>> {
    if name != "console" {
        return None;
    }
    Some(read(set, args).await)
}

/// `console`: the console's messages of the page, filtered by `level`, newer
/// than `since`, and forgotten with `clear`; the answer ends with the cursor
/// to pass as `since` next time.
///
/// # Errors
///
/// [`Error::InvalidArgument`] for a malformed `level` or `since`, and the
/// error of finding the page.
async fn read(set: &ToolSet, args: &Value) -> Result<Body> {
    let levels = netview::parse_levels(args.get("level").unwrap_or(&Value::Null))
        .map_err(Error::InvalidArgument)?;
    let since = match args.get("since").filter(|since| !since.is_null()) {
        None => 0,
        Some(since) => netview::whole_number(since)
            .and_then(|since| u64::try_from(since).ok())
            .ok_or_else(|| {
                Error::InvalidArgument(
                    "give since as the cursor a console answer ended with, a whole number".into(),
                )
            })?,
    };
    let clear = args.get("clear").and_then(Value::as_bool) == Some(true);
    let tab = args.get("tab").and_then(Value::as_str);
    let page = set.browser().page(tab).await?;
    let (lines, cursor) = page.ext().console.since(since, levels.as_ref(), clear);
    let text = if lines.is_empty() {
        if since > 0 {
            "No new messages.".to_string()
        } else {
            "The console is empty.".to_string()
        }
    } else {
        lines
            .iter()
            .map(netview::console_line)
            .collect::<Vec<_>>()
            .join("\n")
    };
    let tail = format!("[cursor: {cursor}; pass since: {cursor} to see only newer messages]");
    if clear {
        Ok(Body::text(format!(
            "{text}\n[the console was cleared]\n{tail}"
        )))
    } else {
        Ok(Body::text(format!("{text}\n{tail}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A console call is kept with its arguments joined and its place.
    #[test]
    fn calls_are_kept() {
        let state = State::default();
        let params = json!({
            "type": "error",
            "args": [{"type": "string", "value": "bad"}, {"type": "number", "value": 3}],
            "stackTrace": {"callFrames": [{"functionName": "f", "url": "a.js", "lineNumber": 0, "columnNumber": 2}]},
        });
        state.heard("Runtime.consoleAPICalled", &params);
        let (lines, cursor) = state.since(0, None, false);
        assert_eq!(cursor, 1);
        assert_eq!(lines[0].text, "bad 3");
        assert_eq!(lines[0].place, "a.js:1:3");
        assert_eq!(lines[0].stack, "at f (a.js:1:3)");
    }

    /// Lines are numbered, uncaught exceptions are marked, a cursor reads
    /// only newer lines and clear keeps the numbering going.
    #[test]
    fn lines_are_numbered_and_read_since() {
        let state = State::default();
        state.heard(
            "Log.entryAdded",
            &json!({"entry": {"level": "warning", "text": "careful", "url": "b.js", "lineNumber": 4}}),
        );
        state.heard(
            "Runtime.exceptionThrown",
            &json!({"exceptionDetails": {"text": "Uncaught", "exception": {"description": "Uncaught Error: boom\n    at x (b.js:1:1)"}}}),
        );
        let warnings: HashSet<String> = ["warning".to_string()].into();
        assert_eq!(state.since(0, Some(&warnings), false).0.len(), 1);
        let (newer, cursor) = state.since(1, None, true);
        assert_eq!(cursor, 2);
        assert!(newer[0].uncaught);
        assert_eq!(newer[0].text, "Error: boom");
        assert_eq!(newer[0].stack, "at x (b.js:1:1)");
        assert!(state.since(0, None, false).0.is_empty());
        state.heard("Log.entryAdded", &json!({"entry": {"text": "again"}}));
        assert_eq!(state.since(0, None, false).0[0].seq, 3);
    }
}
