//! The transport-neutral tool layer.

mod common;

use common::{Env, ref_in, unfenced};
use hermit_agent::cdp::resolve_endpoint;
use hermit_agent::tools::estimate_tokens;
use hermit_agent::{Error, Profile, ToolOptions, ToolSet};
use serde_json::json;

/// Every response ends with a footer matching its token estimate.
fn check_tokens(text: &str, tokens: usize) {
    assert_eq!(tokens, estimate_tokens(text), "{text}");
    assert!(text.ends_with(&format!("[~{tokens} tokens]")), "{text}");
}

/// Total size of definitions as a listing carries them, in estimated tokens.
fn listing_tokens(defs: &[hermit_agent::ToolDef]) -> usize {
    let listing: Vec<serde_json::Value> = defs
        .iter()
        .map(|d| json!({"name": d.name, "description": d.description, "inputSchema": d.input_schema}))
        .collect();
    serde_json::to_string(&listing).unwrap().len() / 3
}

/// Definitions are terse and complete, and the full listing stays small.
#[test]
fn definitions_are_terse() {
    let defs = ToolSet::definitions();
    assert_eq!(defs, ToolSet::definitions_for(Profile::Full));
    assert_eq!(defs.len(), 38);
    let described = [
        "console",
        "network",
        "resize",
        "emulate",
        "cdp",
        "highlight",
        "fill_form",
        "record",
    ];
    let wordy: Vec<&str> = defs
        .iter()
        .filter(|d| d.description.len() >= 260 && !described.contains(&d.name.as_str()))
        .map(|d| d.name.as_str())
        .collect();
    assert!(wordy.is_empty(), "{wordy:?} are too wordy");
    for d in &defs {
        assert_eq!(d.input_schema["type"], "object");
    }
    assert!(listing_tokens(&defs) < 8000, "{}", listing_tokens(&defs));
    for name in [
        "navigate", "click", "hover", "type", "fill", "select", "press", "scroll", "wait_for",
        "tab_open", "run", "check", "drag", "upload",
    ] {
        let d = defs.iter().find(|d| d.name == name).unwrap();
        assert_eq!(
            d.input_schema["properties"]["diff"]["enum"],
            json!(["full", "summary", "none"]),
            "{name}"
        );
    }
}

/// The run profile lists only `run` and `read_output`, and the `run`
/// description alone documents every sandbox call.
#[test]
fn run_profile_is_self_contained() {
    let defs = ToolSet::definitions_for(Profile::Run);
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["run", "read_output"]);
    let reference = &defs[0].description;
    for call in [
        "page.navigate",
        "click(",
        "hover(",
        "type(",
        "fill(",
        "select(",
        "check(",
        "press(",
        "scroll(",
        "drag(",
        "upload(",
        "waitFor(",
        "snapshot(",
        "find(",
        "grep(",
        "read(",
        "url()",
        "text()",
        "evaluate(",
        "pdf(",
        "downloads()",
        "browser.tabs(",
        "open(",
        "close(",
        "select(id)",
        "page(id)",
        "log(",
        "read_output",
        "clickable",
    ] {
        assert!(reference.contains(call), "run reference misses {call}");
    }
    assert!(listing_tokens(&defs) < 1000, "{}", listing_tokens(&defs));
    assert!(listing_tokens(&defs) * 3 < listing_tokens(&ToolSet::definitions()) * 2);
}

/// Every listed tool is callable: a call without arguments fails on its
/// arguments or the page, never as an unknown tool.
#[tokio::test(flavor = "multi_thread")]
async fn every_listed_tool_is_known() {
    let env = Env::at("basic.html").await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    let skipped = ["pdf", "tab_open"];
    for d in ToolSet::definitions()
        .into_iter()
        .filter(|d| !skipped.contains(&d.name.as_str()))
    {
        if let Err(Error::InvalidArgument(m)) = tools.call(&d.name, json!({})).await {
            assert!(!m.contains("unknown tool"), "{} is not callable", d.name);
        }
    }
    env.close().await;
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

/// A navigate response above the snapshot cap shows the first lines, one
/// note with the omitted counts and an output id, and the rest is stored.
#[tokio::test(flavor = "multi_thread")]
async fn navigate_snapshot_is_capped() {
    let env = Env::new().await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    let page = "data:text/html,<body><script>for(let i=0;i<1500;i++){const b=document.createElement('button');b.textContent='button number '+i;document.body.appendChild(b)}</script></body>";
    let r = tools.call("navigate", json!({"url": page})).await.unwrap();
    check_tokens(&r.text, r.tokens);
    assert!(r.text.len() < 16_500, "{} bytes", r.text.len());
    assert!(r.text.contains("button \"button number 0\""), "{}", r.text);
    assert!(!r.text.contains("button number 1499"), "{}", r.text);
    let note = r.text.lines().rev().nth(2).unwrap();
    assert!(
        note.contains("lines (~") && note.contains("omitted"),
        "{note}"
    );
    assert!(note.contains("output stored as out-1"), "{note}");
    assert!(note.contains("grep or read_output"), "{note}");
    let rest = tools
        .call("read_output", json!({"id": "out-1", "offset": 15000}))
        .await
        .unwrap();
    assert!(rest.text.contains("button number"), "{}", rest.text);
    env.close().await;
}

/// A diff above the diff cap is cut the same way, at 10 KB.
#[tokio::test(flavor = "multi_thread")]
async fn diff_is_capped() {
    let env = Env::new().await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    let page = "data:text/html,<body><button id=go onclick=\"for(let i=0;i<1500;i++){const b=document.createElement('button');b.textContent='added button '+i;document.body.appendChild(b)}\">Go</button><script>for(let i=0;i<2000;i++){const b=document.createElement('button');b.textContent='old button '+i;document.body.appendChild(b)}</script></body>";
    let nav = tools.call("navigate", json!({"url": page})).await.unwrap();
    let go = ref_in(&nav.text, "button \"Go\"");
    let r = tools.call("click", json!({"ref": go})).await.unwrap();
    check_tokens(&r.text, r.tokens);
    assert!(r.text.contains("diff:\n"), "{}", r.text);
    assert!(r.text.len() < 11_500, "{} bytes", r.text.len());
    assert!(r.text.contains("added button 0"), "{}", r.text);
    assert!(
        r.text.contains("omitted; output stored as out-"),
        "{}",
        r.text
    );
    env.close().await;
}

/// `diff: "summary"` makes every action response one line; `"none"` leaves
/// only the outcome and does no snapshot work.
#[tokio::test(flavor = "multi_thread")]
async fn diff_modes() {
    let env = Env::new().await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    let url = env.url("login.html");
    let nav = tools
        .call("navigate", json!({"url": url, "diff": "summary"}))
        .await
        .unwrap();
    check_tokens(&nav.text, nav.tokens);
    let inner = unfenced(&nav.text);
    let body = inner.lines().next().unwrap();
    assert_eq!(inner.lines().count(), 2, "{inner}");
    assert!(body.starts_with("ok: navigated to "), "{body}");
    assert!(
        body.contains("; +") && body.contains(" -0 lines") && !body.contains("url: "),
        "{body}"
    );
    let snap = tools.call("snapshot", json!({})).await.unwrap();
    let user = ref_in(&snap.text, "textbox \"Username\"");
    let submit = ref_in(&snap.text, "button \"Log in\"");
    let hover = tools
        .call("hover", json!({"ref": submit, "diff": "summary"}))
        .await
        .unwrap();
    assert!(
        unfenced(&hover.text).starts_with(&format!("ok: hovered {submit}; no change\n[~")),
        "{}",
        hover.text
    );
    let fill = tools
        .call(
            "fill",
            json!({"ref": user, "text": "alice", "diff": "none"}),
        )
        .await
        .unwrap();
    let inner = unfenced(&fill.text);
    assert_eq!(inner.lines().next().unwrap(), format!("ok: filled {user}"));
    assert_eq!(inner.lines().count(), 2, "{inner}");
    let pass = ref_in(&snap.text, "textbox \"Password\"");
    tools
        .call(
            "fill",
            json!({"ref": pass, "text": "secret", "diff": "none"}),
        )
        .await
        .unwrap();
    let click = tools
        .call("click", json!({"ref": submit, "diff": "summary"}))
        .await
        .unwrap();
    let line = unfenced(&click.text).lines().next().unwrap().to_string();
    assert!(
        line.starts_with(&format!("ok: clicked {submit}; +")),
        "{line}"
    );
    assert!(line.ends_with(" lines"), "{line}");
    let full = tools.call("snapshot", json!({})).await.unwrap();
    assert!(full.text.contains("Welcome, alice"), "{}", full.text);
    let bad = tools
        .call("hover", json!({"ref": submit, "diff": "loud"}))
        .await;
    assert!(matches!(bad, Err(Error::InvalidArgument(_))));
    let run = tools
        .call("run", json!({"script": "return 1", "diff": "none"}))
        .await
        .unwrap();
    let inner = unfenced(&run.text);
    assert_eq!(inner.lines().next().unwrap(), "result: 1");
    assert_eq!(inner.lines().count(), 2, "{inner}");
    env.close().await;
}
