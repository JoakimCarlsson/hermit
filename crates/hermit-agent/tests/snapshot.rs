//! Snapshot rendering against live fixtures.

mod common;

use common::{Env, ref_in};
use hermit_agent::SnapshotOptions;

/// Options for an interactive snapshot.
fn interactive() -> SnapshotOptions {
    SnapshotOptions {
        interactive: true,
        max_depth: None,
    }
}

/// The full snapshot nests lines by two spaces and shows roles, names and refs.
#[tokio::test(flavor = "multi_thread")]
async fn full_snapshot_shape() {
    let env = Env::at("basic.html").await;
    let text = env
        .page
        .snapshot(SnapshotOptions::default())
        .await
        .unwrap()
        .text();
    let lines: Vec<&str> = text.lines().collect();
    assert!(
        lines[0].starts_with("- document \"Basic\" [ref=e"),
        "{text}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("  - heading \"Welcome\" [ref=e") && l.ends_with("[level=1]"))
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("    - link \"Docs\" [ref=e"))
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("      - text \"Some paragraph text.\" [ref=e"))
    );
    assert!(lines.iter().all(|l| l.trim_start().starts_with("- ")));
    env.close().await;
}

/// Interactive mode keeps controls and headings, drops text and layout, and
/// writes same-origin links as paths and cross-origin links in full.
#[tokio::test(flavor = "multi_thread")]
async fn interactive_snapshot_links() {
    let env = Env::at("basic.html").await;
    let text = env.page.snapshot(interactive()).await.unwrap().text();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 4, "{text}");
    assert!(lines[0].starts_with("- heading \"Welcome\" [ref=e"));
    assert!(
        lines[1].starts_with("- link \"Docs\" [ref=e") && lines[1].ends_with("] -> /docs.html")
    );
    assert!(
        lines[2].starts_with("- link \"External\" [ref=e")
            && lines[2].ends_with("] -> https://example.org/ext")
    );
    assert!(lines[3].starts_with("- button \"Go\" [ref=e"));
    assert!(!text.contains("paragraph") && !text.contains("text \""));
    env.close().await;
}

/// The depth limit cuts deeper lines.
#[tokio::test(flavor = "multi_thread")]
async fn depth_limit() {
    let env = Env::at("basic.html").await;
    let only_root = env
        .page
        .snapshot(SnapshotOptions {
            interactive: false,
            max_depth: Some(0),
        })
        .await
        .unwrap()
        .text();
    assert_eq!(only_root.lines().count(), 1);
    let two = env
        .page
        .snapshot(SnapshotOptions {
            interactive: false,
            max_depth: Some(1),
        })
        .await
        .unwrap()
        .text();
    assert!(two.lines().count() > 1);
    assert!(two.lines().all(|l| !l.starts_with("    ")), "{two}");
    env.close().await;
}

/// Form controls render their state (value, checked, options).
#[tokio::test(flavor = "multi_thread")]
async fn form_state() {
    let env = Env::at("form.html").await;
    let text = env.page.snapshot(interactive()).await.unwrap().text();
    assert!(text.contains("- textbox \"Name\""));
    assert!(text.contains("- checkbox \"Agree\" [ref=") && text.contains("[checked=false]"));
    assert!(text.contains("- combobox \"Color\"") && text.contains("[value=\"Red\"]"));
    assert!(text.contains("  - option \"Green\""));
    env.close().await;
}

/// Child frames are merged into the tree and their controls are actionable.
#[tokio::test(flavor = "multi_thread")]
async fn iframe_content_and_click() {
    let env = Env::at("frames.html").await;
    let full = env
        .page
        .snapshot(SnapshotOptions::default())
        .await
        .unwrap()
        .text();
    assert!(full.contains("- iframe \"inner frame\""));
    assert!(full.contains("    - document \"Inner\""));
    let inner = ref_in(&full, "button \"Inner button\"");
    env.page.click(&inner).await.unwrap();
    let after = env
        .page
        .snapshot(SnapshotOptions::default())
        .await
        .unwrap()
        .text();
    assert!(after.contains("text \"inner clicked\""), "{after}");
    env.close().await;
}

/// `find` returns refs without a prior snapshot and the ref matches later snapshots.
#[tokio::test(flavor = "multi_thread")]
async fn find_without_snapshot() {
    let env = Env::at("basic.html").await;
    let r = env
        .page
        .find(Some("button"), Some("go"), false, 0)
        .await
        .unwrap();
    let text = env.page.snapshot(interactive()).await.unwrap().text();
    assert_eq!(r, ref_in(&text, "button \"Go\""));
    assert!(
        env.page
            .find(Some("button"), Some("nope"), true, 0)
            .await
            .is_err()
    );
    env.close().await;
}

/// Layout tables, separator text and unnamed wrappers never reach the output.
#[tokio::test(flavor = "multi_thread")]
async fn layout_table_is_flattened() {
    let env = Env::at("layout.html").await;
    let inter = env.page.snapshot(interactive()).await.unwrap().text();
    assert_eq!(inter.lines().count(), 4, "{inter}");
    for line in inter.lines() {
        assert!(
            line.starts_with("- link") || line.starts_with("- button"),
            "{inter}"
        );
    }
    assert!(
        !inter.contains("layout") && !inter.contains("\"|\""),
        "{inter}"
    );
    let full = env
        .page
        .snapshot(SnapshotOptions::default())
        .await
        .unwrap()
        .text();
    assert!(!full.contains("layouttable"), "{full}");
    assert!(!full.contains("generic"), "{full}");
    env.close().await;
}
