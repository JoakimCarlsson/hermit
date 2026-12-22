//! The control tools against a real page: emulation that survives a
//! navigation, a raw protocol command and the box of an element.

mod common;

use common::{Env, unfenced};
use hermit_agent::{ToolOptions, ToolSet};
use serde_json::json;

/// `emulate` sets a device the page sees, it stays through a navigation, `cdp`
/// answers an allowed command and refuses a navigation, and `bounding_box`
/// names an element by selector.
#[tokio::test(flavor = "multi_thread")]
async fn emulation_cdp_and_boxes() {
    let env = Env::new().await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    let url = env.url("login.html");
    tools
        .call("navigate", json!({"url": url, "diff": "none"}))
        .await
        .unwrap();
    let said = tools
        .call("emulate", json!({"width": 500, "height": 400}))
        .await
        .unwrap();
    assert!(said.text.contains("500 by 400"), "{}", said.text);
    tools
        .call("navigate", json!({"url": url, "diff": "none"}))
        .await
        .unwrap();
    let size = tools
        .call("evaluate", json!({"js": "window.innerWidth"}))
        .await
        .unwrap();
    assert!(unfenced(&size.text).starts_with("500"), "{}", size.text);
    let state = tools.call("emulate", json!({})).await.unwrap();
    assert!(state.text.contains("viewport 500 by 400"), "{}", state.text);
    let reset = tools.call("resize", json!({"reset": true})).await.unwrap();
    assert!(reset.text.contains("follows the pane"), "{}", reset.text);

    let metrics = tools
        .call("cdp", json!({"method": "Page.getLayoutMetrics"}))
        .await
        .unwrap();
    assert!(metrics.text.contains("layoutViewport"), "{}", metrics.text);
    let refused = tools
        .call(
            "cdp",
            json!({"method": "Page.navigate", "params": {"url": url}}),
        )
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("refused"), "{refused}");

    let found = tools
        .call("bounding_box", json!({"selector": "#user"}))
        .await
        .unwrap();
    assert!(found.text.contains("\"inViewport\":true"), "{}", found.text);
    let missing = tools
        .call("bounding_box", json!({"selector": "#nothing"}))
        .await;
    assert!(missing.is_err());
    env.close().await;
}
