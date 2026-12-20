//! End-to-end tests of the HTTP transport.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};

use serde_json::{Value, json};

/// A `hermit-mcp --http 0` process and the port it reported.
struct HttpServer {
    /// The server process.
    child: Child,
    /// The port it listens on.
    port: u16,
}

impl HttpServer {
    /// Starts the server against an unreachable browser and reads its port from stderr.
    ///
    /// # Panics
    ///
    /// Panics when the server does not report a listening address.
    fn start() -> HttpServer {
        HttpServer::start_at("http://127.0.0.1:1")
    }

    /// Starts the server attached to the browser at `endpoint` and reads its
    /// port from stderr.
    ///
    /// # Panics
    ///
    /// Panics when the server does not report a listening address.
    fn start_at(endpoint: &str) -> HttpServer {
        let mut child = Command::new(common::mcp_binary())
            .args(["--http", "0", "--cdp", endpoint])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start hermit-mcp");
        let stderr = child.stderr.take().expect("stderr");
        let mut line = String::new();
        BufReader::new(stderr)
            .read_line(&mut line)
            .expect("read listening line");
        let port = line
            .trim()
            .rsplit(':')
            .next()
            .and_then(|tail| tail.split('/').next())
            .and_then(|port| port.parse().ok())
            .unwrap_or_else(|| panic!("no port in {line:?}"));
        HttpServer { child, port }
    }

    /// Sends one raw request and returns the whole raw response.
    fn exchange_raw(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).expect("connect");
        let mut request = format!("{method} {path} HTTP/1.1\r\n");
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        stream.write_all(request.as_bytes()).expect("write");
        let mut raw = String::new();
        stream.read_to_string(&mut raw).expect("read");
        raw
    }

    /// Sends one raw request and returns the status code and body.
    fn exchange(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, String) {
        let raw = self.exchange_raw(method, path, headers, body);
        let status = raw
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse().ok())
            .expect("status code");
        let body = raw
            .split_once("\r\n\r\n")
            .map_or("", |(_, b)| b)
            .to_string();
        (status, body)
    }

    /// POSTs a JSON-RPC message to `/mcp` with loopback headers.
    fn post(&self, message: &Value) -> (u16, String) {
        self.post_in(message, None)
    }

    /// POSTs a JSON-RPC message to `/mcp`, inside `session` when given.
    fn post_in(&self, message: &Value, session: Option<&str>) -> (u16, String) {
        let host = format!("127.0.0.1:{}", self.port);
        let mut headers = vec![
            ("Host", host.as_str()),
            ("Content-Type", "application/json"),
        ];
        if let Some(id) = session {
            headers.push(("Mcp-Session-Id", id));
        }
        self.exchange("POST", "/mcp", &headers, &message.to_string())
    }

    /// Sends `initialize` without a session and returns the session id of
    /// the reply.
    ///
    /// # Panics
    ///
    /// Panics when the reply carries no `Mcp-Session-Id` header.
    fn open_session(&self) -> String {
        let host = format!("127.0.0.1:{}", self.port);
        let message = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}});
        let raw = self.exchange_raw("POST", "/mcp", &[("Host", &host)], &message.to_string());
        raw.lines()
            .find_map(|line| line.strip_prefix("Mcp-Session-Id: "))
            .unwrap_or_else(|| panic!("no session id in {raw}"))
            .to_string()
    }

    /// Calls a tool inside `session` and returns its error flag and text.
    fn call_in(&self, session: &str, name: &str, arguments: Value) -> (bool, String) {
        let message = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}});
        let (status, body) = self.post_in(&message, Some(session));
        assert_eq!(status, 200, "{body}");
        let reply: Value = serde_json::from_str(&body).expect("JSON body");
        let result = &reply["result"];
        (
            result["isError"].as_bool().unwrap_or(false),
            result["content"][0]["text"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        )
    }
}

impl Drop for HttpServer {
    /// Stops the server process.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// initialize and tools/list work over POST /mcp.
#[test]
fn initialize_and_list_tools() {
    let server = HttpServer::start();
    let (status, body) = server.post(&json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {"protocolVersion": "2025-06-18", "capabilities": {},
                   "clientInfo": {"name": "t", "version": "0"}}
    }));
    assert_eq!(status, 200);
    let reply: Value = serde_json::from_str(&body).expect("JSON body");
    assert_eq!(reply["result"]["serverInfo"]["name"], "hermit-mcp");

    let (status, body) =
        server.post(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    assert_eq!((status, body.as_str()), (202, ""));

    let (status, body) = server.post(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
    assert_eq!(status, 200);
    let reply: Value = serde_json::from_str(&body).expect("JSON body");
    let tools = reply["result"]["tools"].as_array().expect("tools");
    assert!(tools.iter().any(|t| t["name"] == "run"));
    assert!(tools.len() >= 15);
}

/// Hosts and origins outside loopback are refused; other paths and methods are rejected.
#[test]
fn rejects_rebinding_and_wrong_routes() {
    let server = HttpServer::start();
    let message = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}).to_string();
    let host = format!("127.0.0.1:{}", server.port);

    let (status, _) = server.exchange("POST", "/mcp", &[("Host", "evil.example")], &message);
    assert_eq!(status, 403);
    let (status, _) = server.exchange(
        "POST",
        "/mcp",
        &[("Host", &host), ("Origin", "http://evil.example")],
        &message,
    );
    assert_eq!(status, 403);
    let (status, _) = server.exchange(
        "POST",
        "/mcp",
        &[("Host", &host), ("Origin", "http://localhost:3000")],
        &message,
    );
    assert_eq!(status, 200);
    let (status, _) = server.exchange("GET", "/mcp", &[("Host", &host)], "");
    assert_eq!(status, 405);
    let (status, _) = server.exchange("POST", "/elsewhere", &[("Host", &host)], &message);
    assert_eq!(status, 404);
}

/// The page ids of the browser once `done` accepts them, or the last ones
/// seen after two seconds; closing a target takes a moment to show.
fn pages_when(endpoint: &str, done: impl Fn(&[String]) -> bool) -> Vec<String> {
    let mut ids = common::page_ids(endpoint);
    for _ in 0..40 {
        if done(&ids) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        ids = common::page_ids(endpoint);
    }
    ids
}

/// Extracts the id of the tab a `tab_open` reply names.
fn opened_tab(text: &str) -> String {
    text.split("tab: ")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap_or_else(|| panic!("no tab in {text}"))
        .to_string()
}

/// HTTP sessions own separate tabs: they do not see or touch each other's
/// or the browser's own, can adopt a pre-existing tab, and closing a session
/// closes only the tabs it opened.
#[test]
fn http_sessions_own_separate_tabs() {
    let chromium = common::Chromium::start();
    let existing = common::page_ids(&chromium.endpoint);
    assert_eq!(existing.len(), 1, "{existing:?}");
    let server = HttpServer::start_at(&chromium.endpoint);
    let (a, b) = (server.open_session(), server.open_session());
    assert_ne!(a, b);
    let url = format!("{}/login.html", common::base_url());

    let (failed, text) = server.call_in(&a, "tab_open", json!({"url": url}));
    assert!(!failed, "{text}");
    let tab_a = opened_tab(&text);
    let (failed, text) = server.call_in(&b, "tab_open", json!({"url": url}));
    assert!(!failed, "{text}");
    let tab_b = opened_tab(&text);

    let (_, listed) = server.call_in(&a, "tab_list", json!({}));
    assert!(
        listed.contains(&tab_a) && !listed.contains(&tab_b),
        "{listed}"
    );
    assert!(!listed.contains(&existing[0]), "{listed}");
    let (_, listed) = server.call_in(&b, "tab_list", json!({}));
    assert!(
        listed.contains(&tab_b) && !listed.contains(&tab_a),
        "{listed}"
    );

    let (failed, text) = server.call_in(&b, "snapshot", json!({"tab": tab_a}));
    assert!(failed && text.contains("tab_adopt"), "{text}");
    let (failed, text) = server.call_in(&b, "tab_close", json!({"id": tab_a}));
    assert!(failed && text.contains("tab_adopt"), "{text}");
    let (failed, text) = server.call_in(&b, "tab_close", json!({"id": existing[0]}));
    assert!(failed, "{text}");

    let (_, all) = server.call_in(&b, "tab_list", json!({"all": true}));
    assert!(all.contains(&tab_a) && all.contains(&existing[0]), "{all}");
    let (failed, text) = server.call_in(&b, "tab_adopt", json!({"id": existing[0]}));
    assert!(!failed, "{text}");
    let (failed, text) = server.call_in(&b, "snapshot", json!({"tab": existing[0]}));
    assert!(!failed, "{text}");

    let host = format!("127.0.0.1:{}", server.port);
    let delete = |id: &str| {
        server.exchange(
            "DELETE",
            "/mcp",
            &[("Host", &host), ("Mcp-Session-Id", id)],
            "",
        )
    };
    assert_eq!(delete(&a).0, 200);
    let open = pages_when(&chromium.endpoint, |ids| !ids.contains(&tab_a));
    assert!(!open.contains(&tab_a) && open.contains(&tab_b), "{open:?}");
    assert_eq!(delete(&b).0, 200);
    assert_eq!(
        pages_when(&chromium.endpoint, |ids| !ids.contains(&tab_b)),
        existing
    );
    assert_eq!(delete(&b).0, 404);
    let ping = json!({"jsonrpc": "2.0", "id": 3, "method": "ping"});
    assert_eq!(server.post_in(&ping, Some(&a)).0, 404);
}
