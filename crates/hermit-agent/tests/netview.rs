//! The `console` and `network` tools against a page that logs and fetches.

mod common;

use common::Env;
use hermit_agent::{ToolOptions, ToolSet};
use serde_json::json;

/// The page's console messages and requests are told, filtered and read in
/// full.
#[tokio::test(flavor = "multi_thread")]
async fn console_and_network_report_what_the_page_did() {
    let env = Env::new().await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    tools
        .call(
            "navigate",
            json!({"url": env.url("netlog.html"), "diff": "none"}),
        )
        .await
        .unwrap();
    let waited = tools
        .call(
            "network",
            json!({"wait_for": "probe=1", "timeout_ms": 10000}),
        )
        .await
        .unwrap();
    assert!(waited.text.contains("Response body:"), "{}", waited.text);
    let console = tools.call("console", json!({})).await.unwrap();
    assert!(
        console.text.contains("[log] hello console 7"),
        "{}",
        console.text
    );
    assert!(
        console.text.contains("[error] broken thing"),
        "{}",
        console.text
    );
    assert!(console.text.contains("[cursor: "), "{}", console.text);
    let errors = tools
        .call("console", json!({"level": "error", "since": 1}))
        .await
        .unwrap();
    assert!(!errors.text.contains("hello console"), "{}", errors.text);

    let listed = tools
        .call("network", json!({"filter": "probe", "type": "fetch"}))
        .await
        .unwrap();
    assert!(listed.text.contains("GET"), "{}", listed.text);
    assert!(listed.text.contains("-> 200 (fetch)"), "{}", listed.text);
    let number = listed
        .text
        .lines()
        .find_map(|line| line.strip_prefix('#'))
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap()
        .to_string();
    let one = tools
        .call("network", json!({"request": number}))
        .await
        .unwrap();
    assert!(one.text.contains("Response headers"), "{}", one.text);

    let cleared = tools.call("network", json!({"clear": true})).await.unwrap();
    assert!(cleared.text.contains("[the requests were cleared]"));
    let empty = tools.call("network", json!({})).await.unwrap();
    assert!(
        empty.text.contains("No requests were made."),
        "{}",
        empty.text
    );
    env.close().await;
}
