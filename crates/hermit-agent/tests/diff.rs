//! Diffs returned after actions.

mod common;

use common::{Env, ref_in};
use hermit_agent::{Diff, SnapshotOptions};

/// Full snapshot options.
fn full() -> SnapshotOptions {
    SnapshotOptions::default()
}

/// Adding elements yields only the changed lines plus three lines of context.
#[tokio::test(flavor = "multi_thread")]
async fn click_that_adds_elements_shows_three_lines_of_context() {
    let env = Env::at("diff.html").await;
    let snap = env.page.snapshot(full()).await.unwrap().text();
    let add = ref_in(&snap, "button \"Add\"");
    let outcome = env.page.click(&add).await.unwrap();
    let Diff::Hunks(h) = &outcome.diff else {
        panic!("expected hunks, got {:?}", outcome.diff);
    };
    let body: Vec<&str> = h.lines().filter(|l| !l.starts_with("@@")).collect();
    let first_plus = body.iter().position(|l| l.starts_with('+')).unwrap();
    let last_plus = body.iter().rposition(|l| l.starts_with('+')).unwrap();
    assert_eq!(first_plus, 3, "{h}");
    assert_eq!(body.len() - 1 - last_plus, 3, "{h}");
    assert!(body.iter().all(|l| !l.starts_with('-')), "{h}");
    assert!(h.contains("+      - text \"Item new\""), "{h}");
    assert!(!h.contains("Item 1\""), "far lines must not appear: {h}");
    let rendered = outcome.render();
    assert!(rendered.contains("diff:\n@@"), "{rendered}");
    env.close().await;
}

/// A navigation changes the URL, so the full snapshot comes back.
#[tokio::test(flavor = "multi_thread")]
async fn url_change_returns_full_snapshot() {
    let env = Env::at("basic.html").await;
    let snap = env
        .page
        .snapshot(SnapshotOptions {
            interactive: true,
            max_depth: None,
        })
        .await
        .unwrap()
        .text();
    let docs = ref_in(&snap, "link \"Docs\"");
    let outcome = env.page.click(&docs).await.unwrap();
    assert!(outcome.url_changed);
    let Diff::Full(s) = &outcome.diff else {
        panic!("expected full snapshot, got {:?}", outcome.diff);
    };
    assert!(s.contains("heading \"Documentation\""), "{s}");
    assert!(outcome.url.ends_with("/docs.html"));
    assert!(outcome.render().contains("url: "));
    env.close().await;
}

/// A clock ticking every 50 ms is not a layout change.
#[tokio::test(flavor = "multi_thread")]
async fn ticking_clock_reports_no_change() {
    let env = Env::at("clock.html").await;
    let snap = env.page.snapshot(full()).await.unwrap().text();
    let noop = ref_in(&snap, "button \"Noop\"");
    for _ in 0..3 {
        let outcome = env.page.hover(&noop).await.unwrap();
        assert_eq!(outcome.diff, Diff::Unchanged, "{}", outcome.render());
        assert!(outcome.render().ends_with("no change"));
    }
    let a = env.page.snapshot(full()).await.unwrap().text();
    assert!(a.contains("text \"tick "), "the clock is really ticking");
    env.close().await;
}

/// The value change of the control an action targeted is reported.
#[tokio::test(flavor = "multi_thread")]
async fn targeted_value_change_is_reported() {
    let env = Env::at("form.html").await;
    let snap = env.page.snapshot(full()).await.unwrap().text();
    let name = ref_in(&snap, "textbox \"Name\"");
    let outcome = env.page.fill(&name, "Ada").await.unwrap();
    let Diff::Hunks(h) = &outcome.diff else {
        panic!("expected hunks, got {:?}", outcome.diff);
    };
    assert!(
        h.contains("+    - textbox \"Name\"") && h.contains("[value=\"Ada\"]"),
        "{h}"
    );
    assert!(h.contains("-    - textbox \"Name\""), "{h}");
    env.close().await;
}

/// Without an earlier snapshot an action returns the full snapshot.
#[tokio::test(flavor = "multi_thread")]
async fn first_action_without_baseline_is_full() {
    let env = Env::new().await;
    let outcome = env.page.navigate(&env.url("basic.html")).await.unwrap();
    assert!(matches!(outcome.diff, Diff::Full(_)));
    env.close().await;
}
