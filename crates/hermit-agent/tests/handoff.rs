//! Human hand-off: the Done click, the completion condition, the timeout and
//! the headless refusal.

mod common;

use std::time::Duration;

use common::{Env, unfenced};
use hermit_agent::{
    Error, HandoffOptions, Outcome, Page, SnapshotOptions, ToolOptions, ToolSet, WaitOptions,
};
use serde_json::{Value, json};
use tokio::task::JoinHandle;

/// Finds the first node named `name` under `node`, looking through children
/// and shadow roots.
fn find_node<'a>(node: &'a Value, name: &str) -> Option<&'a Value> {
    if node["nodeName"] == name {
        return Some(node);
    }
    ["children", "shadowRoots"]
        .iter()
        .filter_map(|key| node[*key].as_array())
        .flatten()
        .find_map(|child| find_node(child, name))
}

/// The centre of the banner's Done button, found through the DevTools DOM
/// (which sees closed shadow roots), or `None` while there is no banner.
async fn done_button(page: &Page) -> Option<(f64, f64)> {
    let session = Some(page.session());
    let doc = page
        .cdp()
        .send(
            session,
            "DOM.getDocument",
            json!({"depth": -1, "pierce": true}),
        )
        .await
        .ok()?;
    let host = find_node(&doc["root"], "HERMIT-HANDOFF")?;
    let button = find_node(host, "BUTTON")?;
    let quads = page
        .cdp()
        .send(
            session,
            "DOM.getContentQuads",
            json!({"backendNodeId": button["backendNodeId"]}),
        )
        .await
        .ok()?;
    let quad: Vec<f64> = quads["quads"][0]
        .as_array()?
        .iter()
        .filter_map(Value::as_f64)
        .collect();
    let x = quad.iter().step_by(2).sum::<f64>() / 4.0;
    let y = quad.iter().skip(1).step_by(2).sum::<f64>() / 4.0;
    Some((x, y))
}

/// Waits up to ten seconds for the banner's Done button.
async fn wait_for_button(page: &Page) -> (f64, f64) {
    for _ in 0..200 {
        if let Some(at) = done_button(page).await {
            return at;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no handoff banner");
}

/// Starts a hand-off in the background.
fn start(page: &Page, opts: HandoffOptions) -> JoinHandle<hermit_agent::Result<Outcome>> {
    let page = page.clone();
    tokio::spawn(async move { page.handoff(&opts).await })
}

/// Options for a visible hand-off.
fn visible(reason: &str) -> HandoffOptions {
    HandoffOptions {
        reason: reason.into(),
        ..HandoffOptions::default()
    }
}

/// Waits for a background hand-off to end and returns its message.
async fn ended(task: JoinHandle<hermit_agent::Result<Outcome>>) -> String {
    tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("handoff ends")
        .unwrap()
        .unwrap()
        .message
}

/// A real click on Done ends the hand-off, also after a navigation during
/// it; the banner stays out of snapshots and is gone afterwards, and a call
/// of the binding without the nonce does nothing.
#[tokio::test(flavor = "multi_thread")]
async fn done_click_ends_handoff() {
    let env = Env::at("handoff.html").await;
    let task = start(&env.page, visible("solve the captcha"));
    wait_for_button(&env.page).await;
    let seen = env
        .page
        .snapshot(SnapshotOptions {
            interactive: false,
            max_depth: None,
        })
        .await
        .unwrap();
    assert!(!seen.text().contains("Done"), "{}", seen.text());
    assert!(!seen.text().contains("captcha"), "{}", seen.text());
    env.page
        .eval("window.__hermitHandoff('guess')")
        .await
        .unwrap();
    env.page.navigate(&env.url("basic.html")).await.unwrap();
    let (x, y) = wait_for_button(&env.page).await;
    assert!(!task.is_finished());
    env.page.click_at(x, y).await.unwrap();
    let message = ended(task).await;
    assert!(message.contains("person clicked Done"), "{message}");
    assert_eq!(
        env.page
            .eval("document.querySelectorAll('hermit-handoff').length")
            .await
            .unwrap(),
        json!(0)
    );
    env.close().await;
}

/// A condition that comes true ends the hand-off without a click.
#[tokio::test(flavor = "multi_thread")]
async fn condition_ends_handoff() {
    let env = Env::at("handoff.html").await;
    let mut opts = visible("verify yourself");
    opts.until = Some(WaitOptions {
        selector: Some("#cleared".into()),
        ..WaitOptions::default()
    });
    let task = start(&env.page, opts);
    wait_for_button(&env.page).await;
    env.page
        .eval("document.getElementById('finish').click()")
        .await
        .unwrap();
    let message = ended(task).await;
    assert!(message.contains("condition met"), "{message}");
    env.close().await;
}

/// Without a click or condition the hand-off ends at its timeout, normally.
#[tokio::test(flavor = "multi_thread")]
async fn timeout_ends_handoff() {
    let env = Env::at("handoff.html").await;
    let mut opts = visible("log in");
    opts.timeout_ms = Some(700);
    let outcome = env.page.handoff(&opts).await.unwrap();
    assert!(outcome.message.contains("timed out"), "{}", outcome.message);
    assert!(done_button(&env.page).await.is_none());
    env.close().await;
}

/// Headless pages refuse a hand-off without a condition, and wait on the
/// condition alone when there is one.
#[tokio::test(flavor = "multi_thread")]
async fn headless_needs_a_condition() {
    let env = Env::at("handoff.html").await;
    let mut opts = visible("log in");
    opts.headless = true;
    assert!(matches!(
        env.page.handoff(&opts).await,
        Err(Error::InvalidArgument(m)) if m.contains("headless")
    ));
    opts.until = Some(WaitOptions {
        text: Some("Prove you are human".into()),
        ..WaitOptions::default()
    });
    let outcome = env.page.handoff(&opts).await.unwrap();
    assert!(
        outcome.message.contains("condition met"),
        "{}",
        outcome.message
    );
    assert!(done_button(&env.page).await.is_none());
    env.close().await;
}

/// The tool refuses in a headless browser unless given a condition, and its
/// result is fenced.
#[tokio::test(flavor = "multi_thread")]
async fn tool_in_headless_browser() {
    let env = Env::at("handoff.html").await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    let refused = tools.call("handoff", json!({"reason": "log in"})).await;
    assert!(matches!(refused, Err(Error::InvalidArgument(m)) if m.contains("headless")));
    let ok = tools
        .call(
            "handoff",
            json!({"reason": "log in", "text": "Prove you are human"}),
        )
        .await
        .unwrap();
    assert!(unfenced(&ok.text).contains("condition met"), "{}", ok.text);
    env.close().await;
}
