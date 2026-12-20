//! The HTTP transport: a Streamable-HTTP style `POST /mcp` endpoint.
//!
//! The listener binds `127.0.0.1` only. Requests whose `Host` or `Origin`
//! header names anything but a loopback host are refused with 403, which
//! blocks DNS-rebinding attacks from web pages. Every POST carries one
//! JSON-RPC message (or a batch) and gets one JSON reply, or
//! `202 Accepted` without a body for notifications. A session id issued by
//! `initialize` in the `Mcp-Session-Id` header gives a client tabs of its own.

use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::rpc::Server;

/// Header carrying the session id.
const SESSION_HEADER: &str = "mcp-session-id";

/// Path of the MCP endpoint.
pub const ENDPOINT: &str = "/mcp";

/// Largest accepted request head, in bytes.
const MAX_HEAD: usize = 64 * 1024;

/// Largest accepted request body, in bytes.
const MAX_BODY: usize = 16 * 1024 * 1024;

/// How long a client may take to send a whole request.
const READ_TIMEOUT: Duration = Duration::from_secs(30);

/// A parsed request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Method, such as `POST`.
    pub method: String,
    /// Request target without query or fragment.
    pub path: String,
    /// Header names (lower-cased) and values.
    pub headers: Vec<(String, String)>,
}

impl Request {
    /// Returns the value of a header, matched case-insensitively.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// A response to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// Status code.
    pub status: u16,
    /// Extra headers.
    pub headers: Vec<(&'static str, String)>,
    /// Body bytes.
    pub body: Vec<u8>,
}

impl Response {
    /// Creates a response with a plain-text body.
    fn text(status: u16, body: &str) -> Response {
        Response {
            status,
            headers: vec![("Content-Type", "text/plain; charset=utf-8".into())],
            body: body.as_bytes().to_vec(),
        }
    }

    /// Serializes the response as an HTTP/1.1 message that closes the connection.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
            self.status,
            reason(self.status),
            self.body.len()
        );
        for (name, value) in &self.headers {
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        head.push_str("\r\n");
        let mut bytes = head.into_bytes();
        bytes.extend_from_slice(&self.body);
        bytes
    }
}

/// Returns the reason phrase of a status code.
fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Payload Too Large",
        501 => "Not Implemented",
        _ => "Error",
    }
}

/// Parses a request head (request line and headers, without the blank line).
///
/// # Errors
///
/// Returns a message when the head is not a valid HTTP/1.x request head.
pub fn parse_head(head: &str) -> Result<Request, &'static str> {
    let mut lines = head.split("\r\n");
    let request_line = lines.next().ok_or("empty request")?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or("missing method")?;
    let target = parts.next().ok_or("missing target")?;
    let version = parts.next().ok_or("missing version")?;
    if !version.starts_with("HTTP/1.") {
        return Err("unsupported HTTP version");
    }
    let path = target.split(['?', '#']).next().unwrap_or("/");
    let mut headers = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or("malformed header")?;
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    Ok(Request {
        method: method.to_string(),
        path: path.to_string(),
        headers,
    })
}

/// Tells whether a `host[:port]` value names the loopback interface.
#[must_use]
pub fn host_is_loopback(value: &str) -> bool {
    let value = value.trim().to_ascii_lowercase();
    let host = if value.starts_with('[') {
        match value.find(']') {
            Some(end) => &value[..=end],
            None => return false,
        }
    } else {
        value
            .rsplit_once(':')
            .map_or(value.as_str(), |(host, _)| host)
    };
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

/// Tells whether an `Origin` header value names a loopback web origin.
#[must_use]
pub fn origin_is_loopback(value: &str) -> bool {
    let rest = value
        .strip_prefix("http://")
        .or_else(|| value.strip_prefix("https://"));
    rest.is_some_and(|rest| host_is_loopback(rest.split('/').next().unwrap_or("")))
}

/// Refuses requests that could come from a DNS-rebinding page.
///
/// `Host` is required and must be loopback; `Origin`, when present, must be a
/// loopback http(s) origin.
fn guard(request: &Request) -> Option<Response> {
    let host_ok = request.header("host").is_some_and(host_is_loopback);
    let origin_ok = request.header("origin").is_none_or(origin_is_loopback);
    (!(host_ok && origin_ok)).then(|| Response::text(403, "forbidden: non-loopback Host or Origin"))
}

/// Tells whether a request body is a single `initialize` request.
fn is_initialize(text: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(text)
        .is_ok_and(|v| v.get("method").and_then(|m| m.as_str()) == Some("initialize"))
}

/// Answers a parsed request, with its body already read.
///
/// An `initialize` request without an `Mcp-Session-Id` header opens a
/// session: the reply carries the new id, and requests that send it back
/// get a browser connection and tabs of their own. `DELETE /mcp` with the
/// header ends a session and closes its tabs. Requests without the header
/// share the default client.
pub async fn route(server: &Server, request: &Request, body: &[u8]) -> Response {
    if let Some(refusal) = guard(request) {
        return refusal;
    }
    if request.path != ENDPOINT {
        return Response::text(404, "not found: the endpoint is /mcp");
    }
    let session = request.header(SESSION_HEADER);
    if let Some(id) = session
        && !server.has_client(id)
    {
        return Response::text(404, "unknown session");
    }
    if request.method == "DELETE" {
        return match session {
            Some(id) => {
                server.close_client(id).await;
                Response {
                    status: 200,
                    headers: Vec::new(),
                    body: Vec::new(),
                }
            }
            None => Response::text(400, "DELETE needs an Mcp-Session-Id header"),
        };
    }
    if request.method != "POST" {
        let mut response = Response::text(405, "method not allowed: POST JSON-RPC to /mcp");
        response.headers.push(("Allow", "POST, DELETE".into()));
        return response;
    }
    let Ok(text) = std::str::from_utf8(body) else {
        return Response::text(400, "body is not UTF-8");
    };
    let opened = (session.is_none() && is_initialize(text)).then(|| server.open_client());
    let client = session.or(opened.as_deref());
    let mut response = match server.handle_text_for(text, client).await {
        Some(reply) => Response {
            status: 200,
            headers: vec![("Content-Type", "application/json".into())],
            body: reply.into_bytes(),
        },
        None => Response {
            status: 202,
            headers: Vec::new(),
            body: Vec::new(),
        },
    };
    if let Some(id) = opened {
        response.headers.push(("Mcp-Session-Id", id));
    }
    response
}

/// Position of the end of the request head (the blank line) in `buffer`.
fn head_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

/// Reads one request from the stream and answers it.
async fn handle_connection(server: Arc<Server>, mut stream: TcpStream) {
    let response = match tokio::time::timeout(READ_TIMEOUT, read_request(&mut stream)).await {
        Ok(Ok((request, body))) => route(&server, &request, &body).await,
        Ok(Err(response)) => response,
        Err(_) => Response::text(400, "request timed out"),
    };
    let _ = stream.write_all(&response.to_bytes()).await;
    let _ = stream.shutdown().await;
}

/// Reads the head and body of one request.
///
/// A request that fails the loopback guard is refused before its body is read.
async fn read_request(stream: &mut TcpStream) -> Result<(Request, Vec<u8>), Response> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 8192];
    let end = loop {
        if let Some(end) = head_end(&buffer) {
            break end;
        }
        if buffer.len() > MAX_HEAD {
            return Err(Response::text(400, "request head too large"));
        }
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(Response::text(400, "incomplete request")),
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
        }
    };
    let head = std::str::from_utf8(&buffer[..end])
        .map_err(|_| Response::text(400, "head is not UTF-8"))?;
    let request = parse_head(head).map_err(|message| Response::text(400, message))?;
    if let Some(refusal) = guard(&request) {
        return Err(refusal);
    }
    if request.header("transfer-encoding").is_some() {
        return Err(Response::text(501, "chunked bodies are not supported"));
    }
    let length = match request.header("content-length") {
        Some(value) => value
            .parse::<usize>()
            .map_err(|_| Response::text(400, "bad Content-Length"))?,
        None if request.method == "POST" => {
            return Err(Response::text(411, "Content-Length required"));
        }
        None => 0,
    };
    if length > MAX_BODY {
        return Err(Response::text(413, "body too large"));
    }
    let mut body = buffer[end + 4..].to_vec();
    while body.len() < length {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(Response::text(400, "incomplete body")),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(length);
    Ok((request, body))
}

/// Binds the loopback listener; port 0 picks a free port.
///
/// # Errors
///
/// Returns the I/O error when the port cannot be bound.
pub async fn bind(port: u16) -> io::Result<TcpListener> {
    TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await
}

/// Accepts connections forever, serving each on its own task.
///
/// # Errors
///
/// Returns the I/O error when accepting fails permanently.
pub async fn serve(server: Arc<Server>, listener: TcpListener) -> io::Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        tokio::spawn(handle_connection(Arc::clone(&server), stream));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BrowserSource;

    /// A server whose browser can never be reached.
    fn server() -> Server {
        Server::new(BrowserSource::Attach("http://127.0.0.1:1".into()))
    }

    /// Builds a request with the given method, path and headers.
    fn request(method: &str, path: &str, headers: &[(&str, &str)]) -> Request {
        Request {
            method: method.into(),
            path: path.into(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        }
    }

    /// Only loopback hosts pass, with or without a port.
    #[test]
    fn loopback_hosts() {
        for ok in [
            "localhost",
            "127.0.0.1:8808",
            "LOCALHOST:1",
            "[::1]:80",
            "[::1]",
        ] {
            assert!(host_is_loopback(ok), "{ok}");
        }
        for bad in [
            "evil.example",
            "127.0.0.1.evil.example",
            "0.0.0.0:80",
            "",
            "[::1",
        ] {
            assert!(!host_is_loopback(bad), "{bad}");
        }
    }

    /// Origins must be http(s) loopback origins.
    #[test]
    fn loopback_origins() {
        assert!(origin_is_loopback("http://localhost:3000"));
        assert!(origin_is_loopback("https://127.0.0.1"));
        assert!(!origin_is_loopback("http://evil.example"));
        assert!(!origin_is_loopback("null"));
        assert!(!origin_is_loopback("chrome-extension://abc"));
    }

    /// Heads parse into method, path without query, and lower-cased headers.
    #[test]
    fn parses_heads() {
        let parsed =
            parse_head("POST /mcp?x=1 HTTP/1.1\r\nHost: 127.0.0.1:1\r\nContent-Length: 2").unwrap();
        assert_eq!(parsed.method, "POST");
        assert_eq!(parsed.path, "/mcp");
        assert_eq!(parsed.header("HOST"), Some("127.0.0.1:1"));
        assert_eq!(parsed.header("content-length"), Some("2"));
        assert!(parse_head("garbage").is_err());
        assert!(parse_head("GET / HTTP/2\r\n").is_err());
        assert!(parse_head("GET / HTTP/1.1\r\nbroken").is_err());
    }

    /// DNS-rebinding style hosts and origins get 403.
    #[tokio::test]
    async fn guards_host_and_origin() {
        let server = server();
        let bad_host = request("POST", "/mcp", &[("host", "evil.example")]);
        assert_eq!(route(&server, &bad_host, b"{}").await.status, 403);
        let no_host = request("POST", "/mcp", &[]);
        assert_eq!(route(&server, &no_host, b"{}").await.status, 403);
        let bad_origin = request(
            "POST",
            "/mcp",
            &[("host", "127.0.0.1:1"), ("origin", "http://evil.example")],
        );
        assert_eq!(route(&server, &bad_origin, b"{}").await.status, 403);
    }

    /// Routing: unknown paths 404, other methods 405, notifications 202, requests 200.
    #[tokio::test]
    async fn routes() {
        let server = server();
        let headers = [("host", "localhost:1")];
        let other = request("POST", "/other", &headers);
        assert_eq!(route(&server, &other, b"{}").await.status, 404);
        let get = request("GET", "/mcp", &headers);
        let response = route(&server, &get, b"").await;
        assert_eq!(response.status, 405);
        assert!(
            response
                .headers
                .iter()
                .any(|(k, v)| *k == "Allow" && v == "POST, DELETE")
        );
        let post = request("POST", "/mcp", &headers);
        let note = br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        assert_eq!(route(&server, &post, note).await.status, 202);
        let ping = br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let response = route(&server, &post, ping).await;
        assert_eq!(response.status, 200);
        assert_eq!(response.body, br#"{"id":1,"jsonrpc":"2.0","result":{}}"#);
    }

    /// Serialized responses carry status line, length and body.
    #[test]
    fn serializes_responses() {
        let bytes = Response::text(404, "x").to_bytes();
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.starts_with("HTTP/1.1 404 Not Found\r\n"));
        assert!(text.contains("Content-Length: 1\r\n"));
        assert!(text.ends_with("\r\n\r\nx"));
    }
}
