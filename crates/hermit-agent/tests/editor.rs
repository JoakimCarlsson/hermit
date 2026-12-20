//! Rich editors, newline safety, empty-box hover, DOM-backed find and sleep.

mod common;

use common::Env;
use hermit_agent::{RunOptions, run};

/// Evaluates an expression in the page.
async fn js(env: &Env, expr: &str) -> serde_json::Value {
    env.page.eval(expr).await.unwrap()
}

/// Runs a script on the editor fixture and returns its outcome.
async fn script(env: &Env, body: &str) -> hermit_agent::RunOutcome {
    run(&env.browser, body, RunOptions::default())
        .await
        .unwrap()
}

/// Fill writes into a contenteditable with real input, keeps lines as line
/// breaks, never submits, and replaces earlier content.
#[tokio::test(flavor = "multi_thread")]
async fn fill_contenteditable() {
    let env = Env::at("editor.html").await;
    let editor = env
        .page
        .find(Some("textbox"), Some("Message"), false, 0)
        .await
        .unwrap();
    env.page.fill(&editor, "old").await.unwrap();
    env.page.fill(&editor, "one\ntwo\nthree").await.unwrap();
    assert_eq!(
        js(&env, "document.getElementById('editor').innerText").await,
        "one\ntwo\nthree"
    );
    assert_eq!(
        js(&env, "document.getElementById('sent').children.length").await,
        0
    );
    env.close().await;
}

/// Fill reports an error when the content did not take.
#[tokio::test(flavor = "multi_thread")]
async fn fill_verifies() {
    let env = Env::at("editor.html").await;
    js(
        &env,
        "document.getElementById('line').addEventListener('input', e => { e.target.value = 'x'; })",
    )
    .await;
    let line = env
        .page
        .find(Some("textbox"), Some("Single"), false, 0)
        .await
        .unwrap();
    let err = env.page.fill(&line, "abc").await.unwrap_err();
    assert!(err.to_string().contains("did not take"), "{err}");
    env.close().await;
}

/// Newlines typed into an editor or textarea are line breaks, in a
/// single-line input they are skipped; none submits.
#[tokio::test(flavor = "multi_thread")]
async fn type_newlines_never_submit() {
    let env = Env::at("editor.html").await;
    let editor = env
        .page
        .find(Some("textbox"), Some("Message"), false, 0)
        .await
        .unwrap();
    env.page.type_text(Some(&editor), "a\nb\nc").await.unwrap();
    assert_eq!(
        js(&env, "document.getElementById('sent').children.length").await,
        0
    );
    assert_eq!(
        js(&env, "document.getElementById('editor').innerText").await,
        "a\nb\nc"
    );
    let area = env
        .page
        .find(Some("textbox"), Some("Notes"), false, 0)
        .await
        .unwrap();
    env.page.type_text(Some(&area), "x\ny").await.unwrap();
    assert_eq!(
        js(&env, "document.getElementById('area').value").await,
        "x\ny"
    );
    let line = env
        .page
        .find(Some("textbox"), Some("Single"), false, 0)
        .await
        .unwrap();
    env.page.type_text(Some(&line), "p\nq").await.unwrap();
    assert_eq!(
        js(&env, "document.getElementById('line').value").await,
        "pq"
    );
    assert_ne!(js(&env, "document.title").await, "submitted");
    env.page.press("Enter", &[], Some(&editor)).await.unwrap();
    assert_eq!(
        js(&env, "document.getElementById('sent').children.length").await,
        1
    );
    env.close().await;
}

/// Hover and click on an element with no box use a descendant's box.
#[tokio::test(flavor = "multi_thread")]
async fn hover_empty_box_falls_back() {
    let env = Env::at("editor.html").await;
    let zero = env
        .page
        .find(Some("button"), Some("Zero box"), false, 0)
        .await
        .unwrap();
    env.page.hover(&zero).await.unwrap();
    assert_eq!(js(&env, "document.title").await, "hovered zero");
    env.page.click(&zero).await.unwrap();
    assert_eq!(js(&env, "document.title").await, "clicked zero");
    env.close().await;
}

/// Find matches a hidden role=button by a name prefix, case-insensitively,
/// although the accessibility tree omits it; `exact` still requires equality.
#[tokio::test(flavor = "multi_thread")]
async fn find_hidden_button_by_substring() {
    let env = Env::at("editor.html").await;
    let found = env
        .page
        .find(
            Some("button"),
            Some("more actions for your message: ERKÄNDE"),
            false,
            0,
        )
        .await;
    assert!(found.is_ok(), "{found:?}");
    let exact = env
        .page
        .find(Some("button"), Some("More actions"), true, 0)
        .await;
    assert!(exact.is_err());
    env.close().await;
}

/// `sleep`, `page.wait` and `setTimeout` exist in the sandbox.
#[tokio::test(flavor = "multi_thread")]
async fn sandbox_sleep_and_timeout() {
    let env = Env::at("editor.html").await;
    let out = script(
        &env,
        "const t = Date.now(); await sleep(120); await page.wait(10); \
         const v = await new Promise(r => setTimeout(r, 30, 'ok')); \
         const id = setTimeout(() => log('never'), 10); clearTimeout(id); await sleep(30); \
         return { v, waited: Date.now() - t >= 120 };",
    )
    .await;
    assert_eq!(out.error, None);
    assert_eq!(out.value.unwrap()["v"], "ok");
    assert!(out.logs.is_empty());
    env.close().await;
}

/// A long typed string, queued without waiting between keys, arrives
/// complete and in order.
#[tokio::test(flavor = "multi_thread")]
async fn type_pipelined_keeps_order() {
    let env = Env::at("editor.html").await;
    let line = env
        .page
        .find(Some("textbox"), Some("Single"), false, 0)
        .await
        .unwrap();
    let text = "The quick brown fox jumps over the lazy dog 0123456789 ÄÖ!";
    env.page.type_text(Some(&line), text).await.unwrap();
    assert_eq!(
        js(&env, "document.getElementById('line').value").await,
        text
    );
    env.close().await;
}

/// Builds wait options for [`wait_for_in_page`].
fn wait_opts(
    text: Option<&str>,
    selector: Option<&str>,
    gone: bool,
    ms: u64,
) -> hermit_agent::WaitOptions {
    hermit_agent::WaitOptions {
        text: text.map(str::to_string),
        selector: selector.map(str::to_string),
        gone,
        timeout_ms: Some(ms),
        ..Default::default()
    }
}

/// `wait_for` resolves in the page on a DOM change, for text and selector,
/// including `gone`, and times out with the usual error.
#[tokio::test(flavor = "multi_thread")]
async fn wait_for_in_page() {
    let env = Env::at("editor.html").await;
    js(
        &env,
        "setTimeout(() => { const d = document.createElement('div'); d.id = 'late'; d.textContent = 'arrived'; document.body.appendChild(d); }, 150); setTimeout(() => document.getElementById('late').remove(), 400); 0",
    )
    .await;
    let found = env
        .page
        .wait_for(&wait_opts(Some("arrived"), None, false, 3000))
        .await;
    assert!(found.is_ok(), "{found:?}");
    let gone = env
        .page
        .wait_for(&wait_opts(None, Some("#late"), true, 3000))
        .await;
    assert!(gone.is_ok(), "{gone:?}");
    let missing = env
        .page
        .wait_for(&wait_opts(None, Some("#never"), false, 300))
        .await;
    assert!(missing.unwrap_err().to_string().contains("not found"));
    env.close().await;
}
