//! A correctness sweep: every tool through MCP, with the real helper, on
//! the `sweep.html` fixture.

mod common;

use std::path::PathBuf;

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
    assert!(
        clicked.text.contains(&saved.display().to_string()),
        "{}",
        clicked.text
    );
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

/// A response made while a navigation is still loading says so instead of
/// presenting the old page as final; `snapshot` waits for the load first.
#[test]
fn loading_pages_are_flagged() {
    let mut s = Sweep::start("sweep-slow");
    s.open("goslow.html");
    let link = s.find("link \"Go slow\"");
    let clicked = s.ok("click", json!({"ref": link}));
    assert!(
        clicked.text.contains("page still loading"),
        "{}",
        clicked.text
    );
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
