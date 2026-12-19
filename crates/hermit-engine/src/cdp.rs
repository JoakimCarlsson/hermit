//! Minimal `std`-only access to the HTTP side of a CDP endpoint.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

/// Asks the operating system for a currently free TCP port on 127.0.0.1.
///
/// The port is free when this returns; another process may still take it
/// before the caller binds it.
///
/// # Errors
///
/// Returns the I/O error when binding the probe socket fails.
pub fn pick_free_port() -> io::Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}

/// Returns the value of the `Content-Length` header in an HTTP header block.
fn content_length(head: &str) -> Option<usize> {
    head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        if name.eq_ignore_ascii_case("content-length") {
            value.trim().parse().ok()
        } else {
            None
        }
    })
}

/// Performs a plain HTTP/1.1 `GET` against `127.0.0.1:port` and returns the body.
///
/// The body ends at `Content-Length` bytes or when the server closes the
/// connection, whichever the response announces.
///
/// # Errors
///
/// Returns an I/O error when the connection fails, times out or the response is
/// not a `200` HTTP response.
pub fn http_get(port: u16, path: &str) -> io::Result<String> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let split = loop {
        if let Some(at) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
            break at;
        }
        let count = stream.read(&mut chunk)?;
        if count == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "no http header"));
        }
        raw.extend_from_slice(&chunk[..count]);
    };
    let head = String::from_utf8_lossy(&raw[..split]).into_owned();
    if !head.starts_with("HTTP/1.1 200") && !head.starts_with("HTTP/1.0 200") {
        let status = head.lines().next().unwrap_or_default();
        return Err(io::Error::other(format!("unexpected response: {status}")));
    }
    let mut body = raw[split + 4..].to_vec();
    while content_length(&head).is_none_or(|length| body.len() < length) {
        let count = stream.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..count]);
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

/// Fetches `/json/version` and returns its `webSocketDebuggerUrl`.
///
/// # Errors
///
/// Returns an I/O error when the request fails or the document has no
/// `webSocketDebuggerUrl` string.
pub fn browser_ws_url(port: u16) -> io::Result<String> {
    let body = http_get(port, "/json/version")?;
    let value: serde_json::Value = serde_json::from_str(&body)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    value
        .get("webSocketDebuggerUrl")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no webSocketDebuggerUrl"))
}

/// Polls [`browser_ws_url`] until it succeeds or the timeout passes.
///
/// # Errors
///
/// Returns the last error when the endpoint never came up in time.
pub fn wait_for_ws_url(port: u16, timeout: Duration) -> io::Result<String> {
    let deadline = Instant::now() + timeout;
    loop {
        match browser_ws_url(port) {
            Ok(url) => return Ok(url),
            Err(error) if Instant::now() >= deadline => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    /// Serves one canned HTTP response on a free port and returns the port.
    ///
    /// The request is read completely before answering, so closing the socket
    /// cannot reset the connection under the client.
    fn serve_once(response: &'static str) -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0u8; 256];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = stream.read(&mut buffer).unwrap();
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..count]);
            }
            stream.write_all(response.as_bytes()).unwrap();
        });
        port
    }

    /// The websocket URL is pulled out of a `/json/version` document.
    #[test]
    fn ws_url_is_extracted() {
        let port = serve_once(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"webSocketDebuggerUrl\":\"ws://127.0.0.1:1/devtools/browser/x\"}",
        );
        assert_eq!(
            browser_ws_url(port).unwrap(),
            "ws://127.0.0.1:1/devtools/browser/x"
        );
    }

    /// A non-200 answer is an error.
    #[test]
    fn error_status_is_an_error() {
        let port = serve_once("HTTP/1.1 404 Not Found\r\n\r\nnope");
        assert!(http_get(port, "/x").is_err());
    }

    /// A picked port can be bound right away.
    #[test]
    fn picked_port_is_bindable() {
        let port = pick_free_port().unwrap();
        assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok());
    }
}
