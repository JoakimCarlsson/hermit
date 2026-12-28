//! Popups: tabs a page opens itself belong to the session, become active, are
//! told of in the answers and give the opener back when they close.

mod common;

use common::Env;
use hermit_agent::{ToolOptions, ToolSet};
use serde_json::json;

/// The tools of the browser of `env`.
fn tools(env: &Env) -> ToolSet {
    ToolSet::from_browser(env.browser.clone(), ToolOptions::default())
}

/// The id of the active tab of `env`.
async fn active(env: &Env) -> String {
    let tabs = env.browser.tabs().await.unwrap();
    tabs.into_iter().find(|t| t.active).expect("active").id
}

/// A click that opens a popup, by script or by link, says so and moves the
/// active tab to it; the opener is active again once the popup closes.
#[tokio::test(flavor = "multi_thread")]
async fn a_popup_becomes_active_and_gives_back() {
    let env = Env::at("popup.html").await;
    let set = tools(&env);
    for selector in ["#open", "#link"] {
        let clicked = set.call("click", json!({"selector": selector})).await;
        let text = clicked.unwrap().text;
        let popup = active(&env).await;
        assert_ne!(popup, env.page.id());
        assert!(
            text.contains(&format!("popup opened: tab {popup}")),
            "{text}"
        );
        let seen = set
            .call(
                "wait_for",
                json!({"selector": "input, textarea, select", "diff": "full"}),
            )
            .await
            .unwrap();
        assert!(!seen.text.contains("popup opened"), "{}", seen.text);
        env.browser.page(Some(&popup)).await.unwrap();
        let script = "setTimeout(() => window.close(), 0); location.pathname";
        let left = set.call("evaluate", json!({"js": script})).await.unwrap();
        assert!(left.text.contains("/form.html"), "{}", left.text);
        if selector == "#link" {
            let _ = env.browser.close(&popup).await;
        } else {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let back = set.call("evaluate", json!({"js": "document.title"})).await;
            let back = back.unwrap().text;
            assert!(back.contains("Opener"), "{back}");
        }
        assert_eq!(active(&env).await, env.page.id());
    }
    env.close().await;
}

/// `page` stays on the opener during a script, `waitForPopup` gives the popup,
/// and a popup left open is active afterwards.
#[tokio::test(flavor = "multi_thread")]
async fn scripts_wait_for_popups() {
    let env = Env::at("popup.html").await;
    let set = tools(&env);
    let script = "await page.click('#open'); const popup = await page.waitForPopup(); \
        await browser.tabs(); const seen = [await page.url(), await popup.url()]; \
        await popup.close(); await page.click('#link'); const next = await page.waitForPopup(); \
        return { seen, next: next.id, url: await page.url() };";
    let ran = set.call("run", json!({"script": script})).await;
    let text = ran.unwrap().text;
    assert!(text.contains("/popup.html\",\""), "{text}");
    assert!(text.contains("/form.html\"]"), "{text}");
    let popup = active(&env).await;
    assert!(text.contains(&format!("\"next\":\"{popup}\"")), "{text}");
    assert!(
        text.contains(&format!("popup opened: tab {popup}")),
        "{text}"
    );
    let late = "try { await page.waitForPopup({timeout: 100}); } catch (e) { return e.message; }";
    let ran = set.call("run", json!({"script": late})).await.unwrap();
    assert!(ran.text.contains("no popup opened"), "{}", ran.text);
    env.browser.close(&popup).await.unwrap();
    env.close().await;
}

/// Popups belong to the session of their opener only, are closed with its
/// tabs, and those opened before an adoption are left alone.
#[tokio::test(flavor = "multi_thread")]
async fn popups_belong_to_their_session() {
    let env = Env::at("popup.html").await;
    let set = tools(&env);
    set.call("click", json!({"selector": "#open"}))
        .await
        .unwrap();
    let popup = active(&env).await;
    let other = env.other_session().await;
    assert!(other.tabs().await.unwrap().is_empty());
    other.adopt(env.page.id()).await.unwrap();
    let theirs = other.tabs().await.unwrap();
    assert_eq!(theirs.len(), 1, "{theirs:?}");
    assert_eq!(env.browser.close_created().await, 2);
    for _ in 0..40 {
        let left = other.all_tabs().await.unwrap();
        if left.iter().all(|t| t.id != popup) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("the popup is still open");
}
