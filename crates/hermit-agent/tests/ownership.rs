//! Tab ownership: sessions on one browser see and touch only their own tabs.

mod common;

use common::Env;
use hermit_agent::Error;

/// Two sessions never list each other's tabs, and `all` shows the rest.
#[tokio::test(flavor = "multi_thread")]
async fn sessions_do_not_see_each_other() {
    let env = Env::at("basic.html").await;
    let other = env.other_session().await;
    assert!(other.tabs().await.unwrap().is_empty());
    let (theirs, _) = other.open("about:blank").await.unwrap();
    let mine: Vec<String> = env
        .browser
        .tabs()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert!(mine.contains(&env.page.id().to_string()));
    assert!(!mine.contains(&theirs.id().to_string()));
    let seen = other.tabs().await.unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].id, theirs.id());
    let all = other.all_tabs().await.unwrap();
    let foreign = all.iter().find(|t| t.id == env.page.id()).expect("listed");
    assert!(!foreign.owned);
    other.close_created().await;
    env.close().await;
}

/// A session cannot act on, select or close a tab it does not own.
#[tokio::test(flavor = "multi_thread")]
async fn foreign_tabs_are_refused() {
    let env = Env::at("basic.html").await;
    let other = env.other_session().await;
    let id = env.page.id().to_string();
    for result in [
        other.page(Some(&id)).await.map(|_| ()),
        other.select(&id).await.map(|_| ()),
        other.close(&id).await,
    ] {
        match result {
            Err(Error::InvalidArgument(message)) => assert!(message.contains("tab_adopt")),
            unexpected => panic!("{unexpected:?}"),
        }
    }
    assert!(env.browser.tabs().await.unwrap().iter().any(|t| t.id == id));
    env.close().await;
}

/// An adopted tab is usable, and survives the end of the adopting session.
#[tokio::test(flavor = "multi_thread")]
async fn adopted_tabs_survive_cleanup() {
    let env = Env::at("basic.html").await;
    let other = env.other_session().await;
    let id = env.page.id().to_string();
    let page = other.adopt(&id).await.unwrap();
    assert_eq!(page.id(), id);
    assert!(other.tabs().await.unwrap().iter().any(|t| t.id == id));
    assert_eq!(other.close_created().await, 0);
    assert!(env.browser.tabs().await.unwrap().iter().any(|t| t.id == id));
    env.close().await;
}

/// Ending a session closes the tabs it opened and no others.
#[tokio::test(flavor = "multi_thread")]
async fn cleanup_closes_only_own_tabs() {
    let env = Env::at("basic.html").await;
    let other = env.other_session().await;
    let (first, _) = other.open("about:blank").await.unwrap();
    let (second, _) = other.open("about:blank").await.unwrap();
    assert_eq!(other.close_created().await, 2);
    let mut left = Vec::new();
    for _ in 0..40 {
        left = env
            .browser
            .all_tabs()
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        if !left.contains(&first.id().to_string()) && !left.contains(&second.id().to_string()) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(left.contains(&env.page.id().to_string()), "{left:?}");
    assert!(!left.contains(&first.id().to_string()), "{left:?}");
    assert!(!left.contains(&second.id().to_string()), "{left:?}");
    env.close().await;
}
