//! A correctness sweep: every tool through MCP, with the real helper, on
//! the `sweep.html` fixture.

mod common;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use common::{McpClient, ToolReply, base_url, helper_path, profile_path};
use serde_json::{Value, json};

/// A helper-backed server with its own profile and download directory.
struct Sweep {
    /// The client talking to `hermit-mcp`.
    client: McpClient,
    /// The profile directory, removed on drop.
    profile: PathBuf,
}

impl Sweep {
    /// Starts `hermit-mcp` with the real helper and saves downloads in `<profile>/dl`.
    fn start(label: &str) -> Sweep {
        let profile = profile_path(label);
        std::fs::create_dir_all(&profile).expect("create profile");
        let mut client = McpClient::spawn(&[
            "--helper".into(),
            helper_path().display().to_string(),
            "--no-adblock".into(),
            "--profile".into(),
            profile.display().to_string(),
            "--download-dir".into(),
            profile.join("dl").display().to_string(),
        ]);
        client.initialize();
        Sweep { client, profile }
    }

    /// Calls a tool and asserts that it succeeded.
    fn ok(&mut self, name: &str, arguments: Value) -> ToolReply {
        let reply = self.client.call_tool(name, arguments.clone());
        assert!(!reply.is_error, "{name} {arguments} failed: {}", reply.text);
        reply
    }

    /// Calls a tool and asserts that it failed.
    fn fails(&mut self, name: &str, arguments: Value) -> ToolReply {
        let reply = self.client.call_tool(name, arguments.clone());
        assert!(reply.is_error, "{name} {arguments} should fail");
        reply
    }

    /// Navigates to a fixture without a diff.
    fn open(&mut self, fixture: &str) {
        let url = format!("{}/{fixture}", base_url());
        self.ok("navigate", json!({"url": url, "diff": "none"}));
    }

    /// Returns the ref of the first `grep` hit of `pattern`.
    fn find(&mut self, pattern: &str) -> String {
        let hits = self.ok("grep", json!({"pattern": pattern}));
        ref_in(&hits.text, pattern)
    }

    /// Returns the text of the status line the page shows under `prefix`.
    fn status(&mut self, prefix: &str) -> String {
        let reply = self.ok("grep", json!({"pattern": prefix, "over": "text"}));
        reply.text.lines().nth(1).unwrap_or_default().to_string()
    }

    /// Waits until a response names the finished download `path`: `first`, or
    /// a later one when the browser announced the download after `first`.
    ///
    /// # Panics
    /// Panics when no response names it within ten seconds.
    fn wait_for_download(&mut self, first: ToolReply, path: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut reply = first;
        while !reply.text.contains(path) {
            assert!(Instant::now() < deadline, "{}", reply.text);
            reply = self.ok("scroll", json!({"direction": "top"}));
        }
    }
}

impl Drop for Sweep {
    /// Stops the server and removes the profile.
    fn drop(&mut self) {
        self.client.finish();
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

/// Finds the ref (`eN`) in the first line of `text` that contains `needle`.
fn ref_in(text: &str, needle: &str) -> String {
    let regex_free = needle.split('|').next().unwrap_or(needle);
    let line = text
        .lines()
        .find(|line| line.contains(regex_free) && line.contains("[ref="))
        .unwrap_or_else(|| panic!("no line with {needle:?} and a ref in:\n{text}"));
    let start = line.find("[ref=").expect("ref") + 5;
    let end = line[start..].find(']').expect("ref end") + start;
    line[start..end].to_string()
}

/// Pointer and keyboard tools: click by ref and by coordinates, type, fill,
/// select, check, press, hover, drag, upload, scroll and wait_for.
#[test]
fn interaction_tools() {
    let mut s = Sweep::start("sweep-interact");
    s.open("sweep.html");

    let count = s.find("button \"Count\"");
    let clicked = s.ok("click", json!({"ref": count}));
    assert!(clicked.text.contains("ok: clicked"), "{}", clicked.text);
    assert!(clicked.text.contains("Count 1"), "{}", clicked.text);
    assert_eq!(s.status("Count \\d"), "Count 1");

    let at = s.ok("click", json!({"x": 450, "y": 180}));
    assert!(at.text.contains("Pad: 450,180"), "{}", at.text);
    s.fails("click", json!({"x": 450}));
    s.fails("click", json!({}));
    s.fails("click", json!({"ref": "e99999"}));

    let name = s.find("textbox \"Name\"");
    let typed = s.ok("type", json!({"text": "hello", "ref": name}));
    assert!(typed.text.contains("typed 5 chars"), "{}", typed.text);
    assert!(typed.text.contains("Echo: hello"), "{}", typed.text);
    let filled = s.ok("fill", json!({"ref": name, "text": "world"}));
    assert!(filled.text.contains("Echo: world"), "{}", filled.text);

    let color = s.find("combobox \"Color\"");
    let picked = s.ok("select", json!({"ref": color, "value": "green"}));
    assert!(picked.text.contains("Picked: green"), "{}", picked.text);
    s.fails("select", json!({"ref": color, "value": "purple"}));

    let agree = s.find("checkbox \"Agree\"");
    let on = s.ok("check", json!({"ref": agree}));
    assert!(on.text.contains("Agreed: yes"), "{}", on.text);
    let off = s.ok("check", json!({"ref": agree, "checked": false}));
    assert!(off.text.contains("Agreed: no"), "{}", off.text);

    let keys = s.find("textbox \"Keys\"");
    s.ok("click", json!({"ref": keys}));
    let plain = s.ok("press", json!({"key": "a"}));
    assert!(plain.text.contains("Keys: a"), "{}", plain.text);
    let chord = s.ok(
        "press",
        json!({"key": "Enter", "modifiers": ["shift"], "ref": keys}),
    );
    assert!(chord.text.contains("shift+Enter"), "{}", chord.text);
    let arrow = s.ok("press", json!({"key": "ArrowDown"}));
    assert!(arrow.text.contains("ArrowDown"), "{}", arrow.text);

    let hover = s.find("Hover me");
    let hovered = s.ok("hover", json!({"ref": hover}));
    assert!(hovered.text.contains("Hovered: yes"), "{}", hovered.text);

    let src = s.find("Drag me");
    let dst = s.find("Drop here");
    let dragged = s.ok("drag", json!({"from": src, "to": dst}));
    assert!(dragged.text.contains("Dropped: yes"), "{}", dragged.text);

    let file = s.find("button \"File\"");
    let upload = s.profile.join("upload.txt");
    std::fs::write(&upload, "payload").expect("write upload");
    let uploaded = s.ok(
        "upload",
        json!({"ref": file, "paths": [upload.display().to_string()]}),
    );
    assert!(
        uploaded.text.contains("uploaded 1 file"),
        "{}",
        uploaded.text
    );
    assert!(
        uploaded.text.contains("File: upload.txt"),
        "{}",
        uploaded.text
    );
    s.fails(
        "upload",
        json!({"ref": file, "paths": ["/nonexistent/file"]}),
    );

    let down = s.ok("scroll", json!({"direction": "down", "amount": 800}));
    assert!(down.text.contains("y=800"), "{}", down.text);
    let bottom = s.ok("scroll", json!({"direction": "bottom"}));
    assert!(bottom.text.contains("scrolled bottom"), "{}", bottom.text);
    let target = s.find("button \"Bottom\"");
    let into_view = s.ok("scroll", json!({"ref": target}));
    assert!(into_view.text.contains("into view"), "{}", into_view.text);
    let click_bottom = s.ok("click", json!({"ref": target}));
    assert!(
        click_bottom.text.contains("Bottom clicked"),
        "{}",
        click_bottom.text
    );
    let top = s.ok("scroll", json!({"direction": "top"}));
    assert!(top.text.contains("y=0"), "{}", top.text);

    let found = s.ok(
        "wait_for",
        json!({"text": "Loaded later", "timeout_ms": 3000}),
    );
    assert!(found.text.contains("found"), "{}", found.text);
    let sel = s.ok("wait_for", json!({"selector": "#hov"}));
    assert!(sel.text.contains("found"), "{}", sel.text);
    let vanish = s.find("button \"Vanish\"");
    s.ok("click", json!({"ref": vanish, "diff": "none"}));
    let gone = s.ok(
        "wait_for",
        json!({"ref": vanish, "gone": true, "timeout_ms": 3000}),
    );
    assert!(gone.text.contains("gone"), "{}", gone.text);
    let timeout = s.fails(
        "wait_for",
        json!({"text": "never appears", "timeout_ms": 300}),
    );
    assert!(timeout.text.contains("timeout"), "{}", timeout.text);
}

/// Reading and page tools: grep, read, evaluate, screenshot, pdf, download,
/// tabs, run, read_output, diff modes and output caps.
#[test]
fn reading_and_page_tools() {
    let mut s = Sweep::start("sweep-read");
    let url = format!("{}/sweep.html", base_url());

    let nav = s.ok("navigate", json!({"url": url}));
    assert!(nav.text.contains("ok: navigated to"), "{}", nav.text);
    assert!(nav.text.contains("button \"Count\""), "{}", nav.text);
    assert!(nav.text.len() < 20_000, "{} bytes", nav.text.len());
    let marker = "output stored as ";
    let at = nav.text.find(marker).expect("overflow note in navigate");
    let id: String = nav.text[at + marker.len()..]
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect();
    let slice = s.ok("read_output", json!({"id": id, "offset": 0, "limit": 200}));
    assert!(slice.text.contains("- heading \"Sweep\""), "{}", slice.text);
    let mut offset = 0usize;
    let mut collected = String::new();
    loop {
        let part = s.ok("read_output", json!({"id": id, "offset": offset}));
        collected.push_str(&part.text);
        let Some(more) = part
            .text
            .rsplit("[more: read_output offset=")
            .next()
            .filter(|_| part.text.contains("[more:"))
        else {
            break;
        };
        offset = more
            .split(']')
            .next()
            .and_then(|n| n.parse().ok())
            .expect("next offset");
    }
    assert!(collected.contains("Item number 699"), "{}", collected.len());
    s.fails("read_output", json!({"id": "out-9999"}));

    let snap = s.ok("snapshot", json!({"max_depth": 1}));
    assert!(snap.text.contains("heading \"Sweep\""), "{}", snap.text);
    let tree = s.ok("snapshot", json!({"interactive": false, "max_depth": 2}));
    assert!(tree.text.contains("- document"), "{}", tree.text);
    s.ok("snapshot", json!({}));

    let links = s.ok("grep", json!({"pattern": "Go to login"}));
    assert!(
        links.text.contains("link \"Go to login\""),
        "{}",
        links.text
    );
    let plain = s.ok(
        "grep",
        json!({"pattern": "^Item number 69", "over": "text"}),
    );
    assert!(plain.text.contains("Item number 699"), "{}", plain.text);
    let limited = s.ok(
        "grep",
        json!({"pattern": "Item", "over": "text", "limit": 3}),
    );
    assert!(limited.text.contains("more matches"), "{}", limited.text);

    let text = s.ok("read", json!({"max_chars": 120}));
    assert!(text.text.contains("Sweep"), "{}", text.text);
    assert!(text.text.contains("cut at 120"), "{}", text.text);
    let md = s.ok("read", json!({"format": "markdown", "max_chars": 300}));
    assert!(
        md.text.lines().nth(1).unwrap().starts_with("# Sweep"),
        "{}",
        md.text
    );
    assert!(
        md.text.contains("[Go to login](/login.html)"),
        "{}",
        md.text
    );
    let list = s.ok("read", json!({"format": "links", "max_chars": 200}));
    assert!(
        list.text.contains("- Go to login -> /login.html"),
        "{}",
        list.text
    );
    let part = s.ok("read", json!({"selector": "#counted"}));
    assert!(
        part.text.lines().nth(1).unwrap().starts_with("Count 0"),
        "{}",
        part.text
    );

    let title = s.ok("evaluate", json!({"js": "document.title + ':' + (1 + 2)"}));
    assert!(title.text.contains("\"Sweep:3\""), "{}", title.text);
    s.fails("evaluate", json!({"js": "throw new Error('boom')"}));

    let shot = s.ok("screenshot", json!({}));
    assert_eq!(shot.images, 1);
    let full = s.ok("screenshot", json!({"full_page": true}));
    assert_eq!(full.images, 1);

    let pdf = s.ok("pdf", json!({}));
    assert!(pdf.text.contains("saved PDF to"), "{}", pdf.text);
    let pdf_path = s.profile.join("dl/out.pdf");
    let explicit = s.ok("pdf", json!({"path": pdf_path.display().to_string()}));
    assert!(explicit.text.contains("out.pdf"), "{}", explicit.text);
    let bytes = std::fs::read(&pdf_path).expect("pdf file");
    assert!(bytes.starts_with(b"%PDF"), "not a PDF");

    let download = s.find("link \"Download note\"");
    let clicked = s.ok("click", json!({"ref": download}));
    let saved = s.profile.join("dl").join("note.txt");
    s.wait_for_download(clicked, &saved.display().to_string());
    assert_eq!(
        std::fs::read_to_string(saved)
            .expect("downloaded file")
            .trim(),
        "hermit download fixture"
    );

    let count = s.find("button \"Count\"");
    let summary = s.ok("click", json!({"ref": count, "diff": "summary"}));
    assert!(
        summary.text.contains("lines") || summary.text.contains("no change"),
        "{}",
        summary.text
    );
    assert!(summary.text.len() < 500, "{}", summary.text);
    let none = s.ok("click", json!({"ref": count, "diff": "none"}));
    assert!(!none.text.contains("diff:"), "{}", none.text);
    let default = s.ok("click", json!({"ref": count}));
    assert!(default.text.contains("Count 3"), "{}", default.text);
    s.fails("click", json!({"ref": "e1", "diff": "loud"}));

    let opened = s.ok(
        "tab_open",
        json!({"url": format!("{}/login.html", base_url())}),
    );
    assert!(opened.text.contains("Sign in"), "{}", opened.text);
    let tabs = s.ok("tab_list", json!({}));
    assert_eq!(
        tabs.text.lines().filter(|l| l.contains('"')).count(),
        2,
        "{}",
        tabs.text
    );
    let first = tabs
        .text
        .lines()
        .find(|l| l.contains("Sweep"))
        .and_then(|l| l.split_whitespace().nth(1))
        .expect("first tab id")
        .to_string();
    let other = s.ok("snapshot", json!({"tab": first}));
    assert!(other.text.contains("heading \"Sweep\""), "{}", other.text);
    let current = s.ok("snapshot", json!({}));
    assert!(current.text.contains("Sign in"), "{}", current.text);
    s.ok("tab_close", json!({"id": first}));
    s.fails("tab_close", json!({"id": "nosuchtab"}));
    let remaining = s.ok("tab_list", json!({}));
    assert_eq!(
        remaining.text.lines().filter(|l| l.contains('"')).count(),
        1,
        "{}",
        remaining.text
    );

    let script = s.ok(
        "run",
        json!({"script": "await page.navigate(\"about:blank\"); log('hi'); return (await browser.tabs()).length;"}),
    );
    assert!(script.text.contains("result: 1"), "{}", script.text);
    assert!(script.text.contains("hi"), "{}", script.text);
    let failing = s.ok("run", json!({"script": "throw new Error('nope')"}));
    assert!(failing.text.contains("nope"), "{}", failing.text);
}

/// The full snapshot view reports changes of text under live regions, for
/// every kind of action, including ones without a target ref.
#[test]
fn full_view_diffs_report_live_text() {
    let mut s = Sweep::start("sweep-full");
    s.open("sweep.html");
    s.ok("snapshot", json!({"interactive": false, "max_depth": 3}));
    let at = s.ok("click", json!({"x": 450, "y": 180}));
    assert!(at.text.contains("Pad: 450,180"), "{}", at.text);
    let keys = s.find("textbox \"Keys\"");
    s.ok("click", json!({"ref": keys, "diff": "none"}));
    let chord = s.ok("press", json!({"key": "Enter", "modifiers": ["shift"]}));
    assert!(chord.text.contains("shift+Enter"), "{}", chord.text);
    let src = s.find("Drag me");
    let dst = s.find("Drop here");
    let dragged = s.ok("drag", json!({"from": src, "to": dst}));
    assert!(dragged.text.contains("Dropped: yes"), "{}", dragged.text);
}

/// Opens the fixture server's slow gate when dropped, so a failing test
/// cannot leave slow requests waiting.
struct GateGuard;

impl Drop for GateGuard {
    /// Opens the gate.
    fn drop(&mut self) {
        common::open_slow_gate();
    }
}

/// A response made while a navigation is still loading says so instead of
/// presenting the old page as final; `snapshot` waits for the load first.
/// The slow image is held by the fixture server's gate for as long as the
/// test wants the page to be loading, so nothing depends on timing.
#[test]
fn loading_pages_are_flagged() {
    let mut s = Sweep::start("sweep-slow");
    let _gate = GateGuard;
    common::close_slow_gate();
    s.open("goslow.html");
    let link = s.find("link \"Go slow\"");
    let clicked = s.ok("click", json!({"ref": link}));
    assert!(
        clicked.text.contains("page still loading"),
        "{}",
        clicked.text
    );
    let held = s.ok("snapshot", json!({}));
    assert!(held.text.contains("button \"Ready\""), "{}", held.text);
    assert!(
        held.text.contains("page still loading"),
        "a page whose image is held is still loading: {}",
        held.text
    );
    common::open_slow_gate();
    let snap = s.ok("snapshot", json!({}));
    assert!(snap.text.contains("button \"Ready\""), "{}", snap.text);
    assert!(!snap.text.contains("page still loading"), "{}", snap.text);
    let settled = s.ok("click", json!({"x": 1, "y": 1}));
    assert!(
        !settled.text.contains("page still loading"),
        "{}",
        settled.text
    );
}

/// The reply text without the untrusted-content fence lines and the token
/// footer.
fn unfenced(text: &str) -> String {
    text.lines()
        .filter(|line| {
            !line.starts_with("[UNTRUSTED")
                && !line.starts_with("[/UNTRUSTED")
                && !(line.starts_with("[~") && line.ends_with("tokens]"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The number a `console` answer ends with as the cursor to pass as `since`.
///
/// # Panics
///
/// Panics when the answer has no cursor line.
fn console_cursor(text: &str) -> u64 {
    let at = text.find("[cursor: ").expect("a cursor line") + "[cursor: ".len();
    text[at..]
        .split(';')
        .next()
        .and_then(|number| number.parse().ok())
        .expect("a numeric cursor")
}

/// The `#N` number of the first line of a `network` list that contains
/// `needle`.
///
/// # Panics
///
/// Panics when no line contains `needle`.
fn request_number(list: &str, needle: &str) -> u64 {
    let line = list
        .lines()
        .find(|line| line.starts_with('#') && line.contains(needle))
        .unwrap_or_else(|| panic!("no request line with {needle:?} in:\n{list}"));
    line[1..]
        .split_whitespace()
        .next()
        .and_then(|number| number.parse().ok())
        .expect("a request number")
}

impl Sweep {
    /// Evaluates `js` in the page and returns the answer's text without the
    /// fence.
    fn eval(&mut self, js: &str) -> String {
        let reply = self.ok("evaluate", json!({"js": js}));
        unfenced(&reply.text)
    }

    /// Clicks the button named `name` without a diff and waits for the page
    /// to show `shown`.
    fn press_button(&mut self, name: &str, shown: &str) {
        let target = self.find(&format!("button \"{name}\""));
        self.ok("click", json!({"ref": target, "diff": "none"}));
        self.ok("wait_for", json!({"text": shown, "timeout_ms": 5000}));
    }

    /// Calls `console` with `arguments` until its answer contains `needle`.
    ///
    /// # Panics
    ///
    /// Panics when it never does within about ten seconds.
    fn console_until(&mut self, arguments: Value, needle: &str) -> String {
        let mut last = String::new();
        for _ in 0..100 {
            last = self.ok("console", arguments.clone()).text;
            if last.contains(needle) {
                return last;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        panic!("console never showed {needle:?}; last answer:\n{last}");
    }

    /// Runs `script` through `run` with `format: json` and returns the parsed
    /// report, whether or not the call counted as an error.
    ///
    /// # Panics
    ///
    /// Panics when the report is not JSON.
    fn report(&mut self, mut arguments: Value) -> Value {
        arguments["format"] = json!("json");
        let reply = self.client.call_tool("run", arguments);
        let text = reply
            .text
            .strip_prefix("script error: ")
            .unwrap_or(&reply.text);
        let body = unfenced(text);
        serde_json::from_str(&body).unwrap_or_else(|error| panic!("{error}: {body}"))
    }
}

/// `console`: messages of every level with their place, the cursor and
/// `since`, the `level` filter, `clear`, uncaught exceptions, bad arguments,
/// and capture that goes on after a `handoff` ended.
#[test]
fn console_tool() {
    let mut s = Sweep::start("sweep-console");
    s.open("tools.html");
    let first = s.ok("console", json!({}));
    for expected in [
        "[log] hello-log Object",
        "[info] info-line",
        "[debug] debug-line",
        "tools.html:",
    ] {
        assert!(first.text.contains(expected), "{expected}: {}", first.text);
    }
    let cursor = console_cursor(&first.text);
    assert!(cursor >= 3, "{}", first.text);

    let log = s.find("button \"Log\"");
    s.ok("click", json!({"ref": log, "diff": "none"}));
    s.ok("click", json!({"ref": log, "diff": "none"}));
    let newer = s.console_until(json!({"since": cursor}), "clicked 2");
    assert!(newer.contains("[log] clicked 1"), "{newer}");
    assert!(!newer.contains("hello-log"), "{newer}");
    assert!(console_cursor(&newer) > cursor, "{newer}");
    let none_newer = s.ok("console", json!({"since": console_cursor(&newer)}));
    assert!(
        none_newer.text.contains("No new messages"),
        "{}",
        none_newer.text
    );

    let warn = s.find("button \"Warn\"");
    let fail = s.find("button \"Fail\"");
    let throws = s.find("button \"Throw\"");
    for button in [warn, fail, throws] {
        s.ok("click", json!({"ref": button, "diff": "none"}));
    }
    let errors = s.console_until(json!({"level": "error"}), "uncaught-boom");
    assert!(errors.contains("[error] error-from-button"), "{errors}");
    assert!(!errors.contains("careful now"), "{errors}");
    assert!(!errors.contains("clicked 1"), "{errors}");
    let warnings = s.ok("console", json!({"level": "warning"}));
    assert!(
        warnings.text.contains("[warning] careful now"),
        "{}",
        warnings.text
    );
    assert!(
        !warnings.text.contains("error-from-button"),
        "{}",
        warnings.text
    );
    let both = s.ok("console", json!({"level": " error , warning "}));
    assert!(both.text.contains("careful now"), "{}", both.text);
    assert!(both.text.contains("error-from-button"), "{}", both.text);
    assert!(!both.text.contains("hello-log"), "{}", both.text);

    let bad_level = s.fails("console", json!({"level": "bogus"}));
    assert!(
        bad_level.text.contains("unknown level \"bogus\""),
        "{}",
        bad_level.text
    );
    let bad_since = s.fails("console", json!({"since": "x"}));
    assert!(bad_since.text.contains("cursor"), "{}", bad_since.text);
    let bad_tab = s.fails("console", json!({"tab": "nosuchtab"}));
    assert!(bad_tab.text.contains("not found"), "{}", bad_tab.text);

    let kept = s.ok("console", json!({"clear": true}));
    assert!(kept.text.contains("hello-log"), "{}", kept.text);
    let emptied = s.ok("console", json!({}));
    assert!(
        emptied.text.contains("The console is empty"),
        "{}",
        emptied.text
    );
    assert!(
        console_cursor(&emptied.text) >= console_cursor(&kept.text),
        "the numbering goes on after clear: {} then {}",
        kept.text,
        emptied.text
    );

    let ended = s.ok(
        "handoff",
        json!({"reason": "check", "text": "Result: none", "timeout_ms": 5000}),
    );
    assert!(ended.text.contains("condition met"), "{}", ended.text);
    s.ok("click", json!({"ref": log, "diff": "none"}));
    let after = s.console_until(json!({}), "clicked 3");
    assert!(after.contains("[log] clicked 3"), "{after}");

    s.open("tools2.html");
    s.open("tools.html");
    let again = s.console_until(json!({}), "hello-log");
    assert!(again.contains("info-line"), "{again}");
}

/// `network`: the request list and its filters, one request in detail with
/// secrets redacted, failed requests, `wait_for`, `clear` and bad arguments.
#[test]
fn network_tool() {
    let mut s = Sweep::start("sweep-network");
    s.open("tools.html");
    s.press_button("Fetch", "Result: Fetched alpha");
    s.press_button("Post", "Result: Posted payload-123");
    s.press_button("Missing", "Result: Missing 404");
    s.press_button("Refused", "Result: Refused");
    let base = base_url();

    let all = unfenced(&s.ok("network", json!({})).text);
    for expected in [
        format!("GET {base}/tools.html -> 200 (document)"),
        format!("GET {base}/data.json?x=1 -> 200 (fetch)"),
        format!("POST {base}/echo -> 200 (fetch)"),
        format!("GET {base}/status-404 -> 404 (fetch)"),
    ] {
        assert!(all.contains(&expected), "{expected} in:\n{all}");
    }

    let errors = unfenced(&s.ok("network", json!({"filter": "4xx"})).text);
    assert!(errors.contains("/status-404 -> 404"), "{errors}");
    assert!(!errors.contains("data.json"), "{errors}");
    let posts = unfenced(&s.ok("network", json!({"filter": "POST"})).text);
    assert!(
        posts.contains("/echo") && !posts.contains("data.json"),
        "{posts}"
    );
    let by_url = unfenced(&s.ok("network", json!({"filter": "data.json"})).text);
    assert!(
        by_url.contains("data.json") && !by_url.contains("/echo"),
        "{by_url}"
    );
    let failed = unfenced(&s.ok("network", json!({"filter": "failed"})).text);
    assert!(failed.contains("/refused -> failed: net::ERR_"), "{failed}");
    assert!(!failed.contains("data.json"), "{failed}");
    let fetches = unfenced(&s.ok("network", json!({"type": "fetch,xhr"})).text);
    assert!(
        fetches.contains("/echo") && !fetches.contains("(document)"),
        "{fetches}"
    );
    let documents = unfenced(&s.ok("network", json!({"type": "document"})).text);
    assert!(
        documents.contains("tools.html") && !documents.contains("/echo"),
        "{documents}"
    );
    let none = unfenced(&s.ok("network", json!({"filter": "no-such-url"})).text);
    assert!(none.contains("No requests matched"), "{none}");

    let id = request_number(&all, "POST ");
    let detail = unfenced(&s.ok("network", json!({"request": id})).text);
    assert!(
        detail.contains(&format!("#{id} POST {base}/echo -> 200")),
        "{detail}"
    );
    assert!(
        detail.contains("\"Authorization\": \"[redacted]\""),
        "{detail}"
    );
    assert!(!detail.contains("topsecret"), "{detail}");
    assert!(detail.contains("Request body:\npayload-123"), "{detail}");
    assert!(detail.contains("Response body:"), "{detail}");
    assert!(detail.contains("\"method\":\"POST\""), "{detail}");
    let missing = s.fails("network", json!({"request": 9999}));
    assert!(
        missing.text.contains("no request #9999"),
        "{}",
        missing.text
    );
    let bad_request = s.fails("network", json!({"request": "abc"}));
    assert!(
        bad_request.text.contains("number after #"),
        "{}",
        bad_request.text
    );
    let bad_type = s.fails("network", json!({"type": "bogus"}));
    assert!(
        bad_type.text.contains("unknown type \"bogus\""),
        "{}",
        bad_type.text
    );
    let bad_timeout = s.fails("network", json!({"wait_for": "x", "timeout_ms": "soon"}));
    assert!(
        bad_timeout.text.contains("timeout_ms"),
        "{}",
        bad_timeout.text
    );

    s.eval("setTimeout(() => fetch('/data.json?x=late').then((r) => r.text()), 400)");
    let waited = s.ok(
        "network",
        json!({"wait_for": "x=late", "timeout_ms": 10000}),
    );
    assert!(
        waited
            .text
            .contains("A request matching \"x=late\" finished"),
        "{}",
        waited.text
    );
    assert!(
        waited.text.contains("data.json?x=late -> 200"),
        "{}",
        waited.text
    );
    let timed_out = s.fails(
        "network",
        json!({"wait_for": "never-requested", "timeout_ms": 400}),
    );
    assert!(
        timed_out
            .text
            .contains("No request matching \"never-requested\" finished in 400 ms"),
        "{}",
        timed_out.text
    );

    let cleared = s.ok("network", json!({"clear": true}));
    assert!(
        cleared.text.contains("the requests were cleared"),
        "{}",
        cleared.text
    );
    let empty = s.ok("network", json!({}));
    assert!(
        empty.text.contains("No requests were made"),
        "{}",
        empty.text
    );
}

/// `resize` and `emulate`: the page really sees the viewport, device,
/// pixel ratio and user agent, and bad values are refused.
#[test]
fn viewport_and_emulation_tools() {
    let mut s = Sweep::start("sweep-viewport");
    s.open("tools.html");
    let before = s.eval("innerWidth");
    assert_ne!(before, "500");

    let resized = s.ok("resize", json!({"width": 500, "height": 400}));
    assert!(
        resized
            .text
            .contains("The viewport is 500 by 400; the page reports 500 by 400"),
        "{}",
        resized.text
    );
    assert_eq!(s.eval("innerWidth"), "500");
    assert_eq!(s.eval("innerHeight"), "400");
    s.open("tools2.html");
    assert_eq!(s.eval("innerWidth"), "500");
    for arguments in [
        json!({"width": 50, "height": 400}),
        json!({"width": 500}),
        json!({}),
        json!({"width": 500, "height": 9000}),
    ] {
        let refused = s.fails("resize", arguments);
        assert!(
            refused.text.contains("from 100 to 4000"),
            "{}",
            refused.text
        );
    }
    let reset = s.ok("resize", json!({"reset": true}));
    assert!(
        reset.text.contains("follows the pane again"),
        "{}",
        reset.text
    );
    assert_eq!(s.eval("innerWidth"), before);

    let status = s.ok("emulate", json!({}));
    assert!(
        status.text.contains("Emulating: viewport follows the pane"),
        "{}",
        status.text
    );
    let phone = s.ok("emulate", json!({"device": "iphone-se"}));
    assert!(
        phone
            .text
            .contains("viewport 375 by 667, pixel ratio 2, mobile"),
        "{}",
        phone.text
    );
    assert_eq!(s.eval("devicePixelRatio"), "2");
    assert!(s.eval("navigator.userAgent").contains("iPhone"));
    assert_ne!(s.eval("navigator.maxTouchPoints"), "0");
    s.open("tools.html");
    assert!(
        s.eval("navigator.userAgent").contains("iPhone"),
        "emulation stays through navigation"
    );
    let custom = s.ok(
        "emulate",
        json!({"device": "desktop-1280", "user_agent": "MyAgent/1", "width": 900, "height": 600}),
    );
    assert!(
        custom.text.contains("viewport 900 by 600"),
        "{}",
        custom.text
    );
    assert!(s.eval("navigator.userAgent").contains("MyAgent/1"));
    assert_eq!(s.eval("innerWidth"), "900");
    assert_eq!(s.eval("innerHeight"), "600");
    let unknown = s.fails("emulate", json!({"device": "nonexistent"}));
    assert!(unknown.text.contains("unknown device"), "{}", unknown.text);
    let scale = s.fails("emulate", json!({"device_scale_factor": 9}));
    assert!(scale.text.contains("up to 5"), "{}", scale.text);
    let cleared = s.ok("emulate", json!({"reset": true}));
    assert!(
        cleared.text.contains("Emulation cleared"),
        "{}",
        cleared.text
    );
    assert!(!s.eval("navigator.userAgent").contains("MyAgent"));
    assert_eq!(s.eval("devicePixelRatio"), "1");
    assert_eq!(s.eval("innerWidth"), before);
}

/// `back`, `forward` and `reload` move through the history of the tab and
/// report where they went, in each diff mode, and fail at the ends.
#[test]
fn history_tools() {
    let mut s = Sweep::start("sweep-history");
    s.open("tools.html");
    s.open("tools2.html");
    let loads = s.eval("sessionStorage.getItem('loads')");
    assert_eq!(loads, "\"1\"");
    let base = base_url();

    let back = s.ok("back", json!({}));
    assert!(
        back.text
            .contains(&format!("went back to {base}/tools.html")),
        "{}",
        back.text
    );
    assert_eq!(s.eval("location.pathname"), "\"/tools.html\"");
    let forward = s.ok("forward", json!({"diff": "summary"}));
    assert!(
        forward
            .text
            .contains(&format!("went forward to {base}/tools2.html")),
        "{}",
        forward.text
    );
    assert!(forward.text.contains("lines"), "{}", forward.text);
    assert!(!forward.text.contains("snapshot:"), "{}", forward.text);
    let seen = s.eval("document.getElementById('loads').textContent");
    let reloaded = s.ok("reload", json!({"diff": "none"}));
    assert!(
        reloaded
            .text
            .contains(&format!("reloaded {base}/tools2.html")),
        "{}",
        reloaded.text
    );
    assert!(!reloaded.text.contains("diff:"), "{}", reloaded.text);
    let now = s.eval("document.getElementById('loads').textContent");
    let count = |text: &str| -> u32 {
        text.trim_matches('"')
            .trim_start_matches("Loads: ")
            .parse()
            .expect("a load count")
    };
    assert!(
        count(&now) > count(&seen),
        "reload runs the page again: {seen} then {now}"
    );

    let plain = s.ok("back", json!({"diff": "none"}));
    assert!(!plain.text.contains("diff:"), "{}", plain.text);
    s.ok("back", json!({}));
    assert_eq!(s.eval("location.href"), "\"about:blank\"");
    let start = s.fails("back", json!({}));
    assert!(start.text.contains("no earlier page"), "{}", start.text);
    s.ok("forward", json!({}));
    s.ok("forward", json!({}));
    let end = s.fails("forward", json!({}));
    assert!(end.text.contains("no later page"), "{}", end.text);
    let tab = s.fails("reload", json!({"tab": "nosuchtab"}));
    assert!(tab.text.contains("not found"), "{}", tab.text);
    let diff = s.fails("back", json!({"diff": "loud"}));
    assert!(diff.text.contains("full, summary or none"), "{}", diff.text);
}

/// `cdp`: allowed commands return protocol results, refused ones say why,
/// and bad arguments are named.
#[test]
fn cdp_tool() {
    let mut s = Sweep::start("sweep-cdp");
    s.open("tools.html");
    let sum = s.ok(
        "cdp",
        json!({"method": "Runtime.evaluate", "params": {"expression": "1+2", "returnByValue": true}}),
    );
    assert!(sum.text.contains("\"value\":3"), "{}", sum.text);
    let document = s.ok("cdp", json!({"method": "DOM.getDocument"}));
    assert!(
        document.text.contains("\"nodeName\":\"#document\""),
        "{}",
        document.text
    );
    s.ok(
        "cdp",
        json!({"method": "Emulation.setEmulatedMedia", "params": {"media": "print"}}),
    );
    assert_eq!(s.eval("matchMedia('print').matches"), "true");
    s.ok(
        "cdp",
        json!({"method": "Emulation.setEmulatedMedia", "params": {"media": ""}}),
    );
    assert_eq!(s.eval("matchMedia('print').matches"), "false");
    let shot = s.ok("cdp", json!({"method": "Page.captureScreenshot"}));
    assert_eq!(shot.images, 1, "{}", shot.text);

    for (method, why) in [
        ("Page.navigate", "past the agent origin restriction"),
        ("Browser.close", "reaches the whole browser"),
        ("DOM.setFileInputFiles", "hands local files to the page"),
        ("Nope.nothing", "not on the allowlist"),
    ] {
        let refused = s.fails("cdp", json!({"method": method, "params": {}}));
        assert!(
            refused.text.contains(&format!("{method} is refused")),
            "{}",
            refused.text
        );
        assert!(refused.text.contains(why), "{}", refused.text);
    }
    assert!(s.eval("location.pathname").contains("tools.html"));
    let missing = s.fails("cdp", json!({}));
    assert!(missing.text.contains("give method"), "{}", missing.text);
    let params = s.fails(
        "cdp",
        json!({"method": "Runtime.evaluate", "params": "nope"}),
    );
    assert!(
        params.text.contains("give params as an object"),
        "{}",
        params.text
    );
    let rejected = s.fails("cdp", json!({"method": "Runtime.evaluate", "params": {}}));
    assert!(!rejected.text.is_empty());
}

/// `bounding_box`, `highlight`, `fill_form` and scrolling inside an element,
/// with their diffs and their errors.
#[test]
fn element_tools() {
    let mut s = Sweep::start("sweep-elements");
    s.open("tools.html");

    let measured = s.ok("bounding_box", json!({"selector": "#box"}));
    let boxed: Value = serde_json::from_str(&unfenced(&measured.text)).expect("box JSON");
    assert_eq!(boxed["pageX"], 60.0, "{boxed}");
    assert_eq!(boxed["pageY"], 700.0, "{boxed}");
    assert_eq!(boxed["width"], 220.0, "{boxed}");
    assert_eq!(boxed["height"], 90.0, "{boxed}");
    let log = s.find("button \"Log\"");
    let by_ref: Value =
        serde_json::from_str(&unfenced(&s.ok("bounding_box", json!({"ref": log})).text))
            .expect("box JSON");
    assert_eq!(by_ref["inViewport"], true, "{by_ref}");
    assert!(by_ref["width"].as_f64().unwrap_or(0.0) > 10.0, "{by_ref}");
    assert_eq!(s.eval("scrollY"), "0", "bounding_box does not scroll");
    let absent = s.fails("bounding_box", json!({"selector": "#nosuch"}));
    assert!(
        absent.text.contains("no element matches \"#nosuch\""),
        "{}",
        absent.text
    );
    let stale = s.fails("bounding_box", json!({"ref": "e9999"}));
    assert!(stale.text.contains("e9999 is unknown"), "{}", stale.text);
    let nothing = s.fails("bounding_box", json!({}));
    assert!(
        nothing
            .text
            .contains("name an element with ref or selector"),
        "{}",
        nothing.text
    );

    let marked = s.ok(
        "highlight",
        json!({"ref": log, "label": "Click me", "duration_ms": 300}),
    );
    assert!(
        marked
            .text
            .contains("Highlighted the element for 0.3 seconds"),
        "{}",
        marked.text
    );
    let default = s.ok("highlight", json!({"selector": "#fname"}));
    assert!(default.text.contains("for 2 seconds"), "{}", default.text);
    let short = s.ok("highlight", json!({"ref": log, "duration_ms": 5}));
    assert!(short.text.contains("for 0.2 seconds"), "{}", short.text);
    let long = s.ok("highlight", json!({"ref": log, "duration_ms": 99999}));
    assert!(long.text.contains("for 10 seconds"), "{}", long.text);
    let nowhere = s.fails("highlight", json!({"selector": "#nosuch"}));
    assert!(
        nowhere.text.contains("no element matches"),
        "{}",
        nowhere.text
    );
    let unnamed = s.fails("highlight", json!({}));
    assert!(
        unnamed
            .text
            .contains("name an element with ref or selector"),
        "{}",
        unnamed.text
    );

    s.open("tools.html");
    s.ok("snapshot", json!({}));
    let name = s.find("textbox \"First name\"");
    let size = s.find("combobox \"Size\"");
    let news = s.find("checkbox \"Newsletter\"");
    let pro = s.find("radio \"Pro plan\"");
    let filled = s.ok(
        "fill_form",
        json!({"fields": [
            {"ref": name, "value": "Ada"},
            {"selector": "#mail", "value": "ada@example.org"},
            {"ref": size, "value": "Large"},
            {"ref": news, "value": true},
            {"ref": pro, "value": true},
        ]}),
    );
    assert!(filled.text.contains("Filled 5 fields"), "{}", filled.text);
    assert!(filled.text.contains("selected Large"), "{}", filled.text);
    assert!(filled.text.contains("[value=\"Ada\"]"), "{}", filled.text);
    assert!(filled.text.contains("[value=\"Large\"]"), "{}", filled.text);
    assert!(filled.text.contains("[checked=true]"), "{}", filled.text);
    assert_eq!(
        s.eval(
            "[fname.value, mail.value, size.value, news.checked, r1.checked, r2.checked].join('|')"
        ),
        "\"Ada|ada@example.org|l|true|false|true\""
    );
    let summary = s.ok(
        "fill_form",
        json!({"fields": [{"ref": name, "value": "Grace"}], "diff": "summary"}),
    );
    assert!(summary.text.contains("+1 -0 lines"), "{}", summary.text);
    let quiet = s.ok(
        "fill_form",
        json!({"fields": [{"ref": name, "value": "Hopper"}], "diff": "none"}),
    );
    assert!(!quiet.text.contains("diff:"), "{}", quiet.text);
    assert_eq!(s.eval("fname.value"), "\"Hopper\"");

    let partial = s.fails(
        "fill_form",
        json!({"fields": [
            {"ref": news, "value": false},
            {"ref": "e9999", "value": "x"},
            {"ref": name, "value": "never"},
        ]}),
    );
    assert!(partial.text.contains("field 2 failed"), "{}", partial.text);
    assert!(
        partial
            .text
            .contains("Filled before it (1): field 1: unchecked"),
        "{}",
        partial.text
    );
    assert_eq!(s.eval("news.checked"), "false");
    assert_eq!(s.eval("fname.value"), "\"Hopper\"");
    let first = s.fails("fill_form", json!({"fields": [{"value": "x"}]}));
    assert!(
        first.text.contains("Nothing before it was filled"),
        "{}",
        first.text
    );
    let wrong = s.fails(
        "fill_form",
        json!({"fields": [{"ref": name, "value": true}]}),
    );
    assert!(wrong.text.contains("takes a string"), "{}", wrong.text);
    let option = s.fails(
        "fill_form",
        json!({"fields": [{"ref": size, "value": "Huge"}]}),
    );
    assert!(
        option.text.contains("no option \"Huge\""),
        "{}",
        option.text
    );
    for arguments in [json!({"fields": []}), json!({})] {
        let empty = s.fails("fill_form", arguments);
        assert!(empty.text.contains("give fields"), "{}", empty.text);
    }

    let right = s.ok(
        "scroll",
        json!({"selector": "#pane", "direction": "right", "amount": 300}),
    );
    assert!(
        right.text.contains("scrolled right to x=300"),
        "{}",
        right.text
    );
    assert!(right.text.contains("in #pane"), "{}", right.text);
    assert_eq!(s.eval("document.getElementById('pane').scrollLeft"), "300");
    assert_eq!(s.eval("scrollX"), "0", "only the pane scrolled");
    let left = s.ok("scroll", json!({"selector": "#pane", "direction": "left"}));
    assert!(left.text.contains("Pane: "), "{}", left.text);
    let after: u32 = s
        .eval("document.getElementById('pane').scrollLeft")
        .parse()
        .expect("a scroll offset");
    assert!(after < 300, "scrolling left moved from 300 to {after}");
}

/// Dialogs are answered and reported, `handle_dialog` says when there is
/// nothing to answer, and `handoff` works headless only with a condition.
#[test]
fn dialogs_and_handoff() {
    let mut s = Sweep::start("sweep-dialogs");
    s.open("tools.html");
    let alert = s.find("button \"Alert\"");
    let confirm = s.find("button \"Confirm\"");
    let prompt = s.find("button \"Prompt\"");

    let alerted = s.ok("click", json!({"ref": alert, "diff": "summary"}));
    assert!(
        alerted
            .text
            .contains("dialog: alert \"hi there\" -> accepted"),
        "{}",
        alerted.text
    );
    s.ok("wait_for", json!({"text": "Result: after alert"}));
    let confirmed = s.ok("click", json!({"ref": confirm}));
    assert!(
        confirmed
            .text
            .contains("dialog: confirm \"sure?\" -> dismissed"),
        "{}",
        confirmed.text
    );
    assert!(
        confirmed.text.contains("Result: Confirm false"),
        "{}",
        confirmed.text
    );
    let prompted = s.ok("click", json!({"ref": prompt}));
    assert!(
        prompted
            .text
            .contains("dialog: prompt \"name?\" -> dismissed"),
        "{}",
        prompted.text
    );
    assert!(
        prompted.text.contains("Result: Prompt null"),
        "{}",
        prompted.text
    );
    let reported_once = s.ok("snapshot", json!({}));
    assert!(
        !reported_once.text.contains("dialog:"),
        "{}",
        reported_once.text
    );

    for arguments in [
        json!({"accept": true}),
        json!({"accept": false, "prompt_text": "Zed"}),
    ] {
        let nothing = s.ok("handle_dialog", arguments);
        assert!(
            nothing.text.contains("No dialog is open"),
            "{}",
            nothing.text
        );
    }
    let undecided = s.fails("handle_dialog", json!({}));
    assert!(
        undecided.text.contains("give accept as true or false"),
        "{}",
        undecided.text
    );

    let headless = s.fails("handoff", json!({"reason": "log in please"}));
    assert!(
        headless.text.contains("impossible in headless mode"),
        "{}",
        headless.text
    );
    let unreasoned = s.fails("handoff", json!({"text": "Result"}));
    assert!(unreasoned.text.contains("reason"), "{}", unreasoned.text);
    let blank = s.fails("handoff", json!({"reason": "  ", "text": "Result"}));
    assert!(blank.text.contains("needs a reason"), "{}", blank.text);
    let met = s.ok(
        "handoff",
        json!({"reason": "wait", "text": "Result: Prompt null", "timeout_ms": 5000}),
    );
    assert!(
        met.text.contains("handoff ended: condition met"),
        "{}",
        met.text
    );
    let by_selector = s.ok(
        "handoff",
        json!({"reason": "wait", "selector": "#fname", "timeout_ms": 5000, "diff": "summary"}),
    );
    assert!(
        by_selector.text.contains("condition met"),
        "{}",
        by_selector.text
    );
    let expired = s.ok(
        "handoff",
        json!({"reason": "wait", "text": "never appears", "timeout_ms": 700}),
    );
    assert!(
        expired.text.contains("handoff ended: timed out after"),
        "{}",
        expired.text
    );
    let still_there = s.ok(
        "handoff",
        json!({"reason": "wait", "text": "Result", "gone": true, "timeout_ms": 700}),
    );
    assert!(
        still_there.text.contains("timed out"),
        "{}",
        still_there.text
    );
    let vanished = s.ok(
        "handoff",
        json!({"reason": "wait", "text": "never appears", "gone": true, "timeout_ms": 5000}),
    );
    assert!(vanished.text.contains("condition met"), "{}", vanished.text);
    let ref_wait = s.ok(
        "handoff",
        json!({"reason": "wait", "ref": "e9999", "timeout_ms": 600}),
    );
    assert!(ref_wait.text.contains("timed out"), "{}", ref_wait.text);
    let twice = s.fails(
        "handoff",
        json!({"reason": "wait", "text": "a", "selector": "b"}),
    );
    assert!(
        twice.text.contains("exactly one of text, selector, ref"),
        "{}",
        twice.text
    );
}

/// `record`: start, status and stop, the files of a recording, secrets left
/// out of them, and the errors of each action.
#[test]
fn record_tool() {
    let mut s = Sweep::start("sweep-record");
    let folder = s.profile.join("recording");
    let idle = s.ok("record", json!({}));
    assert!(
        idle.text
            .contains("No recording of this session is under way"),
        "{}",
        idle.text
    );
    let relative = s.fails(
        "record",
        json!({"action": "start", "folder": "relative/dir"}),
    );
    assert!(relative.text.contains("absolute path"), "{}", relative.text);
    let bogus = s.fails("record", json!({"action": "bogus"}));
    assert!(
        bogus.text.contains("start, stop or status"),
        "{}",
        bogus.text
    );
    let unstarted = s.fails("record", json!({"action": "stop"}));
    assert!(
        unstarted
            .text
            .contains("No recording of this session is under way"),
        "{}",
        unstarted.text
    );

    let started = s.ok(
        "record",
        json!({"action": "start", "folder": folder.display().to_string()}),
    );
    assert!(
        started
            .text
            .contains(&format!("Recording into {}", folder.display())),
        "{}",
        started.text
    );
    let status = s.ok("record", json!({"action": "status"}));
    assert!(status.text.contains("0 steps so far"), "{}", status.text);
    let again = s.fails(
        "record",
        json!({"action": "start", "folder": folder.display().to_string()}),
    );
    assert!(again.text.contains("already under way"), "{}", again.text);

    s.open("login.html");
    let user = s.find("textbox \"Username\"");
    let pass = s.find("textbox \"Password\"");
    s.ok(
        "fill",
        json!({"ref": user, "text": "alice", "diff": "none"}),
    );
    s.ok(
        "fill",
        json!({"ref": pass, "text": "hunter2-secret", "diff": "none"}),
    );
    s.ok(
        "fill_form",
        json!({"fields": [{"ref": pass, "value": "hunter2-again"}], "diff": "none"}),
    );
    s.ok(
        "type",
        json!({"selector": "#pass", "text": "hunter2-typed", "diff": "none"}),
    );
    let midway = s.ok("record", json!({"action": "status"}));
    assert!(midway.text.contains("7 steps so far"), "{}", midway.text);
    let stopped = s.ok("record", json!({"action": "stop"}));
    assert!(
        stopped.text.contains("Recording stopped"),
        "{}",
        stopped.text
    );
    assert!(stopped.text.contains("7 steps"), "{}", stopped.text);
    let after = s.fails("record", json!({"action": "stop"}));
    assert!(
        after
            .text
            .contains("No recording of this session is under way"),
        "{}",
        after.text
    );

    let steps: Value = serde_json::from_str(
        &std::fs::read_to_string(folder.join("steps.json")).expect("steps.json"),
    )
    .expect("steps JSON");
    let tools: Vec<&str> = steps
        .as_array()
        .expect("step list")
        .iter()
        .filter_map(|step| step["tool"].as_str())
        .collect();
    assert_eq!(
        tools,
        [
            "navigate",
            "grep",
            "grep",
            "fill",
            "fill",
            "fill_form",
            "type"
        ]
    );
    for entry in std::fs::read_dir(&folder)
        .expect("recording folder")
        .flatten()
    {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".json") || name.ends_with(".md") {
            let content = std::fs::read_to_string(entry.path()).expect("text file");
            assert!(!content.contains("hunter2"), "{name} leaks the password");
        }
    }
    let summary = std::fs::read_to_string(folder.join("summary.md")).expect("summary.md");
    assert!(summary.contains("7 steps"), "{summary}");
    assert!(summary.contains("\"text\":\"alice\""), "{summary}");
    assert!(summary.contains("[redacted]"), "{summary}");
    let pictures = std::fs::read_dir(&folder)
        .expect("recording folder")
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".png"))
        .count();
    assert!(
        pictures >= 5,
        "one picture per step of a page, got {pictures}"
    );
}

/// A script that drives `sweep.html` through every `page` method that
/// reads or acts on a page; `@UPLOAD@` is the path of a file to upload.
const PAGE_FUNCTIONS_SCRIPT: &str = r##"await page.goto("/sweep.html");
const r = {};
r.title = await page.title();
r.url = await page.url();
r.h1 = await page.text("h1");
r.missing = await page.text("#nosuch");
r.hasCount = (await page.text()).includes("Count 0");
const count = await page.find({role: "button", name: "Count"});
await page.click(count);
await page.click("#count");
r.count = await page.text("#counted");
await page.hover("#hov");
r.hover = await page.text("#hovered");
await page.type("#name", "ab", {delay: 10});
await page.fill("#name", "zed");
r.echo = await page.text("#echo");
await page.select("#color", "blue");
r.picked = await page.text("#picked");
await page.check("#agree");
r.agreed = await page.text("#agreed");
await page.check("#agree", false);
r.unagreed = await page.text("#agreed");
await page.click("#keys");
await page.press("a");
await page.press("Enter", ["shift"]);
r.keys = await page.text("#keylog");
await page.drag(await page.find({name: "Drag me"}), await page.find({name: "Drop here"}));
r.dropped = await page.text("#dropped");
await page.waitFor({text: "Loaded later"});
await page.click("#vanish");
await page.waitFor({selector: "#vanish", gone: true});
r.vanished = await page.evaluate("!document.getElementById('vanish')");
r.fn = await page.evaluate((o) => o.x * 2, {x: 21});
r.grep = await page.grep("Item number 69", {over: "text", limit: 2});
r.grepSnapshot = await page.grep(/Go to login/);
r.read = (await page.read({format: "links", max_chars: 120})).slice(0, 120);
r.snapshot = (await page.snapshot({interactive: true})).slice(0, 60);
r.shot = (await page.screenshot()).length;
r.element = (await page.screenshot({selector: "#pad"})).length;
r.full = (await page.screenshot({fullPage: true})).length;
r.downloads = await page.downloads();
r.scrolled = await page.scroll({direction: "down", amount: 300});
r.top = await page.evaluate("scrollY");
await page.scroll("bottom");
r.bottom = await page.evaluate("scrollY > 1000");
await page.wait(50);
await page.upload("#file", "@UPLOAD@");
r.file = await page.text("#filed");
r.pdf = typeof await page.pdf();
return r;"##;

/// A script that watches the network of `tools.html`, then uses `check`,
/// `log`, `console`, `sleep`, the timers and `parallel`.
const NETWORK_AND_HELPERS_SCRIPT: &str = r##"const r = {};
r.goto = await page.goto("/tools.html");
await page.click("#fetch");
r.resp = await page.waitForResponse("*/data.json*");
await page.click("#post");
r.resp2 = await page.waitForResponse("/echo", {type: "fetch", timeout: 5000});
await page.click("#missing");
await page.waitFor({text: "Missing 404"});
r.reqs = await page.requests("data");
r.all = (await page.requests()).length;
r.count = await page.count();
r.countData = await page.count("data.json");
await page.click("#refused");
await page.waitFor({text: "Result: Refused"});
r.countFailed = (await page.count()).failed;
r.timeoutError = await page.waitForResponse("never-here", {timeout: 300}).then(() => "none", (e) => e.message);
r.nav = await page.navigate("/tools2.html");
r.alias = typeof page.wait_for;
let fired = 0;
const cancelled = setTimeout(() => { fired += 10; }, 20);
setTimeout(() => { fired += 1; }, 20);
clearTimeout(cancelled);
await sleep(120);
r.fired = fired;
log("a", 1, {b: 2});
console.log("c");
console.warn("w");
console.error("e");
console.info("i");
r.checked = [check("yes", true), check("no", false, {why: 1}), check("plain", 1, "detail text")];
r.parallel = await parallel([1, 2, 3], async (n) => { if (n === 2) throw new Error("boom"); await sleep(20); return n * 2; });
r.limited = await parallel([1, 2, 3, 4], async (n) => n, 2);
return r;"##;

/// A script that uses contexts, pages of a context, `browser.*` and page
/// handles; `@BASE@` is the address of the fixture server.
const CONTEXTS_SCRIPT: &str = r##"await page.goto("/tools.html");
const r = {};
const ctx = await browser.newContext({device: "iPhone 15", locale: "de-DE", timezone: "Europe/Berlin", userAgent: "CtxAgent/2"});
const first = await ctx.newPage();
await first.goto("/tools2.html");
r.info = await first.evaluate("[innerWidth, devicePixelRatio, navigator.language, Intl.DateTimeFormat().resolvedOptions().timeZone, navigator.userAgent].join('|')");
await first.evaluate("localStorage.setItem('k', 'ctxval')");
r.ctxStore = await first.evaluate("localStorage.getItem('k')");
r.mainStore = await page.evaluate("localStorage.getItem('k')");
r.tabsDuring = (await browser.tabs()).length;
const second = await ctx.newPage();
await second.goto("/tools2.html");
r.sharedStore = await second.evaluate("localStorage.getItem('k')");
await second.close();
r.closedError = await second.title().then(() => "none", (e) => e.message);
r.closedErrors = [];
for (const call of [() => second.url(), () => second.text("h1"), () => second.click("h1"), () => second.evaluate("1"), () => second.screenshot(), () => second.requests(), () => second.count(), () => second.waitForResponse("x"), () => second.goto("/tools2.html"), () => second.snapshot(), () => second.grep("a")]) {
  r.closedErrors.push(await call().then(() => "none", (e) => e.message));
}
await first.close();
await ctx.close();
r.tabsAfter = (await browser.tabs()).length;
const sized = await browser.newContext({viewport: {width: 600, height: 500}});
const small = await sized.newPage();
await small.goto("/tools2.html");
r.viewport = await small.evaluate("innerWidth + 'x' + innerHeight");
await sized.close();
const tabs = await browser.tabs(true);
r.someOwned = tabs.some((t) => t.owned);
const opened = await browser.open("@BASE@/tools2.html");
r.openedId = typeof opened.id;
r.otherHeading = await browser.page(opened.id).text("h1");
await browser.select(opened.id);
r.activeUrl = await page.url();
await browser.close(opened.id);
r.tabsEnd = (await browser.tabs()).length;
const bad = await browser.newContext({device: "Nokia 3310"}).newPage().then(() => "none", (e) => e.message);
r.badDevice = bad;
return r;"##;

/// Every `page` method of the sandbox on `sweep.html`: reads, actions, waits,
/// screenshots, downloads, scrolling, upload and pdf.
#[test]
fn run_sandbox_page_functions() {
    let mut s = Sweep::start("sweep-run-page");
    let upload =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/data.json");
    let quoted = serde_json::to_string(&upload.display().to_string()).expect("quote path");
    let script = PAGE_FUNCTIONS_SCRIPT.replace("\"@UPLOAD@\"", &quoted);
    let report = s.report(json!({"script": script, "base_url": base_url()}));
    assert_eq!(report["ok"], true, "{report}");
    assert!(report["steps"].as_u64().unwrap_or(0) > 20, "{report}");
    let v = &report["value"];
    assert_eq!(v["title"], "Sweep", "{v}");
    assert_eq!(v["url"], format!("{}/sweep.html", base_url()), "{v}");
    assert_eq!(v["h1"], "Sweep", "{v}");
    assert!(v["missing"].is_null(), "{v}");
    assert_eq!(v["hasCount"], true, "{v}");
    assert_eq!(v["count"], "Count 2", "{v}");
    assert_eq!(v["hover"], "Hovered: yes", "{v}");
    assert_eq!(v["echo"], "Echo: zed", "{v}");
    assert_eq!(v["picked"], "Picked: blue", "{v}");
    assert_eq!(v["agreed"], "Agreed: yes", "{v}");
    assert_eq!(v["unagreed"], "Agreed: no", "{v}");
    assert_eq!(v["keys"], "Keys: a shift+Enter", "{v}");
    assert_eq!(v["dropped"], "Dropped: yes", "{v}");
    assert_eq!(v["vanished"], true, "{v}");
    assert_eq!(v["fn"], 42, "{v}");
    assert!(v["grep"].to_string().contains("Item number 690"), "{v}");
    assert!(
        v["grepSnapshot"]
            .to_string()
            .contains("link \\\"Go to login\\\""),
        "{v}"
    );
    assert!(
        v["read"]
            .as_str()
            .unwrap_or("")
            .starts_with("- Go to login -> /login.html"),
        "{v}"
    );
    assert!(
        v["snapshot"]
            .as_str()
            .unwrap_or("")
            .starts_with("- heading \"Sweep\""),
        "{v}"
    );
    assert!(v["shot"].as_u64().unwrap_or(0) > 1000, "{v}");
    assert!(v["element"].as_u64().unwrap_or(0) > 100, "{v}");
    assert!(v["element"].as_u64() < v["shot"].as_u64(), "{v}");
    assert!(v["full"].as_u64() > v["shot"].as_u64(), "{v}");
    assert_eq!(v["downloads"], json!([]), "{v}");
    assert!(
        v["scrolled"]["message"]
            .as_str()
            .unwrap_or("")
            .starts_with("scrolled down to"),
        "{v}"
    );
    assert!(v["top"].as_u64().unwrap_or(0) > 0, "{v}");
    assert_eq!(v["bottom"], true, "{v}");
    assert_eq!(v["file"], "File: data.json", "{v}");
    assert_eq!(v["pdf"], "string", "{v}");
}

/// Network observation, `check`, `log`, `console`, timers and `parallel`
/// inside a script, and how failed checks are reported.
#[test]
fn run_sandbox_network_and_helpers() {
    let mut s = Sweep::start("sweep-run-network");
    let report = s.report(json!({"script": NETWORK_AND_HELPERS_SCRIPT, "base_url": base_url()}));
    assert_eq!(
        report["ok"], false,
        "a failed check fails the run: {report}"
    );
    assert_eq!(report["error"], Value::Null, "{report}");
    assert_eq!(
        (report["passed"].as_u64(), report["failed"].as_u64()),
        (Some(2), Some(1))
    );
    assert_eq!(
        report["checks"],
        json!([
            {"name": "yes", "ok": true, "detail": ""},
            {"name": "no", "ok": false, "detail": "{\"why\":1}"},
            {"name": "plain", "ok": true, "detail": "detail text"},
        ])
    );
    assert_eq!(report["logs"], json!(["a 1 {\"b\":2}", "c", "w", "e", "i"]));
    let v = &report["value"];
    assert!(
        v["goto"]
            .as_str()
            .unwrap_or("")
            .starts_with("ok: navigated to"),
        "{v}"
    );
    let resp = v["resp"].as_str().unwrap_or("");
    assert!(
        resp.contains("A request matching \"*/data.json*\" finished."),
        "{v}"
    );
    assert!(
        resp.contains("Response body:") && resp.contains("alpha"),
        "{v}"
    );
    let resp2 = v["resp2"].as_str().unwrap_or("");
    assert!(
        resp2.contains("POST ") && resp2.contains("payload-123"),
        "{v}"
    );
    assert!(
        resp2.contains("[redacted]") && !resp2.contains("topsecret"),
        "{v}"
    );
    let requests = v["reqs"].as_array().expect("request list");
    assert!(!requests.is_empty(), "{v}");
    assert!(
        requests
            .iter()
            .all(|line| line.as_str().unwrap_or("").contains("data.json")),
        "{v}"
    );
    assert_eq!(v["count"]["total"], v["all"], "{v}");
    assert!(v["count"]["statuses"]["404"].as_u64() >= Some(1), "{v}");
    assert_eq!(v["count"]["failed"], 0, "{v}");
    assert!(v["countData"]["total"].as_u64().unwrap_or(0) >= 1, "{v}");
    assert_eq!(
        v["countData"]["statuses"]["200"], v["countData"]["total"],
        "{v}"
    );
    assert_eq!(v["countFailed"], 1, "{v}");
    assert!(
        v["timeoutError"]
            .as_str()
            .unwrap_or("")
            .contains("No request matching \"never-here\" finished in 300 ms"),
        "{v}"
    );
    assert!(
        v["nav"]["message"]
            .as_str()
            .unwrap_or("")
            .starts_with("navigated to"),
        "{v}"
    );
    assert_eq!(v["alias"], "function", "{v}");
    assert_eq!(v["fired"], 1, "a cleared timer does not fire: {v}");
    assert_eq!(v["checked"], json!([true, false, true]), "{v}");
    assert_eq!(
        v["parallel"],
        json!([
            {"ok": true, "value": 2},
            {"ok": false, "error": "boom"},
            {"ok": true, "value": 6},
        ])
    );
    assert_eq!(
        v["limited"],
        json!([
            {"ok": true, "value": 1},
            {"ok": true, "value": 2},
            {"ok": true, "value": 3},
            {"ok": true, "value": 4},
        ])
    );
}

/// Contexts with their own storage, device, locale, time zone and user agent,
/// several pages in one context, closed pages, and the `browser` methods.
#[test]
fn run_sandbox_contexts_and_tabs() {
    let mut s = Sweep::start("sweep-run-contexts");
    let script = CONTEXTS_SCRIPT.replace("@BASE@", &base_url());
    let report = s.report(json!({"script": script, "base_url": base_url()}));
    assert_eq!(report["ok"], true, "{report}");
    let v = &report["value"];
    let info: Vec<&str> = v["info"].as_str().unwrap_or("").split('|').collect();
    assert_eq!(
        &info[1..],
        ["3", "de-DE", "Europe/Berlin", "CtxAgent/2"],
        "{v}"
    );
    assert_eq!(v["ctxStore"], "ctxval", "{v}");
    assert!(
        v["mainStore"].is_null(),
        "a context has its own storage: {v}"
    );
    assert_eq!(
        v["sharedStore"], "ctxval",
        "pages of a context share storage: {v}"
    );
    assert_eq!(
        v["tabsDuring"].as_u64(),
        v["tabsAfter"].as_u64().map(|n| n + 1),
        "{v}"
    );
    assert!(
        v["closedError"]
            .as_str()
            .unwrap_or("")
            .contains("the page is closed"),
        "{v}"
    );
    let rejections = v["closedErrors"].as_array().expect("closed page errors");
    assert_eq!(rejections.len(), 11, "{v}");
    assert!(
        rejections
            .iter()
            .all(|e| e.as_str().unwrap_or("").contains("the page is closed")),
        "every method of a closed page rejects: {v}"
    );
    assert_eq!(v["viewport"], "600x500", "{v}");
    assert_eq!(v["someOwned"], true, "{v}");
    assert_eq!(v["openedId"], "string", "{v}");
    assert_eq!(v["otherHeading"], "Second page", "{v}");
    assert!(
        v["activeUrl"]
            .as_str()
            .unwrap_or("")
            .ends_with("/tools2.html"),
        "{v}"
    );
    assert_eq!(v["tabsEnd"], v["tabsAfter"], "{v}");
    assert!(
        v["badDevice"]
            .as_str()
            .unwrap_or("")
            .contains("unknown device Nokia 3310"),
        "{v}"
    );
}

/// The options of `run`: output formats, errors, the time budget, diffs,
/// `tab`, `limit`, `human`, `record`, and saved recipes.
#[test]
fn run_options_and_recipes() {
    let mut s = Sweep::start("sweep-run-options");
    let base = base_url();

    let text = s.ok(
        "run",
        json!({"script": "log('hello'); return {a: [1, 2]};"}),
    );
    assert!(text.text.contains("result: {\"a\":[1,2]}"), "{}", text.text);
    assert!(text.text.contains("hello"), "{}", text.text);
    let thrown = s.ok("run", json!({"script": "throw new Error('kaboom')"}));
    assert!(
        thrown.text.contains("error: ") && thrown.text.contains("kaboom"),
        "{}",
        thrown.text
    );
    let report = s.report(json!({"script": "return 1 + 1"}));
    assert_eq!(report["value"], 2, "{report}");
    assert_eq!(report["ok"], true, "{report}");
    assert_eq!(report["recipe"], Value::Null, "{report}");
    assert_eq!(report["recording"], Value::Null, "{report}");
    let failed = s.fails(
        "run",
        json!({"script": "throw new Error('kaboom')", "format": "json"}),
    );
    assert!(
        failed.text.contains("script error: ") && failed.text.contains("kaboom"),
        "{}",
        failed.text
    );
    let plain = s.ok("run", json!({"script": "return 1", "format": "text"}));
    assert!(plain.text.contains("result: 1"), "{}", plain.text);
    let neither = s.fails("run", json!({}));
    assert!(neither.text.contains("give script"), "{}", neither.text);

    let slow = s.ok(
        "run",
        json!({"script": "await sleep(3000); return 1", "timeout_ms": 1000}),
    );
    assert!(slow.text.contains("wall-clock budget"), "{}", slow.text);

    let go = format!("await page.navigate('{base}/login.html'); return 1");
    let full = s.ok("run", json!({"script": go}));
    assert!(full.text.contains("Sign in"), "{}", full.text);
    let quiet = s.ok("run", json!({"script": go, "diff": "none"}));
    assert!(!quiet.text.contains("Sign in"), "{}", quiet.text);
    let brief = s.ok("run", json!({"script": format!("await page.navigate('{base}/sweep.html'); return 1"), "diff": "summary"}));
    assert!(brief.text.contains("lines"), "{}", brief.text);
    assert!(!brief.text.contains("heading"), "{}", brief.text);

    let opened = s.ok("tab_open", json!({"url": format!("{base}/login.html")}));
    assert!(opened.text.contains("Sign in"), "{}", opened.text);
    let tabs = s.ok("tab_list", json!({}));
    let sweep_tab = tabs
        .text
        .lines()
        .find(|line| line.contains("Sweep"))
        .and_then(|line| line.split_whitespace().nth(1))
        .expect("the sweep tab")
        .to_string();
    let there = s.ok(
        "run",
        json!({"script": "return await page.url()", "tab": sweep_tab}),
    );
    assert!(there.text.contains("/sweep.html"), "{}", there.text);
    let here = s.ok("run", json!({"script": "return await page.url()"}));
    assert!(here.text.contains("/login.html"), "{}", here.text);
    let nowhere = s.fails(
        "run",
        json!({"script": "return 1", "tab": "nosuchtab", "format": "text"}),
    );
    assert!(nowhere.text.contains("tab nosuchtab"), "{}", nowhere.text);

    let limited = s.report(json!({
        "script": "const c = await browser.newContext(); await c.newPage(); await c.newPage(); return 1",
        "limit": 1,
    }));
    assert_eq!(limited["ok"], false, "{limited}");
    assert!(
        limited["error"]
            .as_str()
            .unwrap_or("")
            .contains("1 pages are open already, which is the limit"),
        "{limited}"
    );
    let queued = s.report(json!({
        "script": "return await parallel([1, 2, 3, 4], async (n) => { const c = await browser.newContext(); const p = await c.newPage(); await p.goto('/tools2.html'); const h = await p.text('h1'); await c.close(); return h + n; })",
        "limit": 2,
        "base_url": base,
    }));
    assert_eq!(queued["ok"], true, "{queued}");
    let values: Vec<String> = queued["value"]
        .as_array()
        .expect("results")
        .iter()
        .map(|item| item["value"].as_str().unwrap_or("?").to_string())
        .collect();
    assert_eq!(
        values,
        [
            "Second page1",
            "Second page2",
            "Second page3",
            "Second page4"
        ]
    );

    let humane = s.report(json!({
        "script": "await page.goto('/sweep.html'); const t = Date.now(); await page.click('#count'); const took = Date.now() - t; return [took, await page.text('#counted')];",
        "base_url": base,
        "human": true,
    }));
    assert_eq!(humane["value"][1], "Count 1", "{humane}");
    assert!(
        humane["value"][0].as_u64().unwrap_or(0) >= 200,
        "a human click takes its time: {humane}"
    );

    let recorded = s.report(json!({
        "script": "await page.goto('/login.html'); return await page.title()",
        "base_url": base,
        "record": true,
    }));
    assert_eq!(recorded["value"], "Login", "{recorded}");
    let folder =
        std::path::PathBuf::from(recorded["recording"].as_str().expect("a recording folder"));
    let steps = std::fs::read_to_string(folder.join("steps.json")).expect("steps.json");
    assert!(steps.contains("\"tool\": \"navigate\""), "{steps}");
    assert!(folder.join("summary.md").exists());
    let parent = folder.parent().map(std::path::Path::to_path_buf);
    let _ = std::fs::remove_dir_all(&folder);
    if let Some(parent) = parent {
        let _ = std::fs::remove_dir(parent);
    }

    let saved = s.report(json!({
        "script": "await page.goto('/tools2.html'); return await page.title()",
        "save": "My Recipe!",
        "base_url": base,
    }));
    assert_eq!(saved["recipe"], "my-recipe", "{saved}");
    assert_eq!(saved["value"], "Tools two", "{saved}");
    let listed = s.ok("run", json!({"list": true}));
    let names: Value = serde_json::from_str(&unfenced(&listed.text)).expect("recipe list");
    assert_eq!(names["recipes"][0]["name"], "my-recipe", "{names}");
    assert_eq!(
        names["recipes"][0]["first"],
        "await page.goto('/tools2.html'); return await page.title()"
    );
    let again = s.report(json!({"recipe": "my-recipe"}));
    assert_eq!(again["value"], "Tools two", "{again}");
    assert_eq!(again["recipe"], "my-recipe", "{again}");
    let unknown = s.fails("run", json!({"recipe": "nope"}));
    assert!(
        unknown
            .text
            .contains("there is no recipe nope; saved recipes: my-recipe"),
        "{}",
        unknown.text
    );
    let unnamed = s.fails("run", json!({"script": "return 1", "save": "!!!"}));
    assert!(
        unnamed.text.contains("give save as a name"),
        "{}",
        unnamed.text
    );
}
