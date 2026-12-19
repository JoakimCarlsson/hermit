//! Ref stability, reset on navigation and stale-ref recovery.

mod common;

use common::{Env, ref_in};
use hermit_agent::{Error, SnapshotOptions};

/// Full snapshot options.
fn full() -> SnapshotOptions {
    SnapshotOptions::default()
}

/// The same node keeps its ref across snapshots, also after unrelated DOM changes.
#[tokio::test(flavor = "multi_thread")]
async fn refs_stable_across_snapshots_and_mutation() {
    let env = Env::at("dynamic.html").await;
    let first = env.page.snapshot(full()).await.unwrap().text();
    let again = env.page.snapshot(full()).await.unwrap().text();
    assert_eq!(first, again);
    let mutate = ref_in(&first, "button \"Mutate\"");
    let rerender = ref_in(&first, "button \"Rerender\"");
    env.page.click(&mutate).await.unwrap();
    let after = env.page.snapshot(full()).await.unwrap().text();
    assert!(after.contains("text \"extra\""));
    assert_eq!(ref_in(&after, "button \"Mutate\""), mutate);
    assert_eq!(ref_in(&after, "button \"Rerender\""), rerender);
    for line in first.lines().filter(|l| l.contains("button \"Delete\"")) {
        assert!(after.contains(line), "{line} vanished from\n{after}");
    }
    env.close().await;
}

/// Refs restart at e1 after the main frame navigates.
#[tokio::test(flavor = "multi_thread")]
async fn refs_reset_on_navigation() {
    let env = Env::at("basic.html").await;
    let before = env.page.snapshot(full()).await.unwrap().text();
    assert!(before.lines().count() > 10);
    env.page.navigate(&env.url("docs.html")).await.unwrap();
    let after = env.page.snapshot(full()).await.unwrap().text();
    assert!(after.starts_with("- document \"Docs\" [ref=e1]"), "{after}");
    let err = env.page.click("e999").await.unwrap_err();
    assert!(matches!(err, Error::BadRef(_)), "{err}");
    env.close().await;
}

/// A ref whose node was replaced is recovered by role, name and position.
#[tokio::test(flavor = "multi_thread")]
async fn stale_ref_recovered_by_role_name_position() {
    let env = Env::at("dynamic.html").await;
    let third = env
        .page
        .find(Some("button"), Some("Delete"), true, 2)
        .await
        .unwrap();
    let rerender = env
        .page
        .find(Some("button"), Some("Rerender"), true, 0)
        .await
        .unwrap();
    env.page.click(&rerender).await.unwrap();
    let outcome = env.page.click(&third).await.unwrap();
    assert!(outcome.message.contains(&third), "ref number is kept");
    assert!(env.page.text().await.unwrap().contains("deleted:three"));
    env.close().await;
}

/// A ref to a node with no equivalent left is reported as stale.
#[tokio::test(flavor = "multi_thread")]
async fn stale_ref_without_equivalent_fails() {
    let env = Env::at("diff.html").await;
    let r = env
        .page
        .find(Some("listitem"), None, false, 9)
        .await
        .unwrap();
    env.page
        .eval("document.querySelectorAll('#list li').forEach((l) => l.remove())")
        .await
        .unwrap();
    let err = env.page.click(&r).await.unwrap_err();
    assert!(matches!(err, Error::StaleRef(_)), "{err}");
    env.close().await;
}
