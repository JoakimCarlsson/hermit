//! Shared support for the integration tests and the benchmark: a fixture HTTP
//! server, a headless Chromium, and a blocking MCP client over stdio.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Address of the fixture server, started on first use.
static SERVER: OnceLock<SocketAddr> = OnceLock::new();

/// Counter making directory names unique within the process.
static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// How long a reply from the server may take.
const REPLY_TIMEOUT: Duration = Duration::from_secs(120);

/// The longest a `slow-` request waits for the gate to open, so a test that
/// forgets to open it cannot hang the server for good.
const GATE_PATIENCE: Duration = Duration::from_secs(60);

/// Whether requests for `slow-` files may be answered; they wait while it is `false`.
static SLOW_GATE: (Mutex<bool>, Condvar) = (Mutex::new(true), Condvar::new());

/// Makes requests for `slow-` files wait until [`open_slow_gate`] is called.
pub fn close_slow_gate() {
    *SLOW_GATE.0.lock().expect("gate lock") = false;
}

/// Lets requests for `slow-` files, waiting or new, be answered.
pub fn open_slow_gate() {
    *SLOW_GATE.0.lock().expect("gate lock") = true;
    SLOW_GATE.1.notify_all();
}

/// Blocks the calling server thread while the gate is closed, for at most
/// [`GATE_PATIENCE`].
fn wait_for_slow_gate() {
    let guard = SLOW_GATE.0.lock().expect("gate lock");
    let _ = SLOW_GATE
        .1
        .wait_timeout_while(guard, GATE_PATIENCE, |open| !*open)
        .expect("gate wait");
}

/// Directory holding the fixtures.
fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Scratch directory (never `/tmp`), created on demand.
pub fn scratch_dir() -> PathBuf {
    let home = std::env::home_dir().expect("the home directory is known");
    let dir = home.join(".cache").join("scratch").join("hermit");
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

/// Short directory used as `TMPDIR` of child processes (socket paths are length-limited).
pub fn short_tmp() -> PathBuf {
    let dir = scratch_dir().join("t");
    std::fs::create_dir_all(&dir).expect("create tmp dir");
    dir
}

/// A fresh, unique profile directory path below the scratch directory.
pub fn profile_path(label: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    scratch_dir().join(format!("mcp-{label}-{}-{n}", std::process::id()))
}

/// Reads the request line and headers from `reader`, then the body the
/// `Content-Length` header announces. Returns the method, the target and the
/// body text.
fn read_request(reader: &mut BufReader<TcpStream>) -> Option<(String, String, String)> {
    let mut request_line = String::new();
    reader.read_line(&mut request_line).ok()?;
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) if line == "\r\n" || line == "\n" => break,
            Ok(_) => {
                if let Some((name, value)) = line.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = value.trim().parse().unwrap_or(0);
                }
            }
        }
    }
    let mut body = vec![0u8; length];
    std::io::Read::read_exact(reader, &mut body).ok()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let target = parts.next().unwrap_or("/").to_string();
    Some((method, target, String::from_utf8_lossy(&body).into_owned()))
}

/// Builds a response with `status` line text, `content_type` and `body`.
fn respond(status: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend(body);
    out
}

/// Serves one HTTP connection: files of the fixture directory (HTML unless
/// the name ends in `.json`), `/echo` (answers the method and body as JSON),
/// `/status-N` (answers status N) and `slow-` files once the gate is open.
fn serve(mut stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let Some((method, target, body)) = read_request(&mut reader) else {
        return;
    };
    let path = target.split(['?', '#']).next().unwrap_or("/");
    let name = path.trim_start_matches('/');
    if name.starts_with("slow-") {
        wait_for_slow_gate();
    }
    let response = if name == "echo" {
        let reply = json!({"method": method, "body": body});
        respond("200 OK", "application/json", reply.to_string().as_bytes())
    } else if let Some(code) = name
        .strip_prefix("status-")
        .and_then(|code| code.parse::<u16>().ok())
    {
        respond(
            &format!("{code} Status"),
            "text/plain",
            format!("status {code}").as_bytes(),
        )
    } else {
        match std::fs::read(fixture_dir().join(name)) {
            Ok(body) if !name.contains("..") && !name.is_empty() => {
                let kind = if name.ends_with(".json") {
                    "application/json"
                } else {
                    "text/html; charset=utf-8"
                };
                respond("200 OK", kind, &body)
            }
            _ => {
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec()
            }
        }
    };
    let _ = stream.write_all(&response);
    let _ = stream.flush();
}

/// Base URL of the fixture server, starting it on first use.
pub fn base_url() -> String {
    let addr = SERVER.get_or_init(|| {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fixture server");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || serve(stream));
            }
        });
        addr
    });
    format!("http://{addr}")
}

/// The script of the one-call login: navigate, fill, click, return the heading.
pub fn login_script(url: &str) -> String {
    format!(
        r#"await page.navigate({url:?});
const user = await page.find({{role: "textbox", name: "Username"}});
const pass = await page.find({{role: "textbox", name: "Password"}});
await page.fill(user, "alice");
await page.fill(pass, "secret");
await page.click(await page.find({{role: "button", name: "Log in"}}));
await page.waitFor({{text: "Welcome"}});
return await page.evaluate("document.querySelector('h1').textContent");"#
    )
}

/// Path of the hermit helper: `$HERMIT_HELPER`, or the helper next to the
/// `hermit-mcp` binary of the same build (`build/debug` or `build/release`),
/// or else the one in the workspace's `build/debug`, in the platform's
/// layout (`hermit`, `hermit.exe` or `hermit.app`).
pub fn helper_path() -> PathBuf {
    if let Some(path) = std::env::var_os("HERMIT_HELPER") {
        return PathBuf::from(path);
    }
    let beside = mcp_binary()
        .parent()
        .and_then(hermit_engine::launcher::helper_in);
    beside.unwrap_or_else(|| {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../build/debug");
        hermit_engine::launcher::helper_in(&dir).unwrap_or_else(|| dir.join("hermit"))
    })
}

/// Absolute path of the fixture file `name`.
pub fn fixture_file(name: &str) -> PathBuf {
    fixture_dir().join(name)
}

/// Path of the `hermit-mcp` binary: the one cargo built for tests; for an
/// example (which cargo gives no such variable), the one in the profile
/// directory the example itself was built in; else `build/debug/hermit-mcp`.
pub fn mcp_binary() -> PathBuf {
    if let Some(path) = option_env!("CARGO_BIN_EXE_hermit-mcp") {
        return PathBuf::from(path);
    }
    let name = format!("hermit-mcp{}", std::env::consts::EXE_SUFFIX);
    let sibling = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join(&name)))
        .filter(|path| path.is_file());
    sibling.unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../build/debug")
            .join(&name)
    })
}

/// Tells whether any process still has `needle` on its command line.
#[cfg(unix)]
pub fn process_alive(needle: &str) -> bool {
    Command::new("pgrep")
        .arg("-f")
        .arg(needle)
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Tells whether any process still has `needle` on its command line.
#[cfg(windows)]
pub fn process_alive(needle: &str) -> bool {
    Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &windows_process_query(needle, "if ($p) { exit 0 } else { exit 1 }"),
        ])
        .stdout(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Builds a PowerShell command that sets `$p` to the processes whose command
/// line contains `needle`, then runs `then`.
#[cfg(windows)]
fn windows_process_query(needle: &str, then: &str) -> String {
    let needle = needle.replace('\'', "''");
    format!(
        "$p = Get-CimInstance Win32_Process | Where-Object {{ $_.CommandLine -and $_.CommandLine.Contains('{needle}') -and $_.ProcessId -ne $PID }}; {then}"
    )
}

/// Kills every process that has `needle` on its command line.
#[cfg(unix)]
pub fn kill_matching(needle: &str) {
    let _ = Command::new("pkill").arg("-f").arg(needle).status();
}

/// Kills every process that has `needle` on its command line.
#[cfg(windows)]
pub fn kill_matching(needle: &str) {
    let _ = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &windows_process_query(
                needle,
                "$p | ForEach-Object { Stop-Process -Id $_.ProcessId -Force }",
            ),
        ])
        .stdout(Stdio::null())
        .status();
}

/// A headless Chromium started for a test; killed and cleaned up on drop.
pub struct Chromium {
    /// The browser process.
    child: Child,
    /// Its profile directory.
    profile: PathBuf,
    /// Its CDP endpoint.
    pub endpoint: String,
}

impl Chromium {
    /// Starts `/usr/bin/chromium` (or `$HERMIT_TEST_BROWSER`) headless and waits for its DevTools port.
    ///
    /// # Panics
    ///
    /// Panics when the browser does not start within 30 seconds.
    pub fn start() -> Chromium {
        let binary =
            std::env::var("HERMIT_TEST_BROWSER").unwrap_or_else(|_| "/usr/bin/chromium".into());
        let profile = profile_path("chromium");
        std::fs::create_dir_all(&profile).expect("create profile");
        let mut child = Command::new(binary)
            .args([
                "--headless=new",
                "--remote-debugging-port=0",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-gpu",
                "--disable-dev-shm-usage",
                "--disable-extensions",
                "--disable-background-networking",
                "--no-sandbox",
            ])
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("about:blank")
            .env("TMPDIR", short_tmp())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("launch chromium");
        let port_file = profile.join("DevToolsActivePort");
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Ok(text) = std::fs::read_to_string(&port_file)
                && let Some(port) = text
                    .lines()
                    .next()
                    .and_then(|l| l.trim().parse::<u16>().ok())
            {
                return Chromium {
                    child,
                    profile,
                    endpoint: format!("http://127.0.0.1:{port}"),
                };
            }
            assert!(Instant::now() < deadline, "chromium did not start");
            if child.try_wait().ok().flatten().is_some() {
                panic!("chromium exited early");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Chromium {
    /// Kills the browser and its helpers and removes the profile.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        kill_matching(&self.profile.display().to_string());
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

/// The parts of a `tools/call` reply the tests care about.
#[derive(Debug, Clone)]
pub struct ToolReply {
    /// Text of the first content block.
    pub text: String,
    /// The `isError` flag.
    pub is_error: bool,
    /// Number of image content blocks.
    pub images: usize,
    /// Bytes of the serialized tool name and arguments that were sent.
    pub request_bytes: usize,
}

/// A blocking MCP client talking to a `hermit-mcp` child over stdio.
pub struct McpClient {
    /// The server process.
    child: Child,
    /// Its stdin, `None` once closed.
    stdin: Option<ChildStdin>,
    /// Lines the reader thread took from its stdout.
    lines: Receiver<String>,
    /// Id of the next request.
    next_id: u64,
}

/// Extracts a [`ToolReply`] from a `tools/call` reply object.
///
/// # Panics
///
/// Panics when the reply is a JSON-RPC error or malformed.
fn tool_reply(reply: &Value, request_bytes: usize) -> ToolReply {
    let result = &reply["result"];
    assert!(result.is_object(), "tools/call failed: {reply}");
    let content = result["content"].as_array().expect("content array");
    ToolReply {
        text: content[0]["text"].as_str().unwrap_or("").to_string(),
        is_error: result["isError"].as_bool().unwrap_or(false),
        images: content.iter().filter(|c| c["type"] == "image").count(),
        request_bytes,
    }
}

impl McpClient {
    /// Starts `hermit-mcp` with `args`; its stderr is discarded.
    ///
    /// # Panics
    ///
    /// Panics when the process cannot be started.
    pub fn spawn(args: &[String]) -> McpClient {
        McpClient::spawn_command(&mcp_binary().display().to_string(), args)
    }

    /// Starts any stdio MCP server `program` with `args`, in the scratch
    /// directory; its stderr is discarded.
    ///
    /// # Panics
    ///
    /// Panics when the process cannot be started.
    pub fn spawn_command(program: &str, args: &[String]) -> McpClient {
        let mut child = Command::new(program)
            .args(args)
            .current_dir(scratch_dir())
            .env("TMPDIR", short_tmp())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|error| panic!("start {program}: {error}"));
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("stdout");
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        McpClient {
            child,
            stdin,
            lines,
            next_id: 1,
        }
    }

    /// Writes one message line.
    fn send(&mut self, message: &Value) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{message}").expect("write to hermit-mcp");
        stdin.flush().expect("flush");
    }

    /// Sends a request and returns the full reply object, skipping
    /// notifications and anything else the server writes in between.
    ///
    /// # Panics
    ///
    /// Panics when no reply with the same id arrives in two minutes.
    pub fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let deadline = Instant::now() + REPLY_TIMEOUT;
        loop {
            let line = self
                .lines
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("reply from the MCP server");
            if let Ok(reply) = serde_json::from_str::<Value>(&line)
                && reply["id"] == id
            {
                return reply;
            }
        }
    }

    /// Sends a notification.
    pub fn notify(&mut self, method: &str) {
        self.send(&json!({"jsonrpc": "2.0", "method": method}));
    }

    /// Performs the `initialize` handshake and returns the result.
    pub fn initialize(&mut self) -> Value {
        let reply = self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "hermit-mcp-tests", "version": "0"},
            }),
        );
        self.notify("notifications/initialized");
        reply["result"].clone()
    }

    /// Calls a tool and returns its text, error flag and sizes.
    pub fn call_tool(&mut self, name: &str, arguments: Value) -> ToolReply {
        let request_bytes = name.len() + arguments.to_string().len();
        let reply = self.request("tools/call", json!({"name": name, "arguments": arguments}));
        tool_reply(&reply, request_bytes)
    }

    /// Writes several `tools/call` requests in one write, without waiting
    /// for replies, then reads the replies in the order they arrive.
    ///
    /// # Panics
    ///
    /// Panics when a reply is missing or its id is out of request order.
    pub fn pipeline_tools(&mut self, calls: &[(&str, Value)]) -> Vec<ToolReply> {
        let first_id = self.next_id;
        let mut batch = String::new();
        for (name, arguments) in calls {
            let id = self.next_id;
            self.next_id += 1;
            let message = json!({"jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": {"name": name, "arguments": arguments}});
            batch.push_str(&format!("{message}\n"));
        }
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin
            .write_all(batch.as_bytes())
            .expect("write to hermit-mcp");
        stdin.flush().expect("flush");
        calls
            .iter()
            .enumerate()
            .map(|(offset, (name, arguments))| {
                let line = self
                    .lines
                    .recv_timeout(REPLY_TIMEOUT)
                    .expect("reply from hermit-mcp");
                let reply: Value = serde_json::from_str(&line).expect("reply is JSON");
                assert_eq!(reply["id"], first_id + offset as u64, "reply order");
                tool_reply(&reply, name.len() + arguments.to_string().len())
            })
            .collect()
    }

    /// Closes stdin and waits for the server to exit, killing it after 30 seconds.
    ///
    /// Returns whether it exited by itself.
    pub fn finish(&mut self) -> bool {
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return true,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                _ => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    return false;
                }
            }
        }
    }
}

impl Drop for McpClient {
    /// Makes sure the server process is gone.
    fn drop(&mut self) {
        self.finish();
    }
}

/// Fetches `path` from a DevTools HTTP endpoint such as `http://127.0.0.1:9222` and parses the JSON body.
///
/// # Panics
///
/// Panics when the endpoint cannot be reached or does not answer JSON.
pub fn devtools_json(endpoint: &str, path: &str) -> Value {
    let address = endpoint.trim_start_matches("http://");
    let mut stream = TcpStream::connect(address).expect("connect to devtools");
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )
    .expect("send request");
    let mut reader = BufReader::new(stream);
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("read header");
        let line = line.trim().to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("content-length:") {
            length = value.trim().parse().expect("content length");
        }
    }
    let mut body = vec![0u8; length];
    std::io::Read::read_exact(&mut reader, &mut body).expect("read body");
    serde_json::from_slice(&body).expect("devtools answers JSON")
}

/// Ids of the page targets of a DevTools endpoint.
///
/// # Panics
///
/// Panics under the conditions of [`devtools_json`].
pub fn page_ids(endpoint: &str) -> Vec<String> {
    devtools_json(endpoint, "/json/list")
        .as_array()
        .expect("target list")
        .iter()
        .filter(|target| target["type"] == "page")
        .filter_map(|target| target["id"].as_str().map(String::from))
        .collect()
}
