//! End-to-end tests of the built-in blocker: the real helper, a local fixture
//! server and a tiny filter list passed with `--adblock-list`. Nothing here
//! touches the internet.

#![cfg(feature = "cef")]

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

use hermit_engine::cdp;
use hermit_engine::launcher::{Helper, HelperOptions, Mode};
use hermit_engine::protocol::{AdblockAllowlist, HelperMessage, HostMessage, Navigate};
use serde_json::{Value, json};

/// A websocket to a page target.
type Socket = tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<TcpStream>>;

/// The filter list of the tests.
///
/// `||localhost^` blocks everything on the host `localhost`, which the page on
/// `127.0.0.1` sees as third party; the `@@` rule excepts one script; the
/// cosmetic rules hide a generic attribute selector, a class on `127.0.0.1`
/// only, and (through the scanner) a generic class and id.
const LIST: &str = "[Adblock Plus 2.0]\n\
||localhost^\n\
@@/exception-ok.js\n\
##div[data-sponsor]\n\
127.0.0.1##.hideme\n\
##.sponsor-class\n\
###sponsor-id\n";

/// A one-pixel GIF.
const GIF: &[u8] = &[
    0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 0x01, 0x00, 0x01, 0x00, 0x80, 0x00, 0x00, 0xff, 0xff, 0xff,
    0x00, 0x00, 0x00, 0x21, 0xf9, 0x04, 0x01, 0x00, 0x00, 0x00, 0x00, 0x2c, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x01, 0x00, 0x00, 0x02, 0x02, 0x44, 0x01, 0x00, 0x3b,
];

/// Path of the helper: the bundle `hermit.app` next to the binary cargo built
/// for these tests on macOS, that binary itself elsewhere.
fn helper_binary() -> PathBuf {
    let built = PathBuf::from(env!("CARGO_BIN_EXE_hermit"));
    built
        .parent()
        .and_then(hermit_engine::launcher::helper_in)
        .unwrap_or(built)
}

/// Points `TMPDIR` at a short scratch directory once and returns the scratch root.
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

/// A throwaway directory below the scratch root, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    /// Creates an empty directory called `name`.
    fn new(name: &str) -> Self {
        let dir = scratch_root().join(format!("adblock-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    /// Returns the directory.
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    /// Deletes the directory.
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The fixture web server: serves a few pages and remembers every path asked for.
struct Fixture {
    /// Port of the server on 127.0.0.1.
    port: u16,
    /// Paths requested so far, in order.
    hits: Arc<Mutex<Vec<String>>>,
    /// Set to stop the accept loop.
    stop: Arc<AtomicBool>,
}

impl Fixture {
    /// Starts the server on a free port.
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let hits = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (thread_hits, thread_stop) = (hits.clone(), stop.clone());
        std::thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let hits = thread_hits.clone();
                        std::thread::spawn(move || serve(stream, port, &hits));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        });
        Self { port, hits, stop }
    }

    /// Returns the paths requested so far, without their query strings.
    fn hits(&self) -> Vec<String> {
        self.hits.lock().unwrap().clone()
    }

    /// Reports whether `path` was requested.
    fn was_hit(&self, path: &str) -> bool {
        self.hits().iter().any(|hit| hit == path)
    }

    /// Forgets the recorded requests.
    fn clear(&self) {
        self.hits.lock().unwrap().clear();
    }

    /// Returns the address of `path` on the first-party host.
    fn first_party(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// Returns the address of `path` on the listed host.
    fn listed(&self, path: &str) -> String {
        format!("http://localhost:{}{path}", self.port)
    }
}

impl Drop for Fixture {
    /// Stops the accept loop.
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
    }
}

/// Answers one connection: records the path and writes the page for it.
fn serve(mut stream: TcpStream, port: u16, hits: &Mutex<Vec<String>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buffer = [0u8; 4096];
    let Ok(count) = stream.read(&mut buffer) else {
        return;
    };
    let text = String::from_utf8_lossy(&buffer[..count]).into_owned();
    let target = text.split_whitespace().nth(1).unwrap_or("/").to_string();
    let path = target.split('?').next().unwrap_or("/").to_string();
    if path != "/favicon.ico" {
        hits.lock().unwrap().push(path.clone());
    }
    let (kind, body): (&str, Vec<u8>) = match path.as_str() {
        "/ad.js" => ("application/javascript", b"window.adRan=1;".to_vec()),
        "/exception-ok.js" => ("application/javascript", b"window.okRan=1;".to_vec()),
        "/first.js" => ("application/javascript", b"window.firstRan=1;".to_vec()),
        "/ad.gif" => ("image/gif", GIF.to_vec()),
        "/frame.html" => ("text/html", b"<title>ad frame</title>ad".to_vec()),
        "/inner.html" => (
            "text/html",
            b"<div class=\"hideme\">inner</div><div data-sponsor>inner</div>".to_vec(),
        ),
        _ => ("text/html", page(port).into_bytes()),
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
}

/// Returns the main page: first-party and listed resources plus cosmetic targets.
fn page(port: u16) -> String {
    format!(
        "<!doctype html><title>fixture</title>\
<div id=\"a\" data-sponsor>sponsored</div>\
<div id=\"b\" class=\"hideme\">hidden by the host rule</div>\
<div id=\"d\" class=\"sponsor-class\">hidden by the class rule</div>\
<div id=\"sponsor-id\">hidden by the id rule</div>\
<div id=\"c\">normal</div>\
<script src=\"/first.js\"></script>\
<script src=\"http://localhost:{port}/ad.js\"></script>\
<script src=\"http://localhost:{port}/exception-ok.js\"></script>\
<img src=\"http://localhost:{port}/ad.gif\">\
<iframe id=\"f3\" src=\"http://localhost:{port}/frame.html\"></iframe>\
<iframe id=\"inner\" src=\"/inner.html\"></iframe>\
<script>window.addEventListener('load',function(){{window.__done=1}})</script>"
    )
}

/// Starts a helper with the test list (or without the blocker).
fn start_helper(scratch: &Scratch, adblock: bool) -> Helper {
    let list = scratch.path().join("list.txt");
    std::fs::write(&list, LIST).unwrap();
    Helper::spawn(HelperOptions {
        mode: Mode::Headless,
        profile_dir: Some(scratch.path().join("profile")),
        width: 800,
        height: 600,
        helper_path: Some(helper_binary()),
        adblock,
        adblock_lists: vec![list],
        ..HelperOptions::default()
    })
    .unwrap()
}

/// Opens a CDP socket on the helper's first page target.
fn page_socket(port: u16) -> Socket {
    let list = cdp::http_get(port, "/json/list").unwrap();
    let list: Value = serde_json::from_str(&list).unwrap();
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

/// A page under test: a CDP socket with a call counter.
struct Page {
    /// The websocket.
    socket: Socket,
    /// The next command id.
    next: u64,
}

impl Page {
    /// Connects to the first page target.
    fn connect(port: u16) -> Self {
        Self {
            socket: page_socket(port),
            next: 1,
        }
    }

    /// Evaluates `expression` and returns its JSON value.
    fn eval(&mut self, expression: &str) -> Value {
        let id = self.next;
        self.next += 1;
        let request = json!({"id": id, "method": "Runtime.evaluate",
            "params": {"expression": expression, "returnByValue": true}});
        self.socket
            .send(tungstenite::Message::text(request.to_string()))
            .unwrap();
        loop {
            let tungstenite::Message::Text(text) = self.socket.read().unwrap() else {
                continue;
            };
            let value: Value = serde_json::from_str(text.as_str()).unwrap();
            if value["id"] == id {
                return value["result"]["result"]["value"].clone();
            }
        }
    }

    /// Evaluates `expression` repeatedly until it is true, panicking after 20 s.
    fn wait_until(&mut self, expression: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if self.eval(expression) == json!(true) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        panic!("timed out waiting for {expression}");
    }
}

/// Navigates the first tab to `url` and waits for its load event; `round`
/// makes the address unique so an old document cannot be mistaken for the new one.
fn visit(helper: &mut Helper, page: &mut Page, url: &str, round: u32) {
    let url = format!("{url}?n={round}");
    helper
        .send(&HostMessage::Navigate(Navigate { url }))
        .unwrap();
    page.wait_until(&format!(
        "location.search==='?n={round}' && window.__done===1"
    ));
}

/// Waits until the generic class rule has hidden its target: the scan of
/// class names and ids answers a moment after the page's load event.
fn wait_until_hidden(page: &mut Page) {
    page.wait_until(
        "getComputedStyle(document.getElementById('d')).display==='none' \
         && getComputedStyle(document.getElementById('sponsor-id')).display==='none'",
    );
}

/// Gives the scan time to run on a page where nothing may be hidden.
fn wait_for_nothing() {
    std::thread::sleep(Duration::from_millis(1000));
}

/// What the page looks like after loading: which scripts ran and the computed
/// `display` of the cosmetic targets, in the page and in the first-party iframe.
fn observe(page: &mut Page) -> Value {
    page.eval(
        "(function(){var d=function(e){return e?getComputedStyle(e).display:'missing'};\
         var f=document.getElementById('inner').contentDocument;\
         return {ad:!!window.adRan,ok:!!window.okRan,first:!!window.firstRan,\
         attr:d(document.getElementById('a')),host:d(document.getElementById('b')),\
         cls:d(document.getElementById('d')),id:d(document.getElementById('sponsor-id')),\
         plain:d(document.getElementById('c')),\
         innerHost:d(f&&f.querySelector('.hideme')),innerAttr:d(f&&f.querySelector('[data-sponsor]'))}})()",
    )
}

/// Waits for a `blocked` message that reports `url` with at least `count`
/// blocked requests, and returns the count.
fn wait_for_count(helper: &Helper, url_prefix: &str, count: u64) -> u64 {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Some(HelperMessage::Blocked(blocked)) =
            helper.recv_timeout(Duration::from_millis(250)).unwrap()
            && let Some(tab) = blocked
                .tabs
                .iter()
                .find(|tab| tab.url.starts_with(url_prefix) && tab.blocked >= count)
        {
            return tab.blocked;
        }
    }
    panic!("no blocked message with {count} for {url_prefix}");
}

/// Third-party requests that match a rule are never sent, first-party ones and
/// `@@` exceptions load, cosmetic rules hide the page's and the iframe's
/// elements, and the blocked requests are counted.
#[test]
fn blocks_network_hides_elements_and_counts() {
    let scratch = Scratch::new("main");
    let fixture = Fixture::start();
    let mut helper = start_helper(&scratch, true);
    let mut page = Page::connect(helper.cdp_port());
    visit(
        &mut helper,
        &mut page,
        &fixture.first_party("/page.html"),
        1,
    );
    wait_until_hidden(&mut page);
    let seen = observe(&mut page);
    let hits = fixture.hits();
    for blocked in ["/ad.js", "/ad.gif", "/frame.html"] {
        assert!(
            !hits.contains(&blocked.to_string()),
            "{blocked} was requested: {hits:?}"
        );
    }
    for allowed in ["/page.html", "/first.js", "/exception-ok.js", "/inner.html"] {
        assert!(
            hits.contains(&allowed.to_string()),
            "{allowed} not requested: {hits:?}"
        );
    }
    assert_eq!(seen["ad"], false, "{seen}");
    assert_eq!(seen["ok"], true, "{seen}");
    assert_eq!(seen["first"], true, "{seen}");
    for hidden in ["attr", "host", "cls", "id", "innerHost", "innerAttr"] {
        assert_eq!(seen[hidden], "none", "{hidden}: {seen}");
    }
    assert_eq!(seen["plain"], "block", "{seen}");
    assert_eq!(
        wait_for_count(&helper, &fixture.first_party("/page.html"), 3),
        3
    );
    helper.shutdown().unwrap();
}

/// A document of a listed domain still loads when it is navigated to directly,
/// and its own page is not filtered as third party.
#[test]
fn main_document_of_a_listed_domain_loads() {
    let scratch = Scratch::new("document");
    let fixture = Fixture::start();
    let mut helper = start_helper(&scratch, true);
    let mut page = Page::connect(helper.cdp_port());
    visit(&mut helper, &mut page, &fixture.listed("/page.html"), 1);
    assert!(fixture.was_hit("/page.html"));
    assert_eq!(page.eval("document.title"), json!("fixture"));
    helper.shutdown().unwrap();
}

/// The allowlist message turns network and cosmetic blocking off for a site,
/// live, and clearing it turns them on again.
#[test]
fn allowlist_turns_blocking_off_live() {
    let scratch = Scratch::new("allow");
    let fixture = Fixture::start();
    let mut helper = start_helper(&scratch, true);
    let mut page = Page::connect(helper.cdp_port());
    visit(
        &mut helper,
        &mut page,
        &fixture.first_party("/page.html"),
        1,
    );
    assert!(!fixture.was_hit("/ad.js"));
    helper
        .send(&HostMessage::AdblockAllowlist(AdblockAllowlist {
            sites: vec!["127.0.0.1".into()],
        }))
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    fixture.clear();
    visit(
        &mut helper,
        &mut page,
        &fixture.first_party("/page.html"),
        2,
    );
    wait_for_nothing();
    let seen = observe(&mut page);
    for loaded in ["/ad.js", "/ad.gif", "/frame.html"] {
        assert!(
            fixture.was_hit(loaded),
            "{loaded} not requested: {:?}",
            fixture.hits()
        );
    }
    assert_eq!(seen["ad"], true, "{seen}");
    for shown in ["attr", "host", "cls", "id", "innerHost", "innerAttr"] {
        assert_eq!(seen[shown], "block", "{shown}: {seen}");
    }
    helper
        .send(&HostMessage::AdblockAllowlist(AdblockAllowlist {
            sites: Vec::new(),
        }))
        .unwrap();
    std::thread::sleep(Duration::from_millis(300));
    fixture.clear();
    visit(
        &mut helper,
        &mut page,
        &fixture.first_party("/page.html"),
        3,
    );
    wait_until_hidden(&mut page);
    let seen = observe(&mut page);
    assert!(!fixture.was_hit("/ad.js"), "{:?}", fixture.hits());
    assert_eq!(seen["ad"], false, "{seen}");
    assert_eq!(seen["attr"], "none", "{seen}");
    helper.shutdown().unwrap();
}

/// With the blocker off nothing is blocked or hidden, and no count is sent.
#[test]
fn off_flag_disables_everything() {
    let scratch = Scratch::new("off");
    let fixture = Fixture::start();
    let mut helper = start_helper(&scratch, false);
    let mut page = Page::connect(helper.cdp_port());
    visit(
        &mut helper,
        &mut page,
        &fixture.first_party("/page.html"),
        1,
    );
    wait_for_nothing();
    let seen = observe(&mut page);
    for loaded in ["/ad.js", "/ad.gif", "/frame.html", "/first.js"] {
        assert!(
            fixture.was_hit(loaded),
            "{loaded} not requested: {:?}",
            fixture.hits()
        );
    }
    assert_eq!(seen["ad"], true, "{seen}");
    for shown in ["attr", "host", "cls", "id", "innerHost", "innerAttr"] {
        assert_eq!(seen[shown], "block", "{shown}: {seen}");
    }
    std::thread::sleep(Duration::from_millis(1200));
    while let Some(message) = helper.try_recv().unwrap() {
        assert!(
            !matches!(message, HelperMessage::Blocked(_)),
            "blocked message with the blocker off"
        );
    }
    helper.shutdown().unwrap();
}

/// Opens a CDP socket on the page target whose address contains `needle`,
/// waiting up to 20 s for it to exist.
///
/// # Panics
///
/// Panics when no such target appears.
fn socket_for(port: u16, needle: &str) -> Socket {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        let list = cdp::http_get(port, "/json/list").unwrap();
        let list: Value = serde_json::from_str(&list).unwrap();
        let found = list.as_array().unwrap().iter().find(|target| {
            target["type"] == "page"
                && target["url"]
                    .as_str()
                    .is_some_and(|url| url.contains(needle))
        });
        if let Some(url) = found.and_then(|target| target["webSocketDebuggerUrl"].as_str()) {
            return tungstenite::connect(url).unwrap().0;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("no page target containing {needle}");
}

/// A popup opened with `window.open` is a windowless tab of its own and is
/// filtered just like the first one, in the page and in its iframe.
#[test]
fn popup_tab_is_filtered() {
    let scratch = Scratch::new("popup");
    let fixture = Fixture::start();
    let mut helper = start_helper(&scratch, true);
    let mut first = Page::connect(helper.cdp_port());
    visit(
        &mut helper,
        &mut first,
        &fixture.first_party("/blank.html"),
        1,
    );
    fixture.clear();
    let popup_url = fixture.first_party("/page.html?popup=1");
    let id = first.next;
    first.next += 1;
    let request = json!({"id": id, "method": "Runtime.evaluate", "params": {
        "expression": format!("window.open({popup_url:?}) !== null"),
        "userGesture": true, "returnByValue": true}});
    first
        .socket
        .send(tungstenite::Message::text(request.to_string()))
        .unwrap();
    let mut popup = Page {
        socket: socket_for(helper.cdp_port(), "popup=1"),
        next: 1,
    };
    popup.wait_until("window.__done===1");
    wait_until_hidden(&mut popup);
    let seen = observe(&mut popup);
    for blocked in ["/ad.js", "/ad.gif", "/frame.html"] {
        assert!(
            !fixture.was_hit(blocked),
            "{blocked} requested: {:?}",
            fixture.hits()
        );
    }
    assert!(fixture.was_hit("/first.js"));
    assert_eq!(seen["ad"], false, "{seen}");
    for hidden in ["attr", "host", "cls", "id", "innerHost", "innerAttr"] {
        assert_eq!(seen[hidden], "none", "{hidden}: {seen}");
    }
    helper.shutdown().unwrap();
}
