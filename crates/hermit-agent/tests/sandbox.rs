//! The `run` sandbox: scripts, budgets, memory limit and large results.

mod common;

use std::time::{Duration, Instant};

use common::Env;
use hermit_agent::{RunOptions, ToolOptions, ToolSet, run};

/// Options with a short budget.
fn budget(ms: u64) -> RunOptions {
    RunOptions {
        budget: Duration::from_millis(ms),
        ..RunOptions::default()
    }
}

/// A whole login in one script call returns only what the script returns,
/// plus one final diff of the active page.
#[tokio::test(flavor = "multi_thread")]
async fn login_script_in_one_call() {
    let env = Env::new().await;
    let script = format!(
        r#"
        await page.navigate("{}");
        const user = await page.find({{ role: "textbox", name: "Username" }});
        const pass = await page.find({{ role: "textbox", name: "Password" }});
        await page.fill(user, "alice");
        await page.fill(pass, "secret");
        const submit = await page.find({{ role: "button", name: "Log in" }});
        const r = await page.click(submit);
        const heading = await page.find({{ role: "heading", name: "Welcome" }});
        log("clicked", r.message.startsWith("clicked"));
        return {{ url: await page.url(), heading, text: (await page.text()).trim() }};
        "#,
        env.url("login.html")
    );
    let out = run(&env.browser, &script, RunOptions::default())
        .await
        .unwrap();
    assert_eq!(out.error, None, "{:?}", out);
    let value = out.value.clone().unwrap();
    assert!(value["url"].as_str().unwrap().ends_with("/login.html"));
    assert_eq!(value["text"], "Welcome, alice");
    assert!(value["heading"].as_str().unwrap().starts_with('e'));
    assert_eq!(out.logs, vec!["clicked true".to_string()]);
    let text = out.render();
    assert!(text.starts_with("result: {"), "{text}");
    assert!(text.contains("logs:\n  clicked true"), "{text}");
    assert!(text.contains("Welcome, alice"), "{text}");
    assert_eq!(
        text.matches("snapshot:").count() + text.matches("diff:").count(),
        1,
        "{text}"
    );
    env.close().await;
}

/// The sandbox exposes tabs, evaluate, snapshot and wait helpers.
#[tokio::test(flavor = "multi_thread")]
async fn script_api_surface() {
    let env = Env::at("form.html").await;
    let script = r#"
        const snap = await page.snapshot({ interactive: true });
        const name = await page.find({ role: "textbox", name: "Name" });
        await page.type(name, "Zed");
        await page.press("Tab");
        await page.select(await page.find({ role: "combobox" }), "Blue");
        await page.waitFor({ text: "picked:b", timeout: 2000 });
        await page.scroll({ direction: "down" });
        await page.hover(await page.find({ name: "Hover target" }));
        const value = await page.evaluate("document.getElementById('name').value");
        const tabs = await browser.tabs();
        const opened = await browser.open("about:blank");
        const after = await browser.tabs();
        await browser.close(opened.id);
        const listed = (list, id) => list.some((t) => t.id === id);
        const closed = await browser.tabs();
        return { snapHasName: snap.includes("Name"), value, openedListed: listed(after, opened.id), beforeListed: listed(tabs, opened.id), closedListed: listed(closed, opened.id) };
    "#;
    let out = run(&env.browser, script, RunOptions::default())
        .await
        .unwrap();
    assert_eq!(out.error, None, "{:?}", out);
    let v = out.value.unwrap();
    assert_eq!(v["snapHasName"], true);
    assert_eq!(v["value"], "Zed");
    assert_eq!(v["openedListed"], true);
    assert_eq!(v["beforeListed"], false);
    assert_eq!(v["closedListed"], false);
    env.close().await;
}

/// Errors thrown by actions surface as script exceptions catchable in JS.
#[tokio::test(flavor = "multi_thread")]
async fn action_errors_become_exceptions() {
    let env = Env::at("basic.html").await;
    let script = r#"
        try { await page.click("e9999"); return "no error"; }
        catch (e) { return String(e.message); }
    "#;
    let out = run(&env.browser, script, RunOptions::default())
        .await
        .unwrap();
    assert!(out.value.unwrap().as_str().unwrap().contains("bad ref"));
    let failing = run(
        &env.browser,
        "throw new Error('boom')",
        RunOptions::default(),
    )
    .await
    .unwrap();
    assert!(failing.error.unwrap().contains("boom"));
    env.close().await;
}

/// `page.grep` takes a RegExp: no `i` flag is case-sensitive, `i` is not,
/// options still work, and unsupported patterns name themselves.
#[tokio::test(flavor = "multi_thread")]
async fn grep_accepts_regexp() {
    let env = Env::at("basic.html").await;
    let script = r#"
        const sensitive = await page.grep(/welcome/);
        const insensitive = await page.grep(/welcome/i);
        const exact = await page.grep(/Welcome/, { over: 'text', limit: 1 });
        const alt = await page.grep(/ONE|Two/i, 'text');
        let lookaround = '';
        try { await page.grep(/(?=Welcome)/); } catch (e) { lookaround = String(e.message); }
        return { sensitive, insensitive, exact, alt, lookaround };
    "#;
    let out = run(&env.browser, script, RunOptions::default())
        .await
        .unwrap();
    assert_eq!(out.error, None, "{:?}", out);
    let v = out.value.unwrap();
    assert!(!v["sensitive"].to_string().contains("Welcome"), "{v}");
    assert!(v["insensitive"].to_string().contains("Welcome"), "{v}");
    assert!(v["exact"].to_string().contains("Welcome"), "{v}");
    assert!(v["alt"].to_string().contains("One"), "{v}");
    assert!(v["alt"].to_string().contains("Two"), "{v}");
    assert!(
        v["lookaround"].as_str().unwrap().contains("(?=Welcome)"),
        "{v}"
    );
    env.close().await;
}

/// A wrong-typed string argument says what was given; an absent one says missing.
#[tokio::test(flavor = "multi_thread")]
async fn wrong_typed_argument_names_the_type() {
    let env = Env::at("basic.html").await;
    let script = r#"
        const msgs = [];
        try { await page.waitFor({ text: /Welcome/ }); } catch (e) { msgs.push(String(e.message)); }
        try { await page.waitFor(/Welcome/); } catch (e) { msgs.push(String(e.message)); }
        try { await page.navigate(); } catch (e) { msgs.push(String(e.message)); }
        try { await page.fill('e1', 5); } catch (e) { msgs.push(String(e.message)); }
        return msgs;
    "#;
    let out = run(&env.browser, script, RunOptions::default())
        .await
        .unwrap();
    assert_eq!(out.error, None, "{:?}", out);
    let v = out.value.unwrap();
    let m: Vec<String> = v
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect();
    assert!(m[0].contains("must be a string, got RegExp"), "{m:?}");
    assert!(m[1].contains("must be a string, got RegExp"), "{m:?}");
    assert!(m[2].contains("missing string argument"), "{m:?}");
    assert!(m[3].contains("must be a string, got number"), "{m:?}");
    env.close().await;
}

/// A busy loop is stopped by the wall-clock budget.
#[tokio::test(flavor = "multi_thread")]
async fn busy_loop_exceeds_budget() {
    let env = Env::at("basic.html").await;
    let started = Instant::now();
    let out = run(&env.browser, "while (true) {}", budget(500))
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "{:?}",
        started.elapsed()
    );
    let error = out.error.expect("error");
    assert!(error.contains("wall-clock budget"), "{error}");
    assert!(out.outcome.is_some(), "the final diff is still attached");
    env.close().await;
}

/// A never-resolving await is stopped by the same budget.
#[tokio::test(flavor = "multi_thread")]
async fn never_resolving_await_exceeds_budget() {
    let env = Env::at("basic.html").await;
    let started = Instant::now();
    let out = run(&env.browser, "await new Promise(() => {});", budget(500))
        .await
        .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "{:?}",
        started.elapsed()
    );
    assert!(out.error.expect("error").contains("wall-clock budget"));
    env.close().await;
}

/// A slow page action is not cut off by the budget, which counts only time
/// without a browser call under way; quiet time after it still is.
#[tokio::test(flavor = "multi_thread")]
async fn budget_spares_slow_actions() {
    let env = Env::at("basic.html").await;
    let out = run(
        &env.browser,
        "try { await page.waitFor({ selector: '#never', timeout: 2000 }); } catch (e) { log('waited'); } await new Promise(() => {});",
        budget(800),
    )
    .await
    .unwrap();
    assert_eq!(out.logs, vec!["waited".to_string()]);
    assert!(out.error.expect("error").contains("budget"));
    env.close().await;
}

/// A script that keeps calling the browser runs past its budget.
#[tokio::test(flavor = "multi_thread")]
async fn busy_script_runs_past_budget() {
    let env = Env::at("basic.html").await;
    let started = Instant::now();
    let out = run(
        &env.browser,
        "for (let i = 0; i < 8; i++) { await page.url(); await sleep(250); } return 'done';",
        budget(600),
    )
    .await
    .unwrap();
    assert!(started.elapsed() >= Duration::from_millis(1800));
    assert_eq!(
        out.value,
        Some(serde_json::json!("done")),
        "{:?}",
        out.error
    );
    env.close().await;
}

/// `browser.open` of an address a tab already shows switches to that tab
/// instead of opening another.
#[tokio::test(flavor = "multi_thread")]
async fn open_reuses_tab_at_same_address() {
    let env = Env::at("basic.html?reuse-probe").await;
    let url = env.url("basic.html?reuse-probe/");
    let script = format!("return await browser.open('{url}');");
    let out = run(&env.browser, &script, RunOptions::default())
        .await
        .unwrap();
    let v = out.value.expect("value");
    assert_eq!(v["id"], serde_json::json!(env.page.id()), "{v}");
    assert_eq!(v["reused"], serde_json::json!(true), "{v}");
    env.close().await;
}

/// Allocating without bound hits the 64 MiB limit and fails cleanly.
#[tokio::test(flavor = "multi_thread")]
async fn memory_limit_is_enforced() {
    let env = Env::at("basic.html").await;
    let script = "const keep = []; for (;;) { keep.push('x'.repeat(1000000) + keep.length); }";
    let started = Instant::now();
    let out = run(&env.browser, script, RunOptions::default())
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(20));
    let error = out.error.expect("error");
    assert!(error.to_lowercase().contains("memory"), "{error}");
    env.close().await;
}

/// A result over 30 KB is stored and read back in slices with `read_output`.
#[tokio::test(flavor = "multi_thread")]
async fn large_result_is_stored_and_readable() {
    let env = Env::at("basic.html").await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    let r = tools
        .call(
            "run",
            serde_json::json!({"script": "return 'a'.repeat(40000) + 'END';"}),
        )
        .await
        .unwrap();
    assert!(r.text.contains("output stored as out-1"), "{}", r.text);
    assert!(r.text.len() < 3000);
    let total = "result: \"".len() + 40_003 + 1;
    let first = tools
        .call(
            "read_output",
            serde_json::json!({"id": "out-1", "offset": 0, "limit": 100}),
        )
        .await
        .unwrap();
    assert!(first.text.contains("result: \"aaaa"), "{}", first.text);
    assert!(first.text.contains("[more: read_output offset=100]"));
    let tail = tools
        .call(
            "read_output",
            serde_json::json!({"id": "out-1", "offset": total - 20, "limit": 1000}),
        )
        .await
        .unwrap();
    assert!(tail.text.contains("aEND\""), "{}", tail.text);
    assert!(!tail.text.contains("[more:"), "{}", tail.text);
    let missing = tools
        .call("read_output", serde_json::json!({"id": "out-99"}))
        .await;
    assert!(missing.is_err());
    env.close().await;
}

/// A script written against the browser helper's API goes to a page with a
/// base address, checks, saves as a recipe and answers with JSON; the recipe
/// runs again by name.
#[tokio::test(flavor = "multi_thread")]
async fn script_api_answers_json_and_saves_recipes() {
    let env = Env::new().await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    let base = env.url("");
    let script = "await page.goto('/login.html'); check('has form', (await page.url()).endsWith('/login.html'), 'url'); log('went'); return await page.title();";
    let first = tools
        .call(
            "run",
            serde_json::json!({"script": script, "base_url": base, "save": "Login Check"}),
        )
        .await
        .unwrap();
    let text = first
        .text
        .lines()
        .find(|l| l.starts_with('{'))
        .unwrap()
        .to_string();
    let answer: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(answer["ok"], true, "{answer}");
    assert_eq!(
        (answer["passed"].as_u64(), answer["failed"].as_u64()),
        (Some(1), Some(0))
    );
    assert_eq!(answer["recipe"], "login-check");
    assert_eq!(answer["logs"][0], "went");
    assert!(answer["steps"].as_u64().unwrap() >= 2, "{answer}");
    let again = tools
        .call("run", serde_json::json!({"recipe": "login-check"}))
        .await
        .unwrap();
    assert!(again.text.contains("\"ok\":true"), "{}", again.text);
    let listed = tools
        .call("run", serde_json::json!({"list": true}))
        .await
        .unwrap();
    assert!(listed.text.contains("login-check"), "{}", listed.text);
    env.close().await;
}

/// Contexts of a script over a regular Chromium: several pages in one
/// context share storage, each context has its own, a closed page rejects
/// every method, and closing a context while others are made and closed
/// concurrently leaves the browser alive.
#[tokio::test(flavor = "multi_thread")]
async fn contexts_open_several_pages_and_close_concurrently() {
    let env = Env::new().await;
    let script = format!(
        r#"
        const url = "{}";
        const a = await browser.newContext();
        const first = await a.newPage();
        const second = await a.newPage();
        await first.goto(url);
        await second.goto(url);
        await first.evaluate("localStorage.setItem('k', 'v')");
        const shared = await second.evaluate("localStorage.getItem('k')");
        const other = await browser.newContext();
        const lone = await other.newPage();
        await lone.goto(url);
        const isolated = await lone.evaluate("localStorage.getItem('k')");
        await second.close();
        const rejected = await second.title().then(() => 'none', (e) => e.message);
        const outcomes = await parallel([1, 2, 3, 4, 5, 6], async (n) => {{
          const c = await browser.newContext();
          const p = await c.newPage();
          await p.goto(url);
          const title = await p.title();
          await c.close();
          return title + n;
        }}, 3);
        await a.close();
        await other.close();
        return {{ shared, isolated, rejected, outcomes, alive: await page.evaluate("1 + 1") }};
        "#,
        env.url("login.html")
    );
    let options = RunOptions {
        script: hermit_agent::ScriptOptions {
            limit: 4,
            ..hermit_agent::ScriptOptions::default()
        },
        ..RunOptions::default()
    };
    let out = run(&env.browser, &script, options).await.unwrap();
    assert_eq!(out.error, None, "{:?}", out);
    let value = out.value.clone().unwrap();
    assert_eq!(value["shared"], "v", "{value}");
    assert!(value["isolated"].is_null(), "{value}");
    assert!(
        value["rejected"]
            .as_str()
            .unwrap()
            .contains("the page is closed"),
        "{value}"
    );
    assert_eq!(value["alive"], 2, "{value}");
    let outcomes = value["outcomes"].as_array().unwrap();
    assert_eq!(outcomes.len(), 6, "{value}");
    assert!(outcomes.iter().all(|o| o["ok"] == true), "{value}");
    env.close().await;
}
