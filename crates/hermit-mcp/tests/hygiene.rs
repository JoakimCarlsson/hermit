//! Session hygiene: tabs opened through a server are closed when it exits,
//! and tabs it did not open are never touched.

mod common;

use std::time::{Duration, Instant};

use common::{Chromium, McpClient, base_url, helper_path, page_ids, process_alive, profile_path};
use serde_json::json;

/// Lists the browser's page ids once they equal `expected`, or as they are after
/// 5 s: `Target.closeTarget` answers before the closed tab leaves the list.
fn settled_page_ids(endpoint: &str, expected: &[String]) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let ids = page_ids(endpoint);
        if ids == expected || Instant::now() >= deadline {
            return ids;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// With `--cdp`, tabs the server opened are closed at exit while the tab the browser already had survives.
#[test]
fn attach_mode_closes_only_its_own_tabs() {
    let chromium = Chromium::start();
    let before = page_ids(&chromium.endpoint);
    assert_eq!(before.len(), 1, "{before:?}");
    let mut client = McpClient::spawn(&["--cdp".into(), chromium.endpoint.clone()]);
    client.initialize();
    let url = format!("{}/login.html", base_url());
    for _ in 0..2 {
        let opened = client.call_tool("tab_open", json!({"url": url}));
        assert!(!opened.is_error, "{}", opened.text);
    }
    let script = client.call_tool(
        "run",
        json!({"script": "await browser.open(\"about:blank\"); return \"ok\";"}),
    );
    assert!(!script.is_error, "{}", script.text);
    assert!(
        page_ids(&chromium.endpoint).len() >= 4,
        "{:?}",
        page_ids(&chromium.endpoint)
    );
    assert!(client.finish(), "server exits on stdin EOF");
    assert_eq!(settled_page_ids(&chromium.endpoint, &before), before);
}

/// A server that only attached, listed tabs and navigated leaves every tab open.
#[test]
fn attach_mode_without_opening_leaves_tabs_alone() {
    let chromium = Chromium::start();
    let before = page_ids(&chromium.endpoint);
    let mut client = McpClient::spawn(&["--cdp".into(), chromium.endpoint.clone()]);
    client.initialize();
    let listed = client.call_tool("tab_list", json!({}));
    assert!(!listed.is_error, "{}", listed.text);
    let navigated = client.call_tool("navigate", json!({"url": "about:blank"}));
    assert!(!navigated.is_error, "{}", navigated.text);
    assert!(client.finish());
    assert_eq!(page_ids(&chromium.endpoint), before);
}

/// With its own helper, exit still stops the helper after tabs were opened.
#[test]
fn helper_mode_exits_cleanly_after_opening_tabs() {
    let profile = profile_path("hygiene");
    let mut client = McpClient::spawn(&[
        "--helper".into(),
        helper_path().display().to_string(),
        "--no-adblock".into(),
        "--profile".into(),
        profile.display().to_string(),
    ]);
    client.initialize();
    let opened = client.call_tool("tab_open", json!({"url": "about:blank"}));
    assert!(!opened.is_error, "{}", opened.text);
    assert!(client.finish());
    assert!(!process_alive(&profile.display().to_string()));
    let _ = std::fs::remove_dir_all(&profile);
}
