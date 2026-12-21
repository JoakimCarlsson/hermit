//! Page and browser actions on form, login and scroll fixtures.

mod common;

use common::{Env, ref_in};
use hermit_agent::{Diff, ScrollOptions, SnapshotOptions, WaitOptions};

/// Interactive snapshot options.
fn interactive() -> SnapshotOptions {
    SnapshotOptions {
        interactive: true,
        max_depth: None,
    }
}

/// Reads the value of a DOM property through the page.
async fn js(env: &Env, expr: &str) -> serde_json::Value {
    env.page.eval(expr).await.unwrap()
}

/// Typing goes key by key into a focused ref and fires input events.
#[tokio::test(flavor = "multi_thread")]
async fn type_into_ref() {
    let env = Env::at("form.html").await;
    let snap = env.page.snapshot(interactive()).await.unwrap().text();
    let name = ref_in(&snap, "textbox \"Name\"");
    env.page.type_text(Some(&name), "Ada").await.unwrap();
    assert_eq!(
        js(&env, "document.getElementById('name').value").await,
        "Ada"
    );
    assert_eq!(
        js(&env, "document.getElementById('name').dataset.inputs").await,
        "3"
    );
    env.page.type_text(None, " L").await.unwrap();
    assert_eq!(
        js(&env, "document.getElementById('name').value").await,
        "Ada L"
    );
    env.close().await;
}

/// Fill replaces the content and fires input and change once.
#[tokio::test(flavor = "multi_thread")]
async fn fill_replaces_content() {
    let env = Env::at("form.html").await;
    let snap = env.page.snapshot(interactive()).await.unwrap().text();
    let name = ref_in(&snap, "textbox \"Name\"");
    env.page.fill(&name, "first").await.unwrap();
    env.page.fill(&name, "second").await.unwrap();
    assert_eq!(
        js(&env, "document.getElementById('name').value").await,
        "second"
    );
    assert_eq!(
        js(&env, "document.getElementById('name').dataset.inputs").await,
        "2"
    );
    let bio = ref_in(&snap, "textbox \"Bio\"");
    env.page.fill(&bio, "line1\nline2").await.unwrap();
    assert_eq!(
        js(&env, "document.getElementById('bio').value").await,
        "line1\nline2"
    );
    env.close().await;
}

/// Select picks by value or by label and fires change.
#[tokio::test(flavor = "multi_thread")]
async fn select_by_value_and_label() {
    let env = Env::at("form.html").await;
    let snap = env.page.snapshot(interactive()).await.unwrap().text();
    let color = ref_in(&snap, "combobox \"Color\"");
    env.page.select(&color, "g").await.unwrap();
    assert_eq!(
        js(&env, "document.getElementById('color').value").await,
        "g"
    );
    assert!(env.page.text().await.unwrap().contains("picked:g"));
    env.page.select(&color, "Blue").await.unwrap();
    assert_eq!(
        js(&env, "document.getElementById('color').value").await,
        "b"
    );
    let err = env.page.select(&color, "Purple").await.unwrap_err();
    assert!(err.to_string().contains("Red, Green, Blue"), "{err}");
    env.close().await;
}

/// Clicking a checkbox toggles it and the diff shows the new state.
#[tokio::test(flavor = "multi_thread")]
async fn click_checkbox_reports_state() {
    let env = Env::at("form.html").await;
    let snap = env.page.snapshot(interactive()).await.unwrap().text();
    let agree = ref_in(&snap, "checkbox \"Agree\"");
    let outcome = env.page.click(&agree).await.unwrap();
    assert_eq!(
        js(&env, "document.getElementById('agree').checked").await,
        true
    );
    let Diff::Hunks(h) = outcome.diff else {
        panic!("expected hunks");
    };
    assert!(
        h.contains("+- checkbox \"Agree\"") && h.contains("[checked=true]"),
        "{h}"
    );
    env.close().await;
}

/// Press sends real key events: Enter submits, chords carry modifiers.
#[tokio::test(flavor = "multi_thread")]
async fn press_keys() {
    let env = Env::at("form.html").await;
    let snap = env.page.snapshot(interactive()).await.unwrap().text();
    let name = ref_in(&snap, "textbox \"Name\"");
    env.page.type_text(Some(&name), "Bob").await.unwrap();
    env.page.press("Enter", &[], Some(&name)).await.unwrap();
    assert!(env.page.text().await.unwrap().contains("submitted:Bob"));
    env.page.press("Control+x", &[], None).await.unwrap();
    assert!(env.page.text().await.unwrap().contains("key:Ctrl+x"));
    env.page
        .press("a", &["Control".to_string()], Some(&name))
        .await
        .unwrap();
    env.page.press("Backspace", &[], None).await.unwrap();
    assert_eq!(js(&env, "document.getElementById('name').value").await, "");
    assert!(env.page.press("Bogus", &[], None).await.is_err());
    env.close().await;
}

/// Hover fires mouse-over handlers.
#[tokio::test(flavor = "multi_thread")]
async fn hover_fires_handlers() {
    let env = Env::at("form.html").await;
    let snap = env.page.snapshot(interactive()).await.unwrap().text();
    let target = ref_in(&snap, "button \"Hover target\"");
    env.page.hover(&target).await.unwrap();
    assert!(env.page.text().await.unwrap().contains("hovered"));
    env.close().await;
}

/// Scrolling by direction and into view both move the page; clicks scroll automatically.
#[tokio::test(flavor = "multi_thread")]
async fn scroll_actions() {
    let env = Env::at("scroll.html").await;
    let start = js(&env, "window.scrollY").await.as_f64().unwrap();
    env.page
        .scroll(&ScrollOptions {
            direction: Some("down".into()),
            amount: Some(500.0),
            ..ScrollOptions::default()
        })
        .await
        .unwrap();
    assert_eq!(
        js(&env, "window.scrollY").await.as_f64().unwrap(),
        start + 500.0
    );
    env.page
        .scroll(&ScrollOptions {
            direction: Some("top".into()),
            ..ScrollOptions::default()
        })
        .await
        .unwrap();
    assert_eq!(js(&env, "window.scrollY").await.as_f64().unwrap(), 0.0);
    let snap = env.page.snapshot(interactive()).await.unwrap().text();
    let bottom = ref_in(&snap, "button \"Bottom\"");
    env.page
        .scroll(&ScrollOptions {
            reference: Some(bottom.clone()),
            ..ScrollOptions::default()
        })
        .await
        .unwrap();
    assert!(js(&env, "window.scrollY").await.as_f64().unwrap() > 1000.0);
    env.page
        .scroll(&ScrollOptions {
            direction: Some("top".into()),
            ..ScrollOptions::default()
        })
        .await
        .unwrap();
    env.page.click(&bottom).await.unwrap();
    assert!(env.page.text().await.unwrap().contains("bottom clicked"));
    let bad = env
        .page
        .scroll(&ScrollOptions {
            direction: Some("sideways".into()),
            ..ScrollOptions::default()
        })
        .await;
    assert!(bad.is_err());
    env.close().await;
}

/// `wait_for` handles text, selector, ref and `gone`.
#[tokio::test(flavor = "multi_thread")]
async fn wait_for_conditions() {
    let env = Env::at("form.html").await;
    let snap = env.page.snapshot(interactive()).await.unwrap().text();
    let name = ref_in(&snap, "textbox \"Name\"");
    env.page
        .wait_for(&WaitOptions {
            text: Some("Form".into()),
            ..WaitOptions::default()
        })
        .await
        .unwrap();
    env.page
        .wait_for(&WaitOptions {
            selector: Some("#name".into()),
            ..WaitOptions::default()
        })
        .await
        .unwrap();
    env.page
        .wait_for(&WaitOptions {
            reference: Some(name),
            ..WaitOptions::default()
        })
        .await
        .unwrap();
    env.page
        .wait_for(&WaitOptions {
            text: Some("not on this page".into()),
            gone: true,
            ..WaitOptions::default()
        })
        .await
        .unwrap();
    let none = env.page.wait_for(&WaitOptions::default()).await;
    assert!(matches!(none, Err(hermit_agent::Error::InvalidArgument(_))));
    env.close().await;
}

/// The login fixture: fill both fields, click submit, see the welcome heading.
#[tokio::test(flavor = "multi_thread")]
async fn login_flow() {
    let env = Env::at("login.html").await;
    let snap = env.page.snapshot(interactive()).await.unwrap().text();
    let user = ref_in(&snap, "textbox \"Username\"");
    let pass = ref_in(&snap, "textbox \"Password\"");
    let submit = ref_in(&snap, "button \"Log in\"");
    env.page.fill(&user, "alice").await.unwrap();
    env.page.fill(&pass, "wrong").await.unwrap();
    let denied = env.page.click(&submit).await.unwrap();
    assert!(
        denied.render().contains("Invalid credentials"),
        "{}",
        denied.render()
    );
    env.page.fill(&pass, "secret").await.unwrap();
    let ok = env.page.click(&submit).await.unwrap();
    let text = ok.render();
    assert!(text.contains("heading \"Welcome, alice\""), "{text}");
    assert!(
        text.contains("snapshot:") && !text.contains("heading \"Sign in\""),
        "the new snapshot is shorter than the diff: {text}"
    );
    env.close().await;
}

/// Tabs can be opened, listed, switched and closed.
#[tokio::test(flavor = "multi_thread")]
async fn tabs_lifecycle() {
    let env = Env::at("basic.html").await;
    let (second, outcome) = env.browser.open(&env.url("docs.html")).await.unwrap();
    assert!(matches!(outcome.diff, Diff::Full(_)));
    let tabs = env.browser.tabs().await.unwrap();
    let mine = tabs.iter().find(|t| t.id == second.id()).expect("listed");
    assert!(mine.active);
    assert!(mine.url.ends_with("/docs.html"));
    assert_eq!(mine.title, "Docs");
    assert_eq!(tabs.iter().filter(|t| t.active).count(), 1);
    env.browser.select(env.page.id()).await.unwrap();
    let still = env.browser.active().await.unwrap();
    assert_eq!(still.id(), env.page.id());
    env.browser.close(second.id()).await.unwrap();
    let tabs = env.browser.tabs().await.unwrap();
    assert!(tabs.iter().all(|t| t.id != second.id()));
    assert!(tabs.iter().any(|t| t.id == env.page.id()));
    assert!(env.browser.close("no-such-tab").await.is_err());
    env.close().await;
}

/// The screenshot is a PNG and only produced on request.
#[tokio::test(flavor = "multi_thread")]
async fn screenshot_is_png() {
    let env = Env::at("basic.html").await;
    let png = env.page.screenshot(false).await.unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    env.close().await;
}

/// Navigation errors are reported instead of hanging.
#[tokio::test(flavor = "multi_thread")]
async fn navigation_error_is_reported() {
    let env = Env::at("basic.html").await;
    let err = env.page.navigate("http://127.0.0.1:1/").await.unwrap_err();
    assert!(err.to_string().contains("ERR_"), "{err}");
    env.close().await;
}
