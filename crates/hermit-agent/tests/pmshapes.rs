//! The argument shapes of the core tools: integer refs, selectors, points,
//! `submit`, `human`, drag ends as objects and element screenshots.

mod common;

use common::{Env, ref_in};
use hermit_agent::{ToolOptions, ToolSet};
use serde_json::json;

/// A tool set on a fresh tab with the fixture loaded.
async fn tools_at(fixture: &str) -> (Env, ToolSet) {
    let env = Env::new().await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    tools
        .call("navigate", json!({"url": env.url(fixture), "diff": "none"}))
        .await
        .unwrap();
    (env, tools)
}

/// Integer and numeric-string refs, selectors, `submit` and `human` all
/// reach the same elements.
#[tokio::test(flavor = "multi_thread")]
async fn refs_selectors_and_options() {
    let (env, tools) = tools_at("login.html").await;
    let snap = tools.call("snapshot", json!({})).await.unwrap();
    let user = ref_in(&snap.text, "textbox \"Username\"");
    let number: u64 = user[1..].parse().unwrap();
    let r = tools
        .call("fill", json!({"ref": number, "text": "alice"}))
        .await
        .unwrap();
    assert!(r.text.contains("filled"), "{}", r.text);
    let r = tools
        .call("fill", json!({"ref": number.to_string(), "text": "bob"}))
        .await
        .unwrap();
    assert!(r.text.contains("filled"), "{}", r.text);
    let r = tools
        .call(
            "type",
            json!({"selector": "#pass", "text": "nope", "submit": true, "delay_ms": 5}),
        )
        .await
        .unwrap();
    assert!(r.text.contains("pressed Enter"), "{}", r.text);
    assert!(r.text.contains("Invalid credentials"), "{}", r.text);
    let r = tools
        .call("click", json!({"selector": "button", "human": true}))
        .await
        .unwrap();
    assert!(r.text.contains("clicked button"), "{}", r.text);
    let r = tools.call("click", json!({"x": 5, "y": 5})).await.unwrap();
    assert!(r.text.contains("clicked at"), "{}", r.text);
    let r = tools
        .call("evaluate", json!({"expression": "1 + 1"}))
        .await
        .unwrap();
    assert!(r.text.contains('2'), "{}", r.text);
    let r = tools
        .call("screenshot", json!({"selector": "h1"}))
        .await
        .unwrap();
    assert_eq!(&r.image.expect("png")[..4], b"\x89PNG");
    let both = tools
        .call("screenshot", json!({"selector": "h1", "full_page": true}))
        .await;
    assert!(both.is_err());
    let nav = tools
        .call("navigate", json!({"url": env.url("login.html")}))
        .await
        .unwrap();
    assert!(nav.text.contains("HTTP 200"), "{}", nav.text);
    env.close().await;
}
