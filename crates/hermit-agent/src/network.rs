//! The network view: the requests pages made, for the `network` tool.
//!
//! Each page keeps a recorder with the latest requests, the bodies of text
//! responses within a budget, whether anything is still on its way and the
//! page's own document. Bodies are read from the browser when a request
//! finishes, so they stay available after the page navigates away, and again
//! on demand when a tool asks for one that was not kept.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::answer::Caller;
use crate::cdp::lock;
use crate::error::{Error, Result};
use crate::ext::Body;
use crate::netview::{self, NetEntry, now_ms, whole_number};
use crate::page::{Page, PageInner};
use crate::tools::{ToolDef, ToolSet};

/// The most requests kept for a page.
const KEPT: usize = 200;

/// The most bytes of response bodies the browser is asked to keep, so that
/// bodies not yet read can still be.
const BUFFER_TOTAL: u64 = 10 * 1024 * 1024;

/// The most bytes of one response body the browser is asked to keep.
const BUFFER_ONE: u64 = 5 * 1024 * 1024;

/// The most characters of response bodies the recorder holds at once; the
/// oldest are dropped past it.
const BODIES_TOTAL: usize = 1024 * 1024;

/// The kinds of request that stay open for as long as the page does, which
/// say nothing of whether it is still loading.
const OPEN_ENDED: [&str; 3] = ["EventSource", "WebSocket", "Ping"];

/// How long `wait_for` waits when no `timeout_ms` is given, in milliseconds.
const WAIT_DEFAULT: u64 = 10_000;

/// The longest `wait_for` may wait, in milliseconds.
const WAIT_MOST: u64 = 60_000;

/// How often a waiting tool looks again.
const LOOK: Duration = Duration::from_millis(50);

/// How long a finished request's body may still be being read before
/// `wait_for` gives it as it is, in milliseconds.
const READ_PATIENCE: u64 = 30_000;

/// The page's own document as last answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Document {
    /// The address that answered.
    pub url: String,
    /// The HTTP status.
    pub status: i64,
    /// Whether the browser's cache answered.
    pub cached: bool,
}

/// What the recorder asks the browser for once its tables are released.
enum Follow {
    /// The data sent with request number `.0` whose browser id is `.1`.
    PostData(u64, String),
    /// The response body of request number `.0` whose browser id is `.1`.
    Body(u64, String),
}

/// The requests of one page and what is known of the network's state.
struct Recorder {
    /// The requests, oldest first.
    network: VecDeque<NetEntry>,
    /// The numbers of the requests that are not finished, by the browser's
    /// id.
    open: HashMap<String, u64>,
    /// The number the last request got.
    sequence: u64,
    /// The requests that were sent and are not finished.
    pending: HashSet<String>,
    /// The page's own document as last answered.
    document: Option<Document>,
    /// The requests whose bodies are held, oldest first, with the characters
    /// each holds.
    held: VecDeque<(u64, usize)>,
    /// How many characters of bodies are held.
    held_size: usize,
    /// The numbers of the requests whose bodies are being read.
    reading: HashSet<u64>,
    /// When the tool before the one running started, in milliseconds.
    previous_tool: u64,
    /// When the tool running started, in milliseconds.
    current_tool: u64,
}

/// What is remembered about one page: its requests.
pub(crate) struct State {
    /// The page's recorder.
    recorder: Mutex<Recorder>,
}

impl Default for State {
    /// A state that has seen nothing, starting its clocks now.
    fn default() -> Self {
        Self {
            recorder: Mutex::new(Recorder::new()),
        }
    }
}

impl State {
    /// Notes that a tool starts on the page, so that `wait_for` also finds
    /// requests the tool before it caused.
    pub(crate) fn tool_started(&self) {
        let mut recorder = lock(&self.recorder);
        recorder.previous_tool = recorder.current_tool;
        recorder.current_tool = now_ms();
    }
}

/// Notes the start of a tool on the page of `tab`, when it has one.
pub(crate) async fn tool_started(set: &ToolSet, tab: Option<&str>) {
    if let Ok(page) = set.browser().page(tab).await {
        page.ext().network.tool_started();
    }
}

/// Notes what the browser answered a request with.
fn answer(entry: &mut NetEntry, response: &Value) {
    entry.status = response.get("status").and_then(whole_number);
    entry.response_headers = match response.get("headers") {
        Some(headers) if headers.is_object() => headers.clone(),
        _ => json!({}),
    };
    entry.mime_type = response
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    entry.timing = response
        .get("timing")
        .filter(|timing| !timing.is_null())
        .cloned();
    entry.cached = from_cache(response);
}

/// Whether the browser's cache answered with `response`.
fn from_cache(response: &Value) -> bool {
    ["fromDiskCache", "fromPrefetchCache"]
        .iter()
        .any(|name| response.get(name).and_then(Value::as_bool) == Some(true))
}

/// The text of a `Network.getResponseBody` result.
fn body_text(reply: &Value) -> String {
    let body = reply
        .get("body")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if reply.get("base64Encoded").and_then(Value::as_bool) == Some(true) {
        String::from_utf8_lossy(&netview::decode_base64(body)).into_owned()
    } else {
        body.to_string()
    }
}

impl Recorder {
    /// A recorder that has seen nothing, starting its clocks now.
    fn new() -> Self {
        let now = now_ms();
        Self {
            network: VecDeque::new(),
            open: HashMap::new(),
            sequence: 0,
            pending: HashSet::new(),
            document: None,
            held: VecDeque::new(),
            held_size: 0,
            reading: HashSet::new(),
            previous_tool: now,
            current_tool: now,
        }
    }

    /// The request numbered `id`, while it is kept.
    fn entry_mut(&mut self, id: u64) -> Option<&mut NetEntry> {
        self.network.iter_mut().find(|entry| entry.id == id)
    }

    /// A copy of the request numbered `id`, while it is kept.
    fn entry(&self, id: u64) -> Option<NetEntry> {
        self.network.iter().find(|entry| entry.id == id).cloned()
    }

    /// Records one event of the protocol and says what to ask the browser
    /// next.
    fn hear(&mut self, method: &str, params: &Value) -> Vec<Follow> {
        let Some(request_id) = params.get("requestId").and_then(Value::as_str) else {
            return Vec::new();
        };
        match method {
            "Network.requestWillBeSent" if params.get("request").is_some() => {
                self.sent(params, request_id)
            }
            "Network.loadingFinished" => self.finished(params, request_id),
            "Network.responseReceived" => {
                self.received(params, request_id);
                Vec::new()
            }
            "Network.loadingFailed" => {
                self.failed(params, request_id);
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Records a request that was sent, and ends the one it redirects.
    fn sent(&mut self, params: &Value, request_id: &str) -> Vec<Follow> {
        let timestamp = params.get("timestamp").and_then(Value::as_f64);
        let request = params.get("request").unwrap_or(&Value::Null);
        let before = self.open.get(request_id).copied();
        if let (Some(before), Some(redirect)) = (before, params.get("redirectResponse"))
            && redirect.is_object()
            && let Some(entry) = self.entry_mut(before)
        {
            answer(entry, redirect);
            entry.finished = timestamp;
            entry.ended_at = Some(now_ms());
            entry.body_note = "it was redirected, so it has no body".to_string();
        }
        let kind = params
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !OPEN_ENDED.contains(&kind) {
            self.pending.insert(request_id.to_string());
        }
        self.sequence += 1;
        let id = self.sequence;
        let post = request.get("postData").and_then(Value::as_str);
        let entry = NetEntry {
            id,
            request_id: request_id.to_string(),
            method: request
                .get("method")
                .and_then(Value::as_str)
                .filter(|method| !method.is_empty())
                .unwrap_or("GET")
                .to_string(),
            url: request
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            kind: kind.to_string(),
            status: None,
            failure: None,
            request_headers: match request.get("headers") {
                Some(headers) if headers.is_object() => headers.clone(),
                _ => json!({}),
            },
            response_headers: json!({}),
            mime_type: String::new(),
            size: None,
            started: timestamp.unwrap_or(0.0),
            finished: None,
            timing: None,
            cached: false,
            ended_at: None,
            body: None,
            body_note: String::new(),
            request_body: post.map(|post| netview::cut_text(post, netview::MOST_REQUEST_BODY)),
        };
        let wants_post =
            post.is_none() && request.get("hasPostData").and_then(Value::as_bool) == Some(true);
        self.open.insert(request_id.to_string(), id);
        self.network.push_back(entry);
        while self.network.len() > KEPT {
            self.network.pop_front();
        }
        if wants_post {
            vec![Follow::PostData(id, request_id.to_string())]
        } else {
            Vec::new()
        }
    }

    /// Records that a request finished, and says to read its body when it is
    /// text.
    fn finished(&mut self, params: &Value, request_id: &str) -> Vec<Follow> {
        self.pending.remove(request_id);
        let Some(id) = self.open.remove(request_id) else {
            return Vec::new();
        };
        let Some(entry) = self.entry_mut(id) else {
            return Vec::new();
        };
        entry.size = params.get("encodedDataLength").and_then(Value::as_f64);
        entry.finished = params.get("timestamp").and_then(Value::as_f64);
        entry.ended_at = Some(now_ms());
        if netview::text_like(&entry.mime_type) {
            self.reading.insert(id);
            vec![Follow::Body(id, request_id.to_string())]
        } else {
            entry.body_note = format!(
                "not shown: {} is not text",
                if entry.mime_type.is_empty() {
                    "unknown type"
                } else {
                    &entry.mime_type
                }
            );
            Vec::new()
        }
    }

    /// Records what the browser answered a request with, and the page's
    /// document when it is one.
    fn received(&mut self, params: &Value, request_id: &str) {
        let Some(response) = params
            .get("response")
            .filter(|response| response.is_object())
        else {
            return;
        };
        if params.get("type").and_then(Value::as_str) == Some("Document") {
            self.document = Some(Document {
                url: response
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                status: response.get("status").and_then(whole_number).unwrap_or(0),
                cached: from_cache(response),
            });
        }
        if let Some(id) = self.open.get(request_id).copied()
            && let Some(entry) = self.entry_mut(id)
        {
            answer(entry, response);
        }
    }

    /// Records that a request failed.
    fn failed(&mut self, params: &Value, request_id: &str) {
        self.pending.remove(request_id);
        let Some(id) = self.open.remove(request_id) else {
            return;
        };
        if let Some(entry) = self.entry_mut(id) {
            entry.failure = Some(
                params
                    .get("errorText")
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .unwrap_or("unknown")
                    .to_string(),
            );
            entry.finished = params.get("timestamp").and_then(Value::as_f64);
            entry.ended_at = Some(now_ms());
        }
    }

    /// Takes the browser's answer to the read of a request's data sent.
    fn post_data_read(&mut self, id: u64, outcome: &Result<Value>) {
        let Ok(reply) = outcome else {
            return;
        };
        let Some(data) = reply.get("postData").and_then(Value::as_str) else {
            return;
        };
        if let Some(entry) = self.entry_mut(id) {
            entry.request_body = Some(netview::cut_text(data, netview::MOST_REQUEST_BODY));
        }
    }

    /// Takes the browser's answer to the read of a response body, and ends
    /// the reading.
    fn body_read(&mut self, id: u64, outcome: &Result<Value>) {
        match outcome {
            Ok(reply) => {
                let text = netview::cut_text(&body_text(reply), netview::MOST_BODY);
                self.hold(id, text);
            }
            Err(error) => {
                if let Some(entry) = self.entry_mut(id) {
                    entry.body_note = format!("the browser gave no body: {error}");
                }
            }
        }
        self.reading.remove(&id);
    }

    /// Holds the body of a request, dropping the oldest held bodies while all
    /// of them are more than the budget.
    fn hold(&mut self, id: u64, body: String) {
        let size = body.chars().count();
        let Some(entry) = self.entry_mut(id) else {
            return;
        };
        entry.body = Some(body);
        self.held.push_back((id, size));
        self.held_size += size;
        while self.held_size > BODIES_TOTAL && self.held.len() > 1 {
            let Some((oldest, held)) = self.held.pop_front() else {
                break;
            };
            self.held_size -= held;
            if let Some(entry) = self.entry_mut(oldest) {
                entry.body = None;
                entry.body_note = "dropped to keep the memory the recorded bodies take bounded; newer requests keep theirs".to_string();
            }
        }
    }

    /// Forgets the requests that were recorded, and the bodies held, but not
    /// that some are still on their way.
    fn forget_network(&mut self) {
        self.network.clear();
        self.open.clear();
        self.held.clear();
        self.held_size = 0;
    }
}

/// Asks the browser for what `follows` names, in tasks of their own, now
/// that the recorder is free.
fn run(inner: &Arc<PageInner>, follows: Vec<Follow>) {
    for follow in follows {
        let inner = inner.clone();
        tokio::spawn(async move {
            let (method, request_id) = match &follow {
                Follow::PostData(_, request_id) => ("Network.getRequestPostData", request_id),
                Follow::Body(_, request_id) => ("Network.getResponseBody", request_id),
            };
            let outcome = inner
                .cdp
                .send(
                    Some(&inner.session),
                    method,
                    json!({ "requestId": request_id }),
                )
                .await;
            let mut recorder = lock(&inner.ext.network.recorder);
            match follow {
                Follow::PostData(id, _) => recorder.post_data_read(id, &outcome),
                Follow::Body(id, _) => recorder.body_read(id, &outcome),
            }
        });
    }
}

/// Starts recording `page`, just attached: subscribes to its events, then
/// asks the browser to report its network with room to keep bodies.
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
            if event.session_id.as_deref() != Some(session.as_str())
                || !event.method.starts_with("Network.")
            {
                continue;
            }
            let Some(inner) = weak.upgrade() else {
                break;
            };
            let follows = lock(&inner.ext.network.recorder).hear(&event.method, &event.params);
            run(&inner, follows);
        }
    });
    let _ = page
        .call(
            "Network.enable",
            json!({ "maxTotalBufferSize": BUFFER_TOTAL, "maxResourceBufferSize": BUFFER_ONE }),
        )
        .await;
}

/// The tools of this family for the tool listing.
pub(crate) fn definitions() -> Vec<ToolDef> {
    vec![ToolDef {
        name: "network".into(),
        description: "The requests the page made since it was opened (the latest 200 are kept), one per line as `#number METHOD url -> status (type)`. `filter` keeps requests whose address contains the text, whose method is it, whose status is it, or whose status class it names (`4xx`; `failed` for failures); `type` keeps resource types (`document`, `stylesheet`, `image`, `media`, `font`, `script`, `xhr`, `fetch`, `websocket`, `eventsource`, `manifest`, `ping`, `preflight`, `other`; several separated by commas). `clear` true forgets every recorded request after this answer. `request` gives one request in full by its number: type, size on the wire, timing, request and response headers (Authorization, Cookie and Set-Cookie values are redacted), the request body (cut to 4000 characters) and, for text types such as HTML, JSON and scripts, the response body cut to 8000 characters. Response bodies of text types are read when the request finishes, so they stay available after navigation; the oldest are dropped once the kept bodies pass about a million characters. `wait_for` waits until a request whose address matches finishes (text the address contains, or a pattern over the whole address where `*` is any run of characters, such as `*/api/items*`) and gives it in full: a matching request that finished since the previous tool call started counts, so a click followed by wait_for does not miss a fast response; `type` narrows it and `timeout_ms` (default 10000, at most 60000) bounds the wait. Limits: headers are those the browser reports before it adds its own (cookies it attaches are not shown).".into(),
        input_schema: json!({
            "type": "object",
            "properties": {
                "filter": {"type": "string", "description": "Part of the address, a method, a status such as 404, a class such as 4xx, or failed."},
                "type": {"type": "string", "description": "Resource types to keep, such as xhr,fetch or document, separated by commas."},
                "clear": {"type": "boolean", "description": "Forget all recorded requests after returning the matching ones."},
                "request": {"type": "integer", "description": "The number of one request from the list, to see its headers, size, timing and bodies."},
                "wait_for": {"type": "string", "description": "Wait for a request whose address contains this, or matches it with * as a wildcard, to finish, and show it in full."},
                "timeout_ms": {"type": "integer", "minimum": 1, "maximum": 60000, "description": "For wait_for: how long to wait, 10000 by default."},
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
    if name != "network" {
        return None;
    }
    Some(read(set, args).await)
}

/// The body of a request as text an agent can read: the one recorded when it
/// finished, or else what the browser still holds; or why there is none.
async fn body_of(page: &Page, entry: &NetEntry) -> String {
    if entry.failure.is_some() {
        return "(the request failed, so there is no body)".to_string();
    }
    if entry.finished.is_none() {
        return "(the request has not finished)".to_string();
    }
    if let Some(body) = &entry.body {
        return body.clone();
    }
    if !entry.body_note.is_empty() {
        return format!("({})", entry.body_note);
    }
    if !netview::text_like(&entry.mime_type) {
        let mime = if entry.mime_type.is_empty() {
            "unknown type"
        } else {
            &entry.mime_type
        };
        return format!("(not shown: {mime} is not text)");
    }
    match page
        .call(
            "Network.getResponseBody",
            json!({ "requestId": entry.request_id }),
        )
        .await
    {
        Ok(reply) => netview::cut_text(&body_text(&reply), netview::MOST_BODY),
        Err(error) => format!("(the browser no longer has the body: {error})"),
    }
}

/// Waits for a request of `page` whose address matches `pattern` to finish:
/// one that already finished since the tool before this one started, or else
/// the next one; gives it once its body is read.
///
/// Nothing when none finished within `timeout_ms` milliseconds.
async fn wait_for(
    page: &Page,
    pattern: &str,
    types: Option<&HashSet<String>>,
    timeout_ms: u64,
) -> Option<NetEntry> {
    let state = &page.ext().network;
    let since = lock(&state.recorder).previous_tool;
    let until = now_ms().saturating_add(timeout_ms);
    let id = loop {
        let hit = lock(&state.recorder)
            .network
            .iter()
            .find(|entry| {
                entry.ended_at.is_some_and(|at| at >= since)
                    && netview::of_type(entry, types)
                    && netview::url_matches(&entry.url, pattern)
            })
            .map(|entry| entry.id);
        if let Some(id) = hit {
            break id;
        }
        if now_ms() >= until {
            return None;
        }
        tokio::time::sleep(LOOK).await;
    };
    let patience = now_ms().saturating_add(READ_PATIENCE);
    loop {
        let (reading, entry) = {
            let recorder = lock(&state.recorder);
            (recorder.reading.contains(&id), recorder.entry(id))
        };
        if !reading || now_ms() >= patience {
            return entry;
        }
        tokio::time::sleep(LOOK).await;
    }
}

/// `network` with `wait_for`: waits for a request whose address matches to
/// finish and gives it in full.
///
/// # Errors
///
/// [`Error::InvalidArgument`] for a malformed `wait_for` or `timeout_ms`, and
/// [`Error::Timeout`] when no request finished in time.
async fn wait_for_request(
    page: &Page,
    args: &Value,
    pattern: &Value,
    types: Option<&HashSet<String>>,
) -> Result<Body> {
    let Some(pattern) = pattern
        .as_str()
        .filter(|pattern| !pattern.trim().is_empty())
    else {
        return Err(Error::InvalidArgument(
            "give wait_for as part of an address, or a pattern with *, such as \"/api/items\" or \"*://*/api/*\"".into(),
        ));
    };
    let asked = match args.get("timeout_ms").filter(|asked| !asked.is_null()) {
        None => WAIT_DEFAULT,
        Some(asked) => match whole_number(asked).and_then(|asked| u64::try_from(asked).ok()) {
            Some(asked) if asked > 0 => asked,
            _ => {
                return Err(Error::InvalidArgument(
                    "give timeout_ms as a whole number of milliseconds".into(),
                ));
            }
        },
    };
    let timeout = asked.min(WAIT_MOST);
    match wait_for(page, pattern, types, timeout).await {
        None => Err(Error::Timeout(format!(
            "No request matching \"{pattern}\" finished in {timeout} ms."
        ))),
        Some(entry) => {
            let body = body_of(page, &entry).await;
            Ok(Body::text(format!(
                "A request matching \"{pattern}\" finished.\n{}",
                netview::detail(&entry, &body)
            )))
        }
    }
}

/// `network` with `request`: one request in full, forgetting all with
/// `clear`.
///
/// # Errors
///
/// [`Error::InvalidArgument`] for a malformed number and [`Error::NotFound`]
/// when no such request is kept.
async fn one_request(page: &Page, asked: &Value, clear: bool) -> Result<Body> {
    let number = whole_number(asked).ok_or_else(|| {
        Error::InvalidArgument("give request as the number after # in the list".into())
    })?;
    let id = u64::try_from(number).unwrap_or(0);
    let found = {
        let mut recorder = lock(&page.ext().network.recorder);
        let found = recorder.entry(id);
        if found.is_some() && clear {
            recorder.forget_network();
        }
        found
    };
    let Some(entry) = found else {
        return Err(Error::NotFound(format!(
            "no request #{number} is kept; list the requests again (only the latest {KEPT} are kept, and clear forgets them)"
        )));
    };
    let body = body_of(page, &entry).await;
    Ok(Body::text(netview::detail(&entry, &body)))
}

/// `network`: the requests of the page, filtered by `filter` and `type`,
/// forgotten with `clear`, one in full with `request`, or the next to finish
/// matching `wait_for`.
///
/// # Errors
///
/// [`Error::InvalidArgument`] for malformed arguments and the error of
/// finding the page.
async fn read(set: &ToolSet, args: &Value) -> Result<Body> {
    let clear = args.get("clear").and_then(Value::as_bool) == Some(true);
    let filter = match args.get("filter").filter(|filter| !filter.is_null()) {
        None => String::new(),
        Some(Value::String(filter)) => filter.clone(),
        Some(_) => {
            return Err(Error::InvalidArgument(
                "give filter as text, such as \"api\", \"4xx\" or \"failed\"".into(),
            ));
        }
    };
    let types = netview::parse_types(args.get("type").unwrap_or(&Value::Null))
        .map_err(Error::InvalidArgument)?;
    let tab = args.get("tab").and_then(Value::as_str);
    let page = set.browser().page(tab).await?;
    if let Some(pattern) = args.get("wait_for").filter(|pattern| !pattern.is_null()) {
        return wait_for_request(&page, args, pattern, types.as_ref()).await;
    }
    if let Some(asked) = args.get("request").filter(|asked| !asked.is_null()) {
        return one_request(&page, asked, clear).await;
    }
    let (shown, loading, document) = {
        let mut recorder = lock(&page.ext().network.recorder);
        let shown: Vec<NetEntry> = recorder
            .network
            .iter()
            .filter(|entry| {
                netview::of_type(entry, types.as_ref()) && netview::matches(entry, &filter)
            })
            .cloned()
            .collect();
        let loading = recorder.pending.len();
        let document = recorder.document.clone();
        if clear {
            recorder.forget_network();
        }
        (shown, loading, document)
    };
    let filtered = !filter.trim().is_empty() || types.is_some();
    let mut text = if shown.is_empty() {
        empty_text(filtered, document.as_ref())
    } else {
        shown
            .iter()
            .map(netview::line)
            .collect::<Vec<_>>()
            .join("\n")
    };
    if loading > 0 {
        text.push_str(&format!("\n[{loading} requests are still on their way]"));
    }
    if clear {
        text.push_str("\n[the requests were cleared]");
    }
    Ok(Body::text(text))
}

/// What to say when no request is shown: that none matched, or none were
/// made, and what the page's own document answered when it is known.
fn empty_text(filtered: bool, document: Option<&Document>) -> String {
    let mut text = if filtered {
        "No requests matched.".to_string()
    } else {
        "No requests were made.".to_string()
    };
    if let Some(document) = document {
        let cached = if document.cached { " (from cache)" } else { "" };
        text.push_str(&format!(
            " The page's document {} answered {}{cached}.",
            document.url, document.status
        ));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A request event of a document of `kind`.
    fn sent_event(kind: &str) -> Value {
        json!({
            "requestId": "1", "timestamp": 10.0, "type": kind,
            "request": {"url": "https://a.test/", "method": "GET", "headers": {"A": "b"}},
        })
    }

    /// A request is recorded, answered, finished and its text body held.
    #[test]
    fn a_request_is_recorded_answered_and_finished() {
        let mut recorder = Recorder::new();
        recorder.hear("Network.requestWillBeSent", &sent_event("Document"));
        assert_eq!(recorder.pending.len(), 1);
        recorder.hear(
            "Network.responseReceived",
            &json!({"requestId": "1", "type": "Document", "response": {"url": "https://a.test/", "status": 200, "mimeType": "text/html", "headers": {}}}),
        );
        let follows = recorder.hear(
            "Network.loadingFinished",
            &json!({"requestId": "1", "timestamp": 10.5, "encodedDataLength": 42.0}),
        );
        assert!(matches!(follows.as_slice(), [Follow::Body(1, _)]));
        assert!(recorder.pending.is_empty());
        recorder.body_read(1, &Ok(json!({"body": "<p>hi</p>"})));
        let entry = recorder.entry(1).unwrap();
        assert_eq!(entry.status, Some(200));
        assert_eq!(entry.body.as_deref(), Some("<p>hi</p>"));
        assert_eq!(recorder.document.as_ref().unwrap().status, 200);
        assert!(recorder.reading.is_empty());
    }

    /// Requests that stay open as long as the page does are never pending.
    #[test]
    fn open_ended_requests_are_not_pending() {
        let mut recorder = Recorder::new();
        recorder.hear("Network.requestWillBeSent", &sent_event("WebSocket"));
        assert!(recorder.pending.is_empty());
    }

    /// A redirect ends the request it redirects, and a failure is noted.
    #[test]
    fn redirects_end_the_earlier_request() {
        let mut recorder = Recorder::new();
        recorder.hear("Network.requestWillBeSent", &sent_event("Document"));
        let mut again = sent_event("Document");
        again["redirectResponse"] = json!({"status": 302, "url": "https://a.test/"});
        recorder.hear("Network.requestWillBeSent", &again);
        assert_eq!(recorder.entry(1).unwrap().status, Some(302));
        assert!(recorder.entry(1).unwrap().ended_at.is_some());
        recorder.hear(
            "Network.loadingFailed",
            &json!({"requestId": "1", "errorText": "net::ERR_FAILED"}),
        );
        assert_eq!(
            recorder.entry(2).unwrap().failure.as_deref(),
            Some("net::ERR_FAILED")
        );
    }

    /// The oldest bodies are dropped when the held ones pass the budget, and
    /// only the latest requests are kept.
    #[test]
    fn budgets_drop_the_oldest() {
        let mut recorder = Recorder::new();
        for number in 0..(KEPT + 5) {
            let mut event = sent_event("Fetch");
            event["requestId"] = json!(number.to_string());
            recorder.hear("Network.requestWillBeSent", &event);
        }
        assert_eq!(recorder.network.len(), KEPT);
        assert_eq!(recorder.network.front().unwrap().id, 6);
        let first = recorder.network.front().unwrap().id;
        let second = first + 1;
        recorder.hold(first, "x".repeat(BODIES_TOTAL));
        recorder.hold(second, "y".repeat(10));
        assert!(recorder.entry(first).unwrap().body.is_none());
        assert!(!recorder.entry(first).unwrap().body_note.is_empty());
        assert!(recorder.entry(second).unwrap().body.is_some());
    }

    /// The empty listing says whether filters were in play and what the
    /// document answered.
    #[test]
    fn empty_listings_are_told() {
        let document = Document {
            url: "https://a.test/".into(),
            status: 200,
            cached: true,
        };
        assert_eq!(empty_text(false, None), "No requests were made.");
        assert_eq!(
            empty_text(true, Some(&document)),
            "No requests matched. The page's document https://a.test/ answered 200 (from cache)."
        );
    }
}
