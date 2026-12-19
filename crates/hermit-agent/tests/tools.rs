//! The transport-neutral tool layer.

mod common;

use common::{Env, ref_in};
use hermit_agent::cdp::resolve_endpoint;
use hermit_agent::tools::estimate_tokens;
use hermit_agent::{Error, ToolOptions, ToolSet};
use serde_json::json;

/// Every response ends with a footer matching its token estimate.
fn check_tokens(text: &str, tokens: usize) {
    assert_eq!(tokens, estimate_tokens(text), "{text}");
    assert!(text.ends_with(&format!("[~{tokens} tokens]")), "{text}");
}

/// Definitions are terse and complete.
#[test]
fn definitions_are_terse() {
    let defs = ToolSet::definitions();
    assert_eq!(defs.len(), 16);
    for d in &defs {
        assert!(d.description.len() < 260, "{} is too wordy", d.name);
        assert_eq!(d.input_schema["type"], "object");
    }
}

/// A full session through the tool layer, with token estimates on every response.
#[tokio::test(flavor = "multi_thread")]
async fn tool_session_with_tokens() {
    let env = Env::new().await;
    let tools = ToolSet::connect(env.endpoint()).await.unwrap();
    let url = env.url("login.html");
    let nav = tools.call("tab_open", json!({"url": url})).await.unwrap();
    check_tokens(&nav.text, nav.tokens);
    assert!(nav.text.contains("snapshot:"), "{}", nav.text);
    assert!(nav.image.is_none());
    let snap = tools
        .call("snapshot", json!({"interactive": true}))
        .await
        .unwrap();
    check_tokens(&snap.text, snap.tokens);
    let user = ref_in(&snap.text, "textbox \"Username\"");
    let pass = ref_in(&snap.text, "textbox \"Password\"");
    let submit = ref_in(&snap.text, "button \"Log in\"");
    for (name, args) in [
        ("fill", json!({"ref": user, "text": "alice"})),
        ("type", json!({"ref": pass, "text": "secret"})),
        ("hover", json!({"ref": submit})),
        ("scroll", json!({"direction": "down"})),
        ("wait_for", json!({"text": "Username", "timeout_ms": 1000})),
        ("tab_list", json!({})),
    ] {
        let r = tools.call(name, args).await.unwrap();
        check_tokens(&r.text, r.tokens);
    }
    let r = tools.call("click", json!({"ref": submit})).await.unwrap();
    check_tokens(&r.text, r.tokens);
    assert!(r.text.contains("Welcome, alice"), "{}", r.text);
    let shot = tools.call("screenshot", json!({})).await.unwrap();
    check_tokens(&shot.text, shot.tokens);
    assert_eq!(&shot.image.expect("png")[..4], b"\x89PNG");
    let list = tools.call("tab_list", json!({})).await.unwrap();
    assert!(list.text.contains('*'), "{}", list.text);
    env.close().await;
}

/// Argument errors and unknown tools are reported as errors.
#[tokio::test(flavor = "multi_thread")]
async fn bad_calls_are_errors() {
    let env = Env::at("basic.html").await;
    let tools = ToolSet::connect(env.endpoint()).await.unwrap();
    assert!(matches!(
        tools.call("nope", json!({})).await,
        Err(Error::InvalidArgument(_))
    ));
    assert!(matches!(
        tools.call("click", json!({})).await,
        Err(Error::InvalidArgument(_))
    ));
    env.close().await;
}

/// The same tools work through a `ws://` endpoint as through `http://`.
#[tokio::test(flavor = "multi_thread")]
async fn websocket_endpoint_works() {
    let env = Env::at("basic.html").await;
    let ws = resolve_endpoint(env.endpoint()).await.unwrap();
    assert!(ws.starts_with("ws://127.0.0.1:"), "{ws}");
    let tools = ToolSet::connect(&ws).await.unwrap();
    let list = tools.call("tab_list", json!({})).await.unwrap();
    check_tokens(&list.text, list.tokens);
    env.close().await;
}

/// A large snapshot is stored instead of returned inline.
#[tokio::test(flavor = "multi_thread")]
async fn large_snapshot_is_stored() {
    let env = Env::new().await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    env.page
        .navigate("data:text/html,<body><script>for(let i=0;i<1500;i++){const p=document.createElement('p');p.textContent='paragraph number '+i+' with some padding text';document.body.appendChild(p)}</script></body>")
        .await
        .unwrap();
    let r = tools
        .call("snapshot", json!({"interactive": false}))
        .await
        .unwrap();
    check_tokens(&r.text, r.tokens);
    assert!(
        r.text.contains("output stored as out-1"),
        "{}",
        &r.text[..200]
    );
    let page = tools
        .call("read_output", json!({"id": "out-1", "offset": 0}))
        .await
        .unwrap();
    assert!(page.text.contains("paragraph number 0"));
    env.close().await;
}

/// Tool responses are interactive by default; `interactive: false` gives the full tree.
#[tokio::test(flavor = "multi_thread")]
async fn tools_default_to_interactive_snapshots() {
    let env = Env::new().await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    let nav = tools
        .call("navigate", json!({"url": env.url("basic.html")}))
        .await
        .unwrap();
    assert!(nav.text.contains("- link \"Docs\""), "{}", nav.text);
    assert!(
        !nav.text.contains("- document") && !nav.text.contains("paragraph"),
        "{}",
        nav.text
    );
    let snap = tools.call("snapshot", json!({})).await.unwrap();
    assert!(!snap.text.contains("- document"), "{}", snap.text);
    let full = tools
        .call("snapshot", json!({"interactive": false}))
        .await
        .unwrap();
    assert!(full.text.contains("- document \"Basic\""), "{}", full.text);
    assert!(full.text.contains("paragraph"), "{}", full.text);
    let script = tools
        .call(
            "run",
            json!({"script": "return (await page.snapshot()).split('\\n').length"}),
        )
        .await
        .unwrap();
    assert!(script.text.contains("result: 4"), "{}", script.text);
    env.close().await;
}
