//! Snapshot quality: refs only for actionable nodes and headings, clickable
//! elements without a role, and compact link targets.

mod common;

use common::{Env, ref_in, unfenced};
use hermit_agent::{SnapshotOptions, ToolOptions, ToolSet};
use serde_json::json;

/// Options for an interactive snapshot.
fn interactive() -> SnapshotOptions {
    SnapshotOptions {
        interactive: true,
        max_depth: None,
    }
}

/// Reads the text of the element matching `selector`.
async fn text_of(tools: &ToolSet, selector: &str) -> String {
    let r = tools
        .call("read", json!({"selector": selector}))
        .await
        .unwrap();
    unfenced(&r.text).lines().next().unwrap().to_string()
}

/// Interactive snapshots list clickable elements that have no role, by their
/// text, and skip plain text, hidden elements, unlabeled icons, and regions
/// that contain a real control.
#[tokio::test(flavor = "multi_thread")]
async fn clickable_elements_are_listed() {
    let env = Env::at("clickable.html").await;
    let text = env.page.snapshot(interactive()).await.unwrap().text();
    let lines: Vec<&str> = text.lines().collect();
    let expect = [
        "- heading \"Clickable\" [ref=e1] [level=1]",
        "- clickable \"Buy now $5\" [ref=e2]",
        "- clickable \"Toggle menu\" [ref=e3]",
        "- clickable \"Run inline\" [ref=e4]",
        "- clickable \"List item action\" [ref=e5]",
        "- link \"a real link\" [ref=e6] -> /basic.html",
        "- button \"Native button\" [ref=e7]",
    ];
    assert_eq!(lines, expect, "{text}");
    for hidden in ["Plain text", "Hidden action", "Card with"] {
        assert!(!text.contains(hidden), "{text}");
    }
    let full = env
        .page
        .snapshot(SnapshotOptions::default())
        .await
        .unwrap()
        .text();
    assert!(
        full.contains("- clickable \"Toggle menu\" [ref=e3]"),
        "{full}"
    );
    assert!(
        full.contains("- text \"Plain text that does nothing\""),
        "{full}"
    );
    env.close().await;
}

/// A clickable ref can be clicked, found by role and recovered after the
/// page replaced the element.
#[tokio::test(flavor = "multi_thread")]
async fn clickable_refs_act_and_recover() {
    let env = Env::at("clickable.html").await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    let snap = tools.call("snapshot", json!({})).await.unwrap();
    for (name, want) in [
        ("Buy now", "card clicked"),
        ("Toggle menu", "toggle clicked"),
        ("Run inline", "inline clicked"),
        ("List item action", "item clicked"),
    ] {
        let r = ref_in(&snap.text, &format!("clickable \"{name}"));
        let done = tools
            .call("click", json!({"ref": r, "diff": "none"}))
            .await
            .unwrap();
        assert!(done.text.contains("ok: clicked"), "{}", done.text);
        assert_eq!(text_of(&tools, "#out").await, want);
    }
    let found = env
        .page
        .find(Some("clickable"), Some("toggle"), false, 0)
        .await
        .unwrap();
    assert_eq!(found, ref_in(&snap.text, "clickable \"Toggle menu\""));
    env.page
        .eval("const old = document.getElementById('toggle'); const n = old.cloneNode(true); n.addEventListener('click', () => { document.getElementById('out').textContent = 'toggle clicked again'; }); old.replaceWith(n);")
        .await
        .unwrap();
    let again = tools
        .call("click", json!({"ref": found, "diff": "none"}))
        .await
        .unwrap();
    assert!(again.text.contains("ok: clicked"), "{}", again.text);
    assert_eq!(text_of(&tools, "#out").await, "toggle clicked again");
    env.close().await;
}

/// Refs are minted for actionable nodes and headings only: after an
/// interactive snapshot of a page with a live region the numbering is dense
/// and the live region has none.
#[tokio::test(flavor = "multi_thread")]
async fn refs_only_for_actionable_nodes() {
    let env = Env::at("login.html").await;
    let text = env.page.snapshot(interactive()).await.unwrap().text();
    let numbers: Vec<u32> = text
        .lines()
        .filter_map(|l| l.split("[ref=e").nth(1))
        .filter_map(|r| r.split(']').next()?.parse().ok())
        .collect();
    let expected: Vec<u32> = (1..=numbers.len() as u32).collect();
    assert_eq!(numbers, expected, "{text}");
    assert_eq!(numbers.len(), 4, "{text}");
    env.page
        .eval("document.getElementById('error').textContent = 'Boom'")
        .await
        .unwrap();
    env.page
        .settle(hermit_agent::settle::SettleKind::Action)
        .await;
    let after = env.page.snapshot(interactive()).await.unwrap().text();
    assert!(after.ends_with("- alert \"Boom\""), "{after}");
    assert!(!after.contains("alert \"Boom\" [ref"), "{after}");
    let submit = ref_in(&after, "button \"Log in\"");
    assert_eq!(submit, ref_in(&text, "button \"Log in\""));
    env.close().await;
}

/// Link targets that add nothing are dropped, duplicates collapsed, long
/// ones cut.
#[tokio::test(flavor = "multi_thread")]
async fn link_lines_are_compact() {
    let env = Env::at("links.html").await;
    let text = env.page.snapshot(interactive()).await.unwrap().text();
    let expect = [
        "- heading \"Links\" [ref=e1] [level=1]",
        "- link \"Top of page\" [ref=e2]",
        "- link \"Script action\" [ref=e3]",
        "- link \"memory safety\" [ref=e4]",
        "- link \"Concurrency\" [ref=e5]",
        "- link \"Search\" [ref=e6] -> /wiki/Special:Search",
        "- link \"History section\" [ref=e7]",
        "- link \"See the notes\" [ref=e8]",
        "- link \"1 hour ago\" [ref=e9] -> /item?id=1",
        "- link \"112 comments\" [ref=e10]",
        "- link [ref=e11] -> /vote?id=1&how=up",
        "- link [ref=e12] -> /vote?id=2&how=up",
        "- link \"modify\" [ref=e13] -> /w/index.php?title=Links&action=edit&section=1&veaction=edit&uselang=en&preload=\u{2026}",
        "- link \"example.org\" [ref=e14] -> https://example.org/some/long/path",
        "- heading \"History section\" [ref=e15] [level=2]",
    ];
    assert_eq!(text.lines().collect::<Vec<_>>(), expect, "{text}");
    for line in text.lines() {
        if let Some((_, target)) = line.split_once(" -> ") {
            assert!(target.chars().count() <= 81, "{line}");
        }
    }
    let full = env
        .page
        .snapshot(SnapshotOptions::default())
        .await
        .unwrap()
        .text();
    assert!(!full.contains(" -> "), "{full}");
    env.close().await;
}
