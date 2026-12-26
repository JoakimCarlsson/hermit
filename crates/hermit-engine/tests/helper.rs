//! End-to-end tests: they start the real `hermit` helper (and thus Chromium).

#![cfg(feature = "cef")]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once};
use std::time::{Duration, Instant};

use hermit_engine::cdp;
use hermit_engine::launcher::{Helper, HelperOptions, Mode};
use hermit_engine::netlog;
use hermit_engine::protocol::{self, HelperMessage, HostMessage, Navigate, Resize};

/// Path of the helper: the bundle `hermit.app` next to the binary cargo built
/// for these tests on macOS, that binary itself elsewhere.
fn helper_binary() -> PathBuf {
    let built = PathBuf::from(env!("CARGO_BIN_EXE_hermit"));
    built
        .parent()
        .and_then(hermit_engine::launcher::helper_in)
        .unwrap_or(built)
}

/// Points `TMPDIR` at a short scratch directory once, and returns the scratch root.
///
/// Chromium puts its singleton socket below `$TMPDIR`, and socket paths are
/// limited to about 100 bytes, so the directory has to be short. Every test
/// calls this before it starts anything, and the `Once` keeps the environment
/// change ahead of all of them.
fn scratch_root() -> PathBuf {
    static INIT: Once = Once::new();
    let home = std::env::home_dir().expect("the home directory is known");
    let root = home.join(".cache").join("scratch").join("hermit");
    INIT.call_once(|| {
        let tmp = root.join("t");
        std::fs::create_dir_all(&tmp).unwrap();
        unsafe { std::env::set_var("TMPDIR", tmp) };
    });
    root
}

/// A throwaway profile directory below `~/.cache/scratch/hermit`, removed on drop.
struct ScratchProfile(PathBuf);

impl ScratchProfile {
    /// Creates the path for a profile called `name` (the helper creates the directory).
    fn new(name: &str) -> Self {
        let dir = scratch_root().join(format!("engine-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Self(dir)
    }

    /// Returns the profile directory.
    fn path(&self) -> PathBuf {
        self.0.clone()
    }
}

impl Drop for ScratchProfile {
    /// Deletes the profile directory.
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Builds launcher options for the test helper.
fn options(mode: Mode, profile: &ScratchProfile) -> HelperOptions {
    HelperOptions {
        mode,
        profile_dir: Some(profile.path()),
        width: 800,
        height: 600,
        helper_path: Some(helper_binary()),
        adblock: false,
        ..HelperOptions::default()
    }
}

/// Reports whether a process with this id still exists.
#[cfg(unix)]
fn process_exists(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// Reports whether a process with this id still exists.
#[cfg(windows)]
fn process_exists(pid: u32) -> bool {
    Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()))
}

/// Kills the process `pid` at once, without letting it clean up.
#[cfg(unix)]
fn kill_hard(pid: u32) {
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
}

/// Kills the process `pid` at once, without letting it clean up.
#[cfg(windows)]
fn kill_hard(pid: u32) {
    let status = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "taskkill failed: {status:?}");
}

/// How long the privacy test lets the helper idle; Chromium's vendor
/// background requests all start within the first few seconds.
const PRIVACY_IDLE: Duration = Duration::from_secs(12);

/// Vendor hosts that a quiet helper must never contact.
const VENDOR_HOSTS: &[&str] = &[
    "google.com",
    "googleapis.com",
    "gstatic.com",
    "gvt1.com",
    "gvt2.com",
    "googleusercontent.com",
];

/// Runs the helper on `about:blank` with the given vendor-service setting and
/// returns the hosts its net-log shows.
fn idle_hosts(allow_vendor_services: bool, name: &str) -> netlog::Report {
    let profile = ScratchProfile::new(name);
    let log = scratch_root().join(format!("engine-test-{}-{name}.json", std::process::id()));
    let helper = Helper::spawn(HelperOptions {
        net_log: Some(log.clone()),
        allow_vendor_services,
        ..options(Mode::Headless, &profile)
    })
    .unwrap();
    std::thread::sleep(PRIVACY_IDLE);
    helper.shutdown().unwrap();
    let text = std::fs::read_to_string(&log);
    let _ = std::fs::remove_file(&log);
    netlog::parse(&text.unwrap()).unwrap()
}

/// Reports whether `host` is the operating system's proxy auto-discovery
/// lookup (`wpad` on Windows), which Chromium makes through the system
/// resolver and which contacts no vendor.
fn is_os_proxy_discovery(host: &str) -> bool {
    cfg!(windows) && host == "wpad"
}

/// With the defaults, an idle helper on `about:blank` contacts no host at all.
#[test]
fn idle_helper_contacts_no_vendor_host() {
    let report = idle_hosts(false, "quiet");
    assert!(report.events > 0, "the net-log is empty");
    assert!(
        netlog::hosts_matching(&report, VENDOR_HOSTS).is_empty(),
        "vendor hosts contacted: {:?}",
        report.hosts.keys().collect::<Vec<_>>()
    );
    let hosts: Vec<_> = report
        .hosts
        .keys()
        .filter(|host| !is_os_proxy_discovery(host))
        .collect();
    assert!(hosts.is_empty(), "hosts contacted: {hosts:?}");
}

/// Answers every connection on `listener` with a tiny HTML page until `stop` is set.
fn serve_pages(listener: TcpListener, stop: Arc<AtomicBool>) {
    listener.set_nonblocking(true).unwrap();
    let body = "<title>x</title>hi";
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    while !stop.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                stream.set_nonblocking(false).unwrap();
                let mut buffer = [0u8; 2048];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(response.as_bytes());
            }
            Err(_) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
}

/// The net-log flag records requests: a page on a local server shows up in it.
#[test]
fn net_log_records_requests() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let stop = Arc::new(AtomicBool::new(false));
    let server = std::thread::spawn({
        let stop = Arc::clone(&stop);
        move || serve_pages(listener, stop)
    });
    let profile = ScratchProfile::new("netlog");
    let log = scratch_root().join(format!("engine-test-{}-netlog.json", std::process::id()));
    let helper = Helper::spawn(HelperOptions {
        net_log: Some(log.clone()),
        url: Some(format!("http://127.0.0.1:{port}/")),
        ..options(Mode::Headless, &profile)
    })
    .unwrap();
    std::thread::sleep(Duration::from_secs(3));
    helper.shutdown().unwrap();
    stop.store(true, Ordering::SeqCst);
    server.join().unwrap();
    let text = std::fs::read_to_string(&log);
    let _ = std::fs::remove_file(&log);
    let report = netlog::parse(&text.unwrap()).unwrap();
    assert!(report.hosts.contains_key("127.0.0.1"), "{:?}", report.hosts);
}

/// Headless mode announces CDP, serves `/json/version`, and shuts down cleanly.
#[test]
fn headless_serves_cdp_and_shuts_down() {
    let profile = ScratchProfile::new("headless");
    let helper = Helper::spawn(options(Mode::Headless, &profile)).unwrap();
    assert!(helper.cdp_endpoint().starts_with("http://127.0.0.1:"));
    assert!(helper.ws_url().starts_with("ws://127.0.0.1:"));
    assert_eq!(helper.ready().mode, Mode::Headless);
    let version = cdp::http_get(helper.cdp_port(), "/json/version").unwrap();
    assert!(version.contains("webSocketDebuggerUrl"));
    assert!(version.contains("Chrome"));
    let pid = helper.pid();
    helper.shutdown().unwrap();
    assert!(!process_exists(pid), "helper {pid} outlived shutdown");
}

/// Offscreen mode paints frames of the size the host asked for.
#[test]
fn offscreen_delivers_frames_of_the_requested_size() {
    let profile = ScratchProfile::new("offscreen");
    let mut helper = Helper::spawn(options(Mode::Offscreen, &profile)).unwrap();
    helper
        .send(&HostMessage::Navigate(Navigate {
            url: "data:text/html,<body style='background:%23c33'>hermit</body>".into(),
        }))
        .unwrap();
    helper
        .send(&HostMessage::Resize(Resize {
            width: 640,
            height: 480,
            device_scale_factor: 1.0,
        }))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut found = None;
    while found.is_none() && Instant::now() < deadline {
        if let Some(HelperMessage::Frame(frame)) =
            helper.recv_timeout(Duration::from_millis(500)).unwrap()
            && (frame.width, frame.height) == (640, 480)
        {
            found = Some(frame);
        }
    }
    let frame = found.expect("a 640x480 frame arrives");
    assert_eq!(frame.pixels.len(), 640 * 480 * 4);
    assert_eq!(frame.stride, 640 * 4);
    helper.shutdown().unwrap();
}

/// SIGTERM makes the helper send `closed` and exit with status 0.
#[cfg(unix)]
#[test]
fn sigterm_closes_the_helper_cleanly() {
    let profile = ScratchProfile::new("sigterm");
    let mut child = Command::new(helper_binary())
        .arg("--no-adblock")
        .arg("--profile")
        .arg(profile.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let first = protocol::read_helper(&mut stdout).unwrap().unwrap();
    assert!(matches!(first, HelperMessage::Ready(_)));
    let pid = child.id();
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
    let mut closed = false;
    while let Some(message) = protocol::read_helper(&mut stdout).unwrap() {
        closed |= matches!(message, HelperMessage::Closed(_));
    }
    let status = child.wait().unwrap();
    assert!(closed, "no closed message after SIGTERM");
    assert!(status.success(), "exit status {status:?}");
}

/// Closing the helper's stdin shuts it down.
#[test]
fn stdin_eof_shuts_the_helper_down() {
    let profile = ScratchProfile::new("eof");
    let mut child = Command::new(helper_binary())
        .arg("--no-adblock")
        .arg("--profile")
        .arg(profile.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let first = protocol::read_helper(&mut stdout).unwrap().unwrap();
    assert!(
        matches!(first, HelperMessage::Ready(_)),
        "first message: {first:?}"
    );
    drop(child.stdin.take());
    while protocol::read_helper(&mut stdout).unwrap().is_some() {}
    let status = child.wait().unwrap();
    assert!(status.success(), "exit status {status:?}");
}

/// Sends one CDP command on a page websocket and returns its `result`.
///
/// # Panics
///
/// Panics when the socket fails or the browser answers with an error.
fn cdp_call(
    socket: &mut tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>,
    id: u64,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let request = serde_json::json!({"id": id, "method": method, "params": params});
    socket
        .send(tungstenite::Message::text(request.to_string()))
        .unwrap();
    loop {
        let tungstenite::Message::Text(text) = socket.read().unwrap() else {
            continue;
        };
        let value: serde_json::Value = serde_json::from_str(text.as_str()).unwrap();
        if value["id"] == id {
            assert!(value.get("error").is_none(), "{method}: {value}");
            return value["result"].clone();
        }
    }
}

/// A right click reaches the page as a `contextmenu` event while CEF logs no
/// default-menu error, since the windowless helper has no window to show one in.
#[test]
fn right_click_fires_contextmenu_without_menu_errors() {
    let profile = ScratchProfile::new("contextmenu");
    let stderr_path = scratch_root().join(format!("engine-test-{}-menu.err", std::process::id()));
    let mut child = Command::new(helper_binary())
        .arg("--no-adblock")
        .arg("--profile")
        .arg(profile.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&stderr_path).unwrap())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let Some(HelperMessage::Ready(ready)) = protocol::read_helper(&mut stdout).unwrap() else {
        panic!("first message is not ready");
    };
    let list = cdp::http_get(ready.cdp_port, "/json/list").unwrap();
    let list: serde_json::Value = serde_json::from_str(&list).unwrap();
    let url = list
        .as_array()
        .unwrap()
        .iter()
        .find(|target| target["type"] == "page")
        .and_then(|target| target["webSocketDebuggerUrl"].as_str())
        .unwrap()
        .to_string();
    let (mut socket, _) = tungstenite::connect(url).unwrap();
    cdp_call(
        &mut socket,
        1,
        "Runtime.evaluate",
        serde_json::json!({"expression": "window.menus = 0; document.addEventListener('contextmenu', () => window.menus++)"}),
    );
    for (id, kind) in [(2, "mousePressed"), (3, "mouseReleased")] {
        cdp_call(
            &mut socket,
            id,
            "Input.dispatchMouseEvent",
            serde_json::json!({"type": kind, "x": 100, "y": 100, "button": "right", "clickCount": 1}),
        );
    }
    std::thread::sleep(Duration::from_millis(500));
    let menus = cdp_call(
        &mut socket,
        4,
        "Runtime.evaluate",
        serde_json::json!({"expression": "window.menus", "returnByValue": true}),
    );
    assert_eq!(menus["result"]["value"], 1, "{menus}");
    drop(socket);
    drop(child.stdin.take());
    while protocol::read_helper(&mut stdout).unwrap().is_some() {}
    assert!(child.wait().unwrap().success());
    let stderr = std::fs::read_to_string(&stderr_path).unwrap();
    let _ = std::fs::remove_file(&stderr_path);
    assert!(!stderr.contains("context menu"), "{stderr}");
}

/// Opens a CDP socket on the first page target of a running helper.
///
/// # Panics
///
/// Panics when the helper has no page target or the socket cannot connect.
fn first_page_socket(
    port: u16,
) -> tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>> {
    let list = cdp::http_get(port, "/json/list").unwrap();
    let list: serde_json::Value = serde_json::from_str(&list).unwrap();
    let url = list
        .as_array()
        .unwrap()
        .iter()
        .find(|target| target["type"] == "page")
        .and_then(|target| target["webSocketDebuggerUrl"].as_str())
        .unwrap()
        .to_string();
    tungstenite::connect(url).unwrap().0
}

/// The CEF runtime decodes H.264 and AAC, so it is the codec-enabled build of
/// `scripts/fetch-cef.sh` and not the official one that cef-dll-sys would fetch.
#[test]
fn runtime_decodes_h264_and_aac() {
    let profile = ScratchProfile::new("codecs");
    let helper = Helper::spawn(options(Mode::Headless, &profile)).unwrap();
    let mut socket = first_page_socket(helper.cdp_port());
    let supported = cdp_call(
        &mut socket,
        1,
        "Runtime.evaluate",
        serde_json::json!({
            "expression": "MediaSource.isTypeSupported('video/mp4; codecs=\"avc1.42E01E, mp4a.40.2\"')",
            "returnByValue": true
        }),
    );
    drop(socket);
    helper.shutdown().unwrap();
    assert_eq!(supported["result"]["value"], true, "{supported}");
}

/// A persistent cookie set a few seconds before the helper is killed with
/// SIGKILL is still in the profile afterwards, because the helper flushes the
/// cookie store every few seconds instead of leaving it to Chromium's 30-second
/// batches.
#[cfg_attr(
    windows,
    ignore = "on Windows a cookie set seconds before taskkill /F is not in the profile afterwards"
)]
#[test]
fn cookies_survive_a_kill() {
    let profile = ScratchProfile::new("cookie-kill");
    let helper = Helper::spawn(options(Mode::Headless, &profile)).unwrap();
    let mut socket = first_page_socket(helper.cdp_port());
    cdp_call(
        &mut socket,
        1,
        "Network.setCookie",
        serde_json::json!({
            "name": "kept", "value": "yes", "domain": "127.0.0.1", "path": "/",
            "expires": 4_102_444_800_u64
        }),
    );
    std::thread::sleep(Duration::from_secs(5));
    let pid = helper.pid();
    kill_hard(pid);
    drop(socket);
    drop(helper);
    let helper = Helper::spawn(options(Mode::Headless, &profile)).unwrap();
    let mut socket = first_page_socket(helper.cdp_port());
    let cookies = cdp_call(
        &mut socket,
        1,
        "Network.getAllCookies",
        serde_json::json!({}),
    );
    assert!(cookies.to_string().contains("kept"), "{cookies}");
    drop(socket);
    helper.shutdown().unwrap();
}
