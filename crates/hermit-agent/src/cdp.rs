//! Chrome DevTools Protocol client: one browser websocket, flat sessions,
//! request/response correlation and event subscription.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

use crate::error::{Error, Result};

/// How long a single command may wait for its response.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// Locks a mutex, ignoring poisoning (the guarded data is always left consistent).
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A protocol event pushed by the browser.
#[derive(Debug, Clone)]
pub struct Event {
    /// Event name, for example `Page.loadEventFired`.
    pub method: String,
    /// Event parameters.
    pub params: Value,
    /// Flat session the event belongs to, `None` for browser-level events.
    pub session_id: Option<String>,
}

/// Where a [`Cdp`] handle sends its command frames: a websocket, or any other
/// channel to a browser, such as an embedder's in-process DevTools message
/// channel. Incoming frames reach the handle through its [`Inbound`].
pub trait Transport: Send + Sync + 'static {
    /// Sends one JSON command frame.
    ///
    /// # Errors
    /// Returns why the frame could not be handed over; the command then fails
    /// with [`Error::Closed`].
    fn send(&self, frame: String) -> std::result::Result<(), String>;
}

/// The receiving end of a [`Cdp`] built over a custom [`Transport`]: the
/// embedder feeds it every frame the browser produces.
#[derive(Clone)]
pub struct Inbound {
    /// The connection the frames belong to; weak so the handle can go away.
    inner: std::sync::Weak<Inner>,
}

impl Inbound {
    /// Routes one incoming JSON frame, a command response or an event, to the
    /// command waiting for it or to the event subscribers.
    pub fn deliver(&self, frame: &str) {
        if let Some(inner) = self.inner.upgrade() {
            inner.dispatch(frame);
        }
    }

    /// Declares the connection gone: pending and later commands fail with
    /// [`Error::Closed`] carrying `reason`.
    pub fn close(&self, reason: &str) {
        if let Some(inner) = self.inner.upgrade() {
            inner.fail_all(reason);
        }
    }
}

/// Sends frames to the writer task of a websocket.
struct SocketTransport {
    /// Outgoing frames, drained by the writer task.
    outgoing: mpsc::UnboundedSender<Message>,
}

impl Transport for SocketTransport {
    /// Queues the frame for the writer task.
    fn send(&self, frame: String) -> std::result::Result<(), String> {
        self.outgoing
            .send(Message::text(frame))
            .map_err(|_| "writer stopped".to_string())
    }
}

/// Map from command id to the channel awaiting its response.
type Pending = Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>;

/// Shared state behind a [`Cdp`] handle.
struct Inner {
    /// Next command id.
    next_id: AtomicU64,
    /// Commands awaiting a response.
    pending: Pending,
    /// Where outgoing frames go.
    transport: Box<dyn Transport>,
    /// Fan-out of events to subscribers.
    events: broadcast::Sender<Event>,
    /// Set once the connection is gone; commands sent afterwards fail at once.
    closed: AtomicBool,
}

/// Handle to a CDP websocket connection. Cheap to clone.
#[derive(Clone)]
pub struct Cdp {
    /// Shared connection state.
    inner: Arc<Inner>,
}

/// Splits `host:port` (with optional scheme and path) into its parts.
///
/// Returns the scheme (empty when absent), the authority and the path
/// (starting with `/`, empty when absent).
pub fn split_url(url: &str) -> (&str, &str, &str) {
    let (scheme, rest) = match url.split_once("://") {
        Some((s, r)) => (s, r),
        None => ("", url),
    };
    match rest.find('/') {
        Some(i) => (scheme, &rest[..i], &rest[i..]),
        None => (scheme, rest, ""),
    }
}

/// Reads an HTTP response until its headers and `Content-Length` bytes of
/// body arrived (or the peer closed the connection).
///
/// # Errors
/// Fails on socket errors.
async fn read_http_response(stream: &mut TcpStream) -> Result<String> {
    let mut raw: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            break;
        }
        raw.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&raw);
        if let Some(head_end) = text.find("\r\n\r\n") {
            let length = text[..head_end]
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())?
                })
                .unwrap_or(0);
            if raw.len() >= head_end + 4 + length {
                break;
            }
        }
    }
    Ok(String::from_utf8_lossy(&raw).into_owned())
}

/// Fetches `/json/version` from a DevTools HTTP endpoint with a minimal
/// hand-written HTTP/1.1 GET.
///
/// # Errors
/// Fails when the endpoint is unreachable, silent for 10 s, or the answer
/// has no JSON body.
async fn http_get_version(authority: &str) -> Result<Value> {
    let mut stream = TcpStream::connect(authority)
        .await
        .map_err(|e| Error::Endpoint(format!("connect {authority}: {e}")))?;
    let request =
        format!("GET /json/version HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await?;
    let text = tokio::time::timeout(Duration::from_secs(10), read_http_response(&mut stream))
        .await
        .map_err(|_| Error::Endpoint(format!("{authority} did not answer /json/version")))??;
    let start = text.find('{');
    let end = text.rfind('}');
    match (start, end) {
        (Some(s), Some(e)) if e > s => serde_json::from_str(&text[s..=e])
            .map_err(|e| Error::Endpoint(format!("bad /json/version body: {e}"))),
        _ => Err(Error::Endpoint(format!(
            "no JSON from http://{authority}/json/version"
        ))),
    }
}

/// Resolves an endpoint (`http://host:port`, `host:port`, `ws://host:port`
/// or a full `ws://.../devtools/browser/<id>` URL) to a browser websocket URL.
///
/// # Errors
/// Fails when the HTTP lookup fails or lacks `webSocketDebuggerUrl`.
pub async fn resolve_endpoint(endpoint: &str) -> Result<String> {
    let (scheme, authority, path) = split_url(endpoint.trim());
    if (scheme == "ws" || scheme == "wss") && path.len() > 1 {
        return Ok(endpoint.trim().to_string());
    }
    let version = http_get_version(authority).await?;
    let url = version
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::Endpoint("no webSocketDebuggerUrl".into()))?;
    let (_, _, ws_path) = split_url(url);
    Ok(format!("ws://{authority}{ws_path}"))
}

/// An outgoing command frame, serialised without copying its parameters.
#[derive(Serialize)]
struct Frame<'a> {
    /// Command id.
    id: u64,
    /// Method name.
    method: &'a str,
    /// Command parameters.
    params: &'a Value,
    /// Flat session id, absent for browser-level commands.
    #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
    session_id: Option<&'a str>,
}

/// Websocket settings of a browser connection: messages of any size. The
/// browser puts a whole answer, such as the body of a large script, into one
/// frame, and a frame over the library's default limit of 16 MiB would end
/// the connection.
fn socket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(None)
        .max_frame_size(None)
}

impl Cdp {
    /// Connects to the browser behind `endpoint` and starts the reader and
    /// writer tasks.
    ///
    /// # Errors
    /// Fails when the endpoint cannot be resolved or the websocket handshake
    /// fails.
    pub async fn connect(endpoint: &str) -> Result<Cdp> {
        let url = resolve_endpoint(endpoint).await?;
        let (ws, _) = tokio_tungstenite::connect_async_with_config(
            url.as_str(),
            Some(socket_config()),
            false,
        )
        .await?;
        let (mut sink, mut stream) = ws.split();
        let (outgoing, mut outgoing_rx) = mpsc::unbounded_channel::<Message>();
        let inner = Inner::new(Box::new(SocketTransport { outgoing }));
        tokio::spawn(async move {
            while let Some(message) = outgoing_rx.recv().await {
                if sink.send(message).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        let reader = Arc::downgrade(&inner);
        tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                let Some(inner) = reader.upgrade() else {
                    return;
                };
                if let Message::Text(text) = message {
                    inner.dispatch(text.as_str());
                }
            }
            if let Some(inner) = reader.upgrade() {
                inner.fail_all("websocket closed");
            }
        });
        Ok(Cdp { inner })
    }

    /// Builds a connection over a custom [`Transport`]; the embedder feeds the
    /// frames the browser produces to the returned [`Inbound`].
    pub fn with_transport(transport: impl Transport) -> (Cdp, Inbound) {
        let inner = Inner::new(Box::new(transport));
        let inbound = Inbound {
            inner: Arc::downgrade(&inner),
        };
        (Cdp { inner }, inbound)
    }

    /// Subscribes to every event of every session.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    /// Whether the connection is gone; it never comes back, and every later
    /// command fails with [`Error::Closed`].
    pub fn is_closed(&self) -> bool {
        self.inner.closed.load(Ordering::SeqCst)
    }

    /// Sends a command and waits for its result.
    ///
    /// `session` is the flat session id, or `None` for browser-level commands.
    ///
    /// # Errors
    /// Fails with [`Error::Protocol`] when the browser rejects the command,
    /// [`Error::Timeout`] after 60 s and [`Error::Closed`] when the socket
    /// drops.
    pub async fn send(&self, session: Option<&str>, method: &str, params: Value) -> Result<Value> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        lock(&self.inner.pending).insert(id, tx);
        if self.inner.closed.load(Ordering::SeqCst) {
            self.forget(id);
            return Err(Error::Closed("websocket closed".into()));
        }
        let frame = serde_json::to_string(&Frame {
            id,
            method,
            params: &params,
            session_id: session,
        })?;
        if let Err(reason) = self.inner.transport.send(frame) {
            self.forget(id);
            return Err(Error::Closed(reason));
        }
        match tokio::time::timeout(COMMAND_TIMEOUT, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(Error::Closed("response channel dropped".into())),
            Err(_) => {
                self.forget(id);
                Err(Error::Timeout(format!("{method} got no response")))
            }
        }
    }

    /// Drops the pending entry of a command that will not be awaited.
    fn forget(&self, id: u64) {
        lock(&self.inner.pending).remove(&id);
    }
}

impl Inner {
    /// A connection state sending through `transport`.
    fn new(transport: Box<dyn Transport>) -> Arc<Inner> {
        let (events, _) = broadcast::channel(4096);
        Arc::new(Inner {
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            transport,
            events,
            closed: AtomicBool::new(false),
        })
    }

    /// Routes one incoming text frame to a waiting command or to subscribers.
    fn dispatch(&self, text: &str) {
        let Ok(mut value) = serde_json::from_str::<Value>(text) else {
            return;
        };
        if let Some(id) = value.get("id").and_then(Value::as_u64) {
            let waiter = lock(&self.pending).remove(&id);
            if let Some(tx) = waiter {
                let result = match value.get("error") {
                    Some(err) => Err(Error::Protocol {
                        code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
                        message: err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                    }),
                    None => Ok(value["result"].take()),
                };
                let _ = tx.send(result);
            }
        } else if let Some(method) = value.get("method").and_then(Value::as_str) {
            let _ = self.events.send(Event {
                method: method.to_string(),
                params: value["params"].take(),
                session_id: value
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
        }
    }

    /// Fails every pending command because the connection is gone, and makes
    /// every later command fail at once: a command sent after the drain would
    /// otherwise wait for an answer that cannot come.
    fn fail_all(&self, reason: &str) {
        self.closed.store(true, Ordering::SeqCst);
        let drained: Vec<_> = lock(&self.pending).drain().map(|(_, tx)| tx).collect();
        for tx in drained {
            let _ = tx.send(Err(Error::Closed(reason.to_string())));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::split_url;

    /// Splits a URL with scheme, authority and path.
    #[test]
    fn split_url_full() {
        assert_eq!(
            split_url("ws://127.0.0.1:9222/devtools/browser/abc"),
            ("ws", "127.0.0.1:9222", "/devtools/browser/abc")
        );
    }

    /// Splits a bare authority.
    #[test]
    fn split_url_bare() {
        assert_eq!(split_url("localhost:9222"), ("", "localhost:9222", ""));
    }
}
