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
        let mut child = Command::new(common::mcp_binary())
            .args(["--http", "0", "--cdp", "http://127.0.0.1:1"])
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

    /// Sends one raw request and returns the status code and body.
    fn exchange(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).expect("connect");
        let mut request = format!("{method} {path} HTTP/1.1\r\n");
        for (name, value) in headers {
            request.push_str(&format!("{name}: {value}\r\n"));
        }
        request.push_str(&format!("Content-Length: {}\r\n\r\n{body}", body.len()));
        stream.write_all(request.as_bytes()).expect("write");
        let mut raw = String::new();
        stream.read_to_string(&mut raw).expect("read");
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
        let host = format!("127.0.0.1:{}", self.port);
        self.exchange(
            "POST",
            "/mcp",
            &[("Host", &host), ("Content-Type", "application/json")],
            &message.to_string(),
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
