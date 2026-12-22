//! Settle timing and dialog handling.

mod common;

use std::time::{Duration, Instant};

use common::{Env, ref_in};
use hermit_agent::{DialogPolicy, SnapshotOptions, WaitOptions};

/// Full snapshot options.
fn full() -> SnapshotOptions {
    SnapshotOptions::default()
}

/// A quiet page settles after about 100 ms.
#[tokio::test(flavor = "multi_thread")]
async fn quiet_page_settles_in_about_100ms() {
    let env = Env::at("basic.html").await;
    let snap = env.page.snapshot(full()).await.unwrap().text();
    let go = ref_in(&snap, "button \"Go\"");
    let started = Instant::now();
    let outcome = env.page.click(&go).await.unwrap();
    assert!(!outcome.settle_capped);
    assert!(
        (95..=500).contains(&outcome.settle_ms),
        "settle took {} ms",
        outcome.settle_ms
    );
    assert!(started.elapsed() < Duration::from_millis(1200));
    env.close().await;
}

/// Runs `act` ten times and returns the shortest settle time it reported.
///
/// A settle time is wall-clock time, so a busy machine can only lengthen it;
/// the shortest one shows which quiet rule the page was held to.
async fn fastest_settle(act: impl AsyncFn() -> u64) -> u64 {
    let mut fastest = u64::MAX;
    for _ in 0..10 {
        fastest = fastest.min(act().await);
    }
    fastest
}

/// A hover or scroll that changes nothing settles in about 30 ms, while a
/// click on the same page still waits the full quiet time.
#[tokio::test(flavor = "multi_thread")]
async fn pointer_and_scroll_settle_fast_when_nothing_mutates() {
    let env = Env::at("basic.html").await;
    let snap = env.page.snapshot(full()).await.unwrap().text();
    let go = ref_in(&snap, "button \"Go\"");
    let hover = fastest_settle(async || env.page.hover(&go).await.unwrap().settle_ms).await;
    assert!((25..=95).contains(&hover), "{hover}");
    let options = hermit_agent::ScrollOptions::default();
    let scroll = fastest_settle(async || env.page.scroll(&options).await.unwrap().settle_ms).await;
    assert!((25..=95).contains(&scroll), "{scroll}");
    let click = env.page.click(&go).await.unwrap();
    assert!(click.settle_ms >= 95, "{}", click.settle_ms);
    env.close().await;
}

/// A hover that mutates the page shortly afterwards falls back to the
/// regular quiet rule, so the response shows the change.
#[tokio::test(flavor = "multi_thread")]
async fn hover_that_mutates_is_waited_for() {
    let env = Env::at("hoverlate.html").await;
    let snap = env
        .page
        .snapshot(SnapshotOptions {
            interactive: true,
            max_depth: None,
        })
        .await
        .unwrap()
        .text();
    let target = ref_in(&snap, "button \"Hover me\"");
    let outcome = env.page.hover(&target).await.unwrap();
    let text = outcome.render();
    assert!(text.contains("Tooltip action"), "{text}");
    assert!(text.contains("Second action"), "{text}");
    env.close().await;
}

/// A page mutating every 10 ms is cut at the 600 ms action cap.
#[tokio::test(flavor = "multi_thread")]
async fn constantly_mutating_page_hits_action_cap() {
    let env = Env::at("mutating.html").await;
    let snap = env.page.snapshot(full()).await.unwrap().text();
    let noop = ref_in(&snap, "button \"Noop\"");
    let outcome = env.page.hover(&noop).await.unwrap();
    assert!(outcome.settle_capped, "{outcome:?}");
    assert!(
        (550..=1100).contains(&outcome.settle_ms),
        "settle took {} ms",
        outcome.settle_ms
    );
    env.close().await;
}

/// Navigating to a constantly mutating page is cut at the 1.5 s navigation cap.
#[tokio::test(flavor = "multi_thread")]
async fn constantly_mutating_page_hits_navigation_cap() {
    let env = Env::new().await;
    let started = Instant::now();
    let outcome = env.page.navigate(&env.url("mutating.html")).await.unwrap();
    assert!(outcome.settle_capped, "{outcome:?}");
    assert!(
        (1400..=2300).contains(&outcome.settle_ms),
        "settle took {} ms",
        outcome.settle_ms
    );
    assert!(started.elapsed() < Duration::from_secs(5));
    env.close().await;
}

/// An `alert()` fired by a click never blocks and is reported.
#[tokio::test(flavor = "multi_thread")]
async fn alert_does_not_block() {
    let env = Env::at("alert.html").await;
    let snap = env.page.snapshot(full()).await.unwrap().text();
    let button = ref_in(&snap, "button \"Alert\"");
    let started = Instant::now();
    let outcome = env.page.click(&button).await.unwrap();
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(outcome.dialogs.len(), 1);
    assert_eq!(outcome.dialogs[0].kind, "alert");
    assert_eq!(outcome.dialogs[0].message, "hello there");
    assert!(outcome.dialogs[0].accepted);
    assert!(
        outcome
            .render()
            .contains("dialog: alert \"hello there\" -> accepted")
    );
    let again = env.page.click(&button).await.unwrap();
    assert_eq!(again.dialogs.len(), 1, "dialogs are reported once");
    env.close().await;
}

/// By default `confirm()` is dismissed; with `AcceptAll` it is accepted.
#[tokio::test(flavor = "multi_thread")]
async fn confirm_follows_policy() {
    let env = Env::at("alert.html").await;
    let snap = env.page.snapshot(full()).await.unwrap().text();
    let button = ref_in(&snap, "button \"Confirm\"");
    let outcome = env.page.click(&button).await.unwrap();
    assert_eq!(outcome.dialogs[0].kind, "confirm");
    assert!(!outcome.dialogs[0].accepted);
    assert!(env.page.text().await.unwrap().contains("confirmed:false"));
    env.page.set_dialog_policy(DialogPolicy::AcceptAll);
    let outcome = env.page.click(&button).await.unwrap();
    assert!(outcome.dialogs[0].accepted);
    assert!(env.page.text().await.unwrap().contains("confirmed:true"));
    env.close().await;
}

/// `wait_for` sees content that arrives after the settle cap.
#[tokio::test(flavor = "multi_thread")]
async fn wait_for_content_arriving_later() {
    let env = Env::at("later.html").await;
    let snap = env.page.snapshot(full()).await.unwrap().text();
    let show = ref_in(&snap, "button \"Show later\"");
    env.page.click(&show).await.unwrap();
    let waited = env
        .page
        .wait_for(&WaitOptions {
            text: Some("arrived late".into()),
            timeout_ms: Some(3000),
            ..WaitOptions::default()
        })
        .await
        .unwrap();
    assert!(waited.render().contains("arrived late"));
    let timeout = env
        .page
        .wait_for(&WaitOptions {
            selector: Some("#never".into()),
            timeout_ms: Some(300),
            ..WaitOptions::default()
        })
        .await;
    assert!(matches!(timeout, Err(hermit_agent::Error::Timeout(_))));
    env.close().await;
}

/// Quick actions defer their settle wait; reads and the flush pay it once.
#[tokio::test(flavor = "multi_thread")]
async fn quick_actions_defer_settle() {
    let env = Env::at("basic.html").await;
    let go = env
        .page
        .find(Some("button"), Some("Go"), true, 0)
        .await
        .unwrap();
    let quick = env.page.quick();
    let first = quick.hover(&go).await.unwrap();
    quick.hover(&go).await.unwrap();
    assert_eq!(first.settle_ms, 0);
    assert_eq!(first.diff, hermit_agent::Diff::Unchanged);
    assert!(env.page.settle_pending());
    env.page.flush_settle().await;
    assert!(!env.page.settle_pending());
    let full = env.page.click(&go).await.unwrap();
    assert!(!env.page.settle_pending());
    assert!(full.settle_ms >= 95);
    env.close().await;
}

/// A `wait_for` whose condition already holds does not settle.
#[tokio::test(flavor = "multi_thread")]
async fn immediate_wait_for_skips_settle() {
    let env = Env::at("basic.html").await;
    let out = env
        .page
        .wait_for(&WaitOptions {
            text: Some("Welcome".into()),
            ..WaitOptions::default()
        })
        .await
        .unwrap();
    assert_eq!(out.settle_ms, 0);
    env.close().await;
}
