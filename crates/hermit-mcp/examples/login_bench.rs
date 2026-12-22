//! Benchmark of `hermit-mcp` with the real headless hermit helper, over stdio.
//!
//! It measures: (a) a login done as one batched `run` call, as a saved
//! recipe, step by step, and step by step with `diff: "none"`; (b) a longer
//! order task on a local form (text fields, select, checkbox, radio button,
//! file upload, submit, then the receipt in a second tab) done the same four
//! ways, the step-by-step one also with `fill_form`; (c) the size of the
//! `tools/list` result of both tool profiles and of its largest tool
//! definitions; (d) one call of each newer tool that answers with something
//! (`console`, `network`, `back`, `forward`, `reload`, `emulate`, a download)
//! and what session recording adds to the login; (e) `navigate`, `grep` and
//! `read` on two live pages; (f) the time from starting the server to the
//! first tool result with a cold helper; (g) the order task, the tools that
//! have an equivalent, the login, the `tools/list` size and `navigate` plus a
//! snapshot on the live pages through other browser MCP servers
//! ([`Baseline`]), started with `npx` and driving `/usr/bin/chromium` (or
//! `$HERMIT_TEST_BROWSER`). Tokens follow the tool layer's estimate: UTF-8
//! bytes divided by 3, rounded up, for every server alike. Every number is the
//! median of [`RUNS`] runs. Every part that is not the login is optional: it
//! is replaced by a note when it cannot run (live pages unreachable, `npx`
//! missing or `HERMIT_BENCH_BASELINES=0`, a baseline that crashes, a check of
//! the end state that fails) and the rest still runs. Run it with `make bench`.

#[path = "../tests/common/mod.rs"]
mod common;

use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::{
    McpClient, ToolReply, base_url, fixture_file, helper_path, profile_path, scratch_dir,
};
use hermit_agent::tools::estimate_tokens;
use serde_json::{Value, json};

/// Number of independent runs the median is taken over.
const RUNS: usize = 3;

/// How many of the largest tool definitions are listed.
const TOP_DEFINITIONS: usize = 8;

/// The tools that existed before the newer ones (the same list as the
/// `hermit-agent` `bench` example), to tell where `tools/list` grew.
const ORIGINAL_TOOLS: [&str; 16] = [
    "snapshot",
    "navigate",
    "click",
    "type",
    "fill",
    "select",
    "press",
    "scroll",
    "hover",
    "wait_for",
    "tab_open",
    "tab_close",
    "tab_list",
    "screenshot",
    "run",
    "read_output",
];
/// The live pages: label, URL and a pattern that matches one link.
const SITES: [(&str, &str, &str); 2] = [
    (
        "news.ycombinator.com",
        "https://news.ycombinator.com",
        "login",
    ),
    (
        "en.wikipedia.org Rust",
        "https://en.wikipedia.org/wiki/Rust_(programming_language)",
        "Cargo",
    ),
];

/// Measurements of one way of doing the login task.
#[derive(Debug, Clone, Copy, Default)]
struct Measure {
    /// Number of MCP tool calls.
    calls: usize,
    /// Wall time in milliseconds.
    wall_ms: u128,
    /// Estimated tokens sent to the server.
    input_tokens: usize,
    /// Estimated tokens received.
    output_tokens: usize,
}

impl Measure {
    /// Input plus output tokens.
    fn total_tokens(&self) -> usize {
        self.input_tokens + self.output_tokens
    }

    /// The sum of two measurements: calls, time and tokens added.
    fn plus(self, other: Measure) -> Measure {
        Measure {
            calls: self.calls + other.calls,
            wall_ms: self.wall_ms + other.wall_ms,
            input_tokens: self.input_tokens + other.input_tokens,
            output_tokens: self.output_tokens + other.output_tokens,
        }
    }
}

/// Tokens and wall time of one live-page call.
#[derive(Debug, Clone, Copy, Default)]
struct Timed {
    /// Estimated tokens of the response.
    tokens: usize,
    /// Wall time in milliseconds.
    ms: u128,
}

/// Live measurements of one page: `navigate`, `grep` of one link, `read` as
/// markdown and a full `snapshot`.
#[derive(Debug, Clone, Copy, Default)]
struct LivePage {
    /// The `navigate` call.
    navigate: Timed,
    /// The `grep` call.
    grep: Timed,
    /// The `read` call.
    read: Timed,
    /// The `snapshot` call.
    snapshot: Timed,
}

/// Everything one run of the benchmark produced.
#[derive(Debug, Clone)]
struct RunResult {
    /// Milliseconds from starting `hermit-mcp` to the first tool result.
    cold_start_ms: u128,
    /// Login as one `run` call.
    batched: Measure,
    /// Login step by step.
    stepwise: Measure,
    /// Login step by step with `diff: "none"`.
    stepwise_none: Measure,
    /// Login as a saved recipe, or why it could not be measured.
    login_recipe: Result<Measure, String>,
    /// The order task in its four ways, or why it could not be measured.
    form: Result<Rows, String>,
    /// One call of each newer tool, or why it could not be measured.
    tools: Result<Rows, String>,
    /// The login with recording off and on, or why it could not be measured.
    record: Result<Rows, String>,
    /// One entry per live page, `None` when the pages could not be used.
    live: Option<Vec<LivePage>>,
}

/// A labelled list of measurements, one row per task or tool.
type Rows = Vec<(String, Measure)>;

/// Counts calls and tokens of the calls made through it.
struct Meter<'a> {
    /// The client the calls go through.
    client: &'a mut McpClient,
    /// What was measured so far.
    measure: Measure,
}

impl Meter<'_> {
    /// Makes one counted tool call.
    fn call(&mut self, name: &str, arguments: Value) -> ToolReply {
        let reply = self.client.call_tool(name, arguments);
        assert!(!reply.is_error, "{name} failed: {}", reply.text);
        self.measure.calls += 1;
        self.measure.input_tokens += reply.request_bytes.div_ceil(3);
        self.measure.output_tokens += estimate_tokens(&reply.text);
        reply
    }
}

/// Finds the ref (`eN`) of the first snapshot line containing every needle.
fn find_ref(text: &str, needles: &[&str]) -> Option<String> {
    let line = text
        .lines()
        .find(|line| needles.iter().all(|needle| line.contains(needle)))?;
    let start = line.find("[ref=")? + 5;
    let end = line[start..].find(']')? + start;
    Some(line[start..end].to_string())
}

/// Navigates to a blank page, uncounted, so every mode starts from fresh page state.
fn reset(client: &mut McpClient) {
    let reply = client.call_tool("navigate", json!({"url": "about:blank", "diff": "none"}));
    assert!(!reply.is_error, "{}", reply.text);
}

/// Asserts, uncounted, that the page shows the welcome heading.
fn assert_logged_in(client: &mut McpClient, label: &str) {
    let reply = client.call_tool("snapshot", json!({"interactive": true}));
    assert!(
        reply.text.contains("Welcome, alice"),
        "{label}: login did not succeed:\n{}",
        reply.text
    );
}

/// Mode A: one `run` call holding the whole script.
fn batched(client: &mut McpClient, url: &str) -> Measure {
    reset(client);
    let started = Instant::now();
    let mut meter = Meter {
        client,
        measure: Measure::default(),
    };
    let reply = meter.call("run", json!({"script": common::login_script(url)}));
    let mut measure = meter.measure;
    measure.wall_ms = started.elapsed().as_millis();
    assert!(reply.text.contains("Welcome, alice"), "{}", reply.text);
    assert_logged_in(client, "batched");
    measure
}

/// Mode B: one call per action, reading refs from the responses.
fn step_by_step(client: &mut McpClient, url: &str) -> Measure {
    reset(client);
    let started = Instant::now();
    let mut meter = Meter {
        client,
        measure: Measure::default(),
    };
    let mut page = meter.call("navigate", json!({"url": url})).text;
    if find_ref(&page, &["textbox", "Username"]).is_none() {
        page = meter.call("snapshot", json!({})).text;
    }
    let user = find_ref(&page, &["textbox", "Username"]).expect("username ref");
    let pass = find_ref(&page, &["textbox", "Password"]).expect("password ref");
    let submit = find_ref(&page, &["button", "Log in"]).expect("submit ref");
    meter.call("fill", json!({"ref": user, "text": "alice"}));
    meter.call("fill", json!({"ref": pass, "text": "secret"}));
    let clicked = meter.call("click", json!({"ref": submit}));
    if !clicked.text.contains("Welcome, alice") {
        meter.call("snapshot", json!({"interactive": true}));
    }
    let mut measure = meter.measure;
    measure.wall_ms = started.elapsed().as_millis();
    assert_logged_in(client, "step by step");
    measure
}

/// Mode C: one call per action with `diff: "none"`: refs come from one
/// `snapshot` call, and one `grep` confirms the result.
fn step_by_step_no_diff(client: &mut McpClient, url: &str) -> Measure {
    reset(client);
    let started = Instant::now();
    let mut meter = Meter {
        client,
        measure: Measure::default(),
    };
    meter.call("navigate", json!({"url": url, "diff": "none"}));
    let page = meter.call("snapshot", json!({})).text;
    let user = find_ref(&page, &["textbox", "Username"]).expect("username ref");
    let pass = find_ref(&page, &["textbox", "Password"]).expect("password ref");
    let submit = find_ref(&page, &["button", "Log in"]).expect("submit ref");
    meter.call(
        "fill",
        json!({"ref": user, "text": "alice", "diff": "none"}),
    );
    meter.call(
        "fill",
        json!({"ref": pass, "text": "secret", "diff": "none"}),
    );
    meter.call("click", json!({"ref": submit, "diff": "none"}));
    let confirmed = meter.call("grep", json!({"pattern": "Welcome"}));
    let mut measure = meter.measure;
    measure.wall_ms = started.elapsed().as_millis();
    assert!(
        confirmed.text.contains("Welcome, alice"),
        "no diff: {}",
        confirmed.text
    );
    measure
}

/// Runs `work` and turns a panic into the first line of its message, so that
/// an optional part that fails becomes a note instead of ending the benchmark.
fn guarded<T>(work: impl FnOnce() -> T) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).map_err(|payload| {
        let text = payload
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| {
                payload
                    .downcast_ref::<&str>()
                    .map(|text| (*text).to_string())
            })
            .unwrap_or_else(|| "panicked".to_string());
        text.lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(160)
            .collect()
    })
}

/// Runs `work` with a fresh meter on `client`; returns what the meter
/// counted, with the wall time of `work`, and what `work` returned.
fn measured<T>(client: &mut McpClient, work: impl FnOnce(&mut Meter) -> T) -> (Measure, T) {
    let started = Instant::now();
    let mut meter = Meter {
        client,
        measure: Measure::default(),
    };
    let value = work(&mut meter);
    let mut measure = meter.measure;
    measure.wall_ms = started.elapsed().as_millis();
    (measure, value)
}

/// Makes one counted call and returns its measurement and reply.
fn once(client: &mut McpClient, name: &str, arguments: Value) -> (Measure, ToolReply) {
    measured(client, |meter| meter.call(name, arguments))
}

/// Makes one uncounted call, asserting it succeeded, and returns its reply.
fn setup(client: &mut McpClient, name: &str, arguments: Value) -> ToolReply {
    let reply = client.call_tool(name, arguments);
    assert!(!reply.is_error, "{name} failed: {}", reply.text);
    reply
}

/// The ids in a `tab_list` answer, each with whether it is the active tab.
fn tab_ids(text: &str) -> Vec<(bool, String)> {
    text.lines()
        .filter(|line| ["* ", "- ", "~ "].iter().any(|mark| line.starts_with(mark)))
        .map(|line| {
            let id = line.split_whitespace().nth(1).unwrap_or_default();
            (line.starts_with("* "), id.to_string())
        })
        .collect()
}

/// The id a `tab_open` answer names on its `tab:` line.
///
/// # Panics
///
/// Panics when the answer has no `tab:` line.
fn opened_tab(text: &str) -> String {
    text.lines()
        .find_map(|line| line.strip_prefix("tab: "))
        .expect("a tab line in the tab_open answer")
        .trim()
        .to_string()
}

/// Closes every tab but the first, uncounted.
fn single_tab(client: &mut McpClient) {
    let tabs = tab_ids(&setup(client, "tab_list", json!({})).text);
    for (_, id) in tabs.iter().skip(1) {
        setup(client, "tab_close", json!({"id": id}));
    }
}

/// What the order task is given: the form, the receipt page and a file to upload.
struct FormUrls {
    /// URL of the order form.
    order: String,
    /// URL of the receipt page, opened in a second tab.
    receipt: String,
    /// Absolute path of the file the form takes as attachment.
    file: String,
}

/// The text of the receipt a correct order leads to.
const RECEIPT: &str = "Receipt: Ada, Large, newsletter yes, pro plan, note.txt";

/// The order task's URLs on the fixture server, and the file it uploads: a
/// copy of the `note.txt` fixture in the scratch directory, which every server
/// under test is allowed to read.
///
/// # Panics
///
/// Panics when the file cannot be copied.
fn form_urls() -> FormUrls {
    let base = base_url();
    let file = scratch_dir().join("note.txt");
    std::fs::copy(fixture_file("note.txt"), &file).expect("copy the upload file");
    FormUrls {
        order: format!("{base}/order.html"),
        receipt: format!("{base}/receipt.html"),
        file: file.display().to_string(),
    }
}

/// The refs (or ids) of the order form's controls, read from a snapshot.
struct FormRefs {
    /// The name field.
    name: String,
    /// The email field.
    mail: String,
    /// The size drop-down.
    size: String,
    /// The newsletter checkbox.
    news: String,
    /// The pro plan radio button.
    pro: String,
    /// The attachment control.
    file: String,
    /// The submit button.
    submit: String,
}

impl FormRefs {
    /// Finds every control in `page` with `finder`, which returns the target of the first line holding all needles.
    ///
    /// # Panics
    ///
    /// Panics when a control is missing from `page`.
    fn find_with(page: &str, finder: impl Fn(&str, &[&str]) -> Option<String>) -> FormRefs {
        let find = |needles: &[&str]| {
            finder(page, needles).unwrap_or_else(|| panic!("no {needles:?} in:\n{page}"))
        };
        FormRefs {
            name: find(&["textbox", "Name"]),
            mail: find(&["textbox", "Email"]),
            size: find(&["combobox", "Size"]),
            news: find(&["checkbox", "Newsletter"]),
            pro: find(&["radio", "Pro plan"]),
            file: find(&["button", "Attachment"]),
            submit: find(&["button", "Place order"]),
        }
    }
}

/// The script of the one-call order: fill and submit the form, open the
/// receipt in a second tab, read it, close that tab and return to the first.
fn form_script(urls: &FormUrls) -> String {
    format!(
        r#"await page.navigate({order:?});
await page.fill(await page.find({{role: "textbox", name: "Name"}}), "Ada");
await page.fill(await page.find({{role: "textbox", name: "Email"}}), "ada@example.org");
await page.select(await page.find({{role: "combobox", name: "Size"}}), "Large");
await page.check(await page.find({{role: "checkbox", name: "Newsletter"}}));
await page.check(await page.find({{role: "radio", name: "Pro plan"}}));
await page.upload(await page.find({{role: "button", name: "Attachment"}}), [{file:?}]);
await page.click(await page.find({{role: "button", name: "Place order"}}));
await page.waitFor({{text: "Order placed"}});
const first = (await browser.tabs()).find((tab) => tab.active).id;
const second = await browser.open({receipt:?});
const receipt = await page.evaluate("document.getElementById('receipt').textContent");
await browser.close(second.id);
await browser.select(first);
return {{receipt}};"#,
        order = urls.order,
        file = urls.file,
        receipt = urls.receipt,
    )
}

/// Leaves a single blank tab and an empty `localStorage`, uncounted, so every
/// way of doing the order starts from the same state.
fn form_reset(client: &mut McpClient, urls: &FormUrls) {
    single_tab(client);
    setup(
        client,
        "navigate",
        json!({"url": urls.order, "diff": "none"}),
    );
    setup(client, "evaluate", json!({"js": "localStorage.clear()"}));
    reset(client);
}

/// Asserts, uncounted, that the first tab shows the placed order and no other tab is open.
fn assert_ordered(client: &mut McpClient, label: &str) {
    let page = setup(client, "grep", json!({"pattern": "Order placed for Ada"}));
    assert!(
        page.text.contains("Order placed for Ada"),
        "{label}: the order was not placed:\n{}",
        page.text
    );
    let tabs = tab_ids(&setup(client, "tab_list", json!({})).text);
    assert_eq!(tabs.len(), 1, "{label}: the receipt tab is still open");
}

/// Order mode A: one `run` call holding the whole script.
fn form_batched(client: &mut McpClient, urls: &FormUrls) -> Measure {
    form_reset(client, urls);
    let (measure, reply) = once(client, "run", json!({"script": form_script(urls)}));
    assert!(reply.text.contains(RECEIPT), "{}", reply.text);
    assert_ordered(client, "order, one run call");
    measure
}

/// Order mode B: one call per action, reading refs from the responses.
fn form_step_by_step(client: &mut McpClient, urls: &FormUrls) -> Measure {
    form_reset(client, urls);
    let (measure, receipt) = measured(client, |meter| {
        let mut page = meter.call("navigate", json!({"url": urls.order})).text;
        if find_ref(&page, &["textbox", "Name"]).is_none() {
            page = meter.call("snapshot", json!({})).text;
        }
        let form = FormRefs::find_with(&page, find_ref_in);
        meter.call("fill", json!({"ref": form.name, "text": "Ada"}));
        meter.call("fill", json!({"ref": form.mail, "text": "ada@example.org"}));
        meter.call("select", json!({"ref": form.size, "value": "Large"}));
        meter.call("check", json!({"ref": form.news, "checked": true}));
        meter.call("check", json!({"ref": form.pro, "checked": true}));
        meter.call("upload", json!({"ref": form.file, "paths": [urls.file]}));
        meter.call("click", json!({"ref": form.submit}));
        let opened = meter.call("tab_open", json!({"url": urls.receipt}));
        let mut receipt = opened.text.clone();
        if !receipt.contains(RECEIPT) {
            receipt = meter
                .call("grep", json!({"pattern": "Receipt:", "over": "text"}))
                .text;
        }
        meter.call("tab_close", json!({"id": opened_tab(&opened.text)}));
        receipt
    });
    assert!(receipt.contains(RECEIPT), "{receipt}");
    assert_ordered(client, "order, step by step");
    measure
}

/// Order mode C: `fill_form` for the five simple fields, `diff: "none"`
/// everywhere, refs from one `snapshot`, one `grep` to read the receipt.
fn form_fill_form(client: &mut McpClient, urls: &FormUrls) -> Measure {
    form_reset(client, urls);
    let (measure, receipt) = measured(client, |meter| {
        meter.call("navigate", json!({"url": urls.order, "diff": "none"}));
        let page = meter.call("snapshot", json!({})).text;
        let form = FormRefs::find_with(&page, find_ref_in);
        meter.call(
            "fill_form",
            json!({"diff": "none", "fields": [
                {"ref": form.name, "value": "Ada"},
                {"ref": form.mail, "value": "ada@example.org"},
                {"ref": form.size, "value": "Large"},
                {"ref": form.news, "value": true},
                {"ref": form.pro, "value": true},
            ]}),
        );
        meter.call(
            "upload",
            json!({"ref": form.file, "paths": [urls.file], "diff": "none"}),
        );
        meter.call("click", json!({"ref": form.submit, "diff": "none"}));
        let opened = meter.call("tab_open", json!({"url": urls.receipt, "diff": "none"}));
        let receipt = meter
            .call("grep", json!({"pattern": "Receipt:", "over": "text"}))
            .text;
        meter.call("tab_close", json!({"id": opened_tab(&opened.text)}));
        receipt
    });
    assert!(receipt.contains(RECEIPT), "{receipt}");
    assert_ordered(client, "order, fill_form");
    measure
}

/// `find_ref` with the argument order of [`FormRefs::find_with`].
fn find_ref_in(page: &str, needles: &[&str]) -> Option<String> {
    find_ref(page, needles)
}

/// Saves `script` as the recipe `name` (uncounted, which also runs it once),
/// resets with `prepare`, then measures one `run` call of the recipe.
fn saved_recipe(
    client: &mut McpClient,
    script: String,
    name: &str,
    prepare: &dyn Fn(&mut McpClient),
) -> (Measure, ToolReply) {
    setup(client, "run", json!({"script": script, "save": name}));
    prepare(client);
    once(client, "run", json!({"recipe": name}))
}

/// Login mode R: one `run` call of a recipe saved earlier, so the script is not sent again.
fn login_recipe(client: &mut McpClient, url: &str) -> Measure {
    let (measure, reply) = saved_recipe(client, common::login_script(url), "bench-login", &reset);
    assert!(reply.text.contains("Welcome, alice"), "{}", reply.text);
    assert_logged_in(client, "recipe");
    measure
}

/// The order task in all four ways: one `run` call, step by step,
/// `fill_form` with `diff: "none"`, and a saved recipe.
fn form_rows(client: &mut McpClient) -> Rows {
    let urls = form_urls();
    let batched = form_batched(client, &urls);
    let stepwise = form_step_by_step(client, &urls);
    let filled = form_fill_form(client, &urls);
    let (recipe, reply) = saved_recipe(client, form_script(&urls), "bench-form", &|client| {
        form_reset(client, &form_urls());
    });
    assert!(reply.text.contains(RECEIPT), "{}", reply.text);
    assert_ordered(client, "order, recipe");
    vec![
        ("A: one run call".into(), batched),
        ("B: step by step".into(), stepwise),
        ("C: fill_form, diff none".into(), filled),
        ("R: saved recipe".into(), recipe),
    ]
}

/// One call of each newer tool that answers with something, on `tools.html`
/// (console, network), the history of two pages, device emulation, and a
/// download of `sweep.html` into `downloads`. Every answer is checked.
fn tool_rows(client: &mut McpClient, downloads: &Path) -> Rows {
    let base = base_url();
    let tools = format!("{base}/tools.html");
    let tools2 = format!("{base}/tools2.html");
    single_tab(client);
    reset(client);
    setup(client, "network", json!({"clear": true}));
    setup(client, "console", json!({"clear": true}));
    setup(client, "navigate", json!({"url": tools, "diff": "none"}));
    for button in ["warn", "fail", "fetch", "post", "missing"] {
        let selector = format!("#{button}");
        setup(
            client,
            "click",
            json!({"selector": selector, "diff": "none"}),
        );
    }
    std::thread::sleep(Duration::from_millis(400));
    let mut rows = Rows::new();
    let (measure, console) = once(client, "console", json!({}));
    for expected in ["hello-log", "careful now", "error-from-button"] {
        assert!(console.text.contains(expected), "{}", console.text);
    }
    rows.push(("console, all levels".into(), measure));
    let (measure, errors) = once(client, "console", json!({"level": "error"}));
    assert!(errors.text.contains("error-from-button"), "{}", errors.text);
    assert!(!errors.text.contains("hello-log"), "{}", errors.text);
    rows.push(("console, level error".into(), measure));
    let (measure, list) = once(client, "network", json!({}));
    for expected in ["/data.json", "/echo", "/status-404"] {
        assert!(list.text.contains(expected), "{}", list.text);
    }
    rows.push(("network, list".into(), measure));
    let (measure, bad) = once(client, "network", json!({"filter": "4xx"}));
    assert!(bad.text.contains("/status-404"), "{}", bad.text);
    assert!(!bad.text.contains("/data.json"), "{}", bad.text);
    rows.push(("network, filter 4xx".into(), measure));
    let id = request_number(&list.text, "POST ");
    let (measure, detail) = once(client, "network", json!({"request": id}));
    assert!(
        detail
            .text
            .contains(&format!("#{id} POST {base}/echo -> 200")),
        "{}",
        detail.text
    );
    rows.push(("network, one request".into(), measure));
    setup(client, "navigate", json!({"url": tools2, "diff": "none"}));
    let (measure, back) = once(client, "back", json!({}));
    assert!(
        back.text.contains(&format!("went back to {tools}")),
        "{}",
        back.text
    );
    rows.push(("back".into(), measure));
    let (measure, reload) = once(client, "reload", json!({}));
    assert!(
        reload.text.contains(&format!("reloaded {tools}")),
        "{}",
        reload.text
    );
    rows.push(("reload".into(), measure));
    let (measure, forward) = once(client, "forward", json!({}));
    assert!(
        forward.text.contains(&format!("went forward to {tools2}")),
        "{}",
        forward.text
    );
    rows.push(("forward".into(), measure));
    let (measure, phone) = once(client, "emulate", json!({"device": "iphone-se"}));
    assert!(phone.text.contains("viewport 375 by 667"), "{}", phone.text);
    let width = setup(client, "evaluate", json!({"js": "screen.width"}));
    assert!(width.text.contains("375"), "{}", width.text);
    rows.push(("emulate, device iphone-se".into(), measure));
    let (measure, cleared) = once(client, "emulate", json!({"reset": true}));
    assert!(
        cleared.text.contains("Emulation cleared"),
        "{}",
        cleared.text
    );
    rows.push(("emulate, reset".into(), measure));
    setup(
        client,
        "navigate",
        json!({"url": format!("{base}/sweep.html")}),
    );
    let saved = downloads.join("note.txt");
    let _ = std::fs::remove_file(&saved);
    let (measure, download) = once(client, "click", json!({"selector": "#dl"}));
    assert!(
        download.text.contains(&saved.display().to_string()),
        "{}",
        download.text
    );
    let content = std::fs::read_to_string(&saved).expect("the downloaded file");
    assert_eq!(content.trim(), "hermit download fixture");
    rows.push(("click on a download link".into(), measure));
    rows
}

/// The `#N` number of the first line of a `network` list that holds `needle`.
///
/// # Panics
///
/// Panics when no line holds `needle`.
fn request_number(list: &str, needle: &str) -> u64 {
    let line = list
        .lines()
        .find(|line| line.starts_with('#') && line.contains(needle))
        .unwrap_or_else(|| panic!("no request line with {needle:?} in:\n{list}"));
    line[1..]
        .split_whitespace()
        .next()
        .and_then(|number| number.parse().ok())
        .expect("a request number")
}

/// What session recording costs: the login step by step without and with the
/// `record` tool started, and the two `record` calls themselves. The
/// recording is checked to hold the login's steps.
fn record_rows(client: &mut McpClient, url: &str, folder: &Path) -> Rows {
    let off = step_by_step(client, url);
    let (start, started) = once(
        client,
        "record",
        json!({"action": "start", "folder": folder.display().to_string()}),
    );
    assert!(started.text.contains("Recording into"), "{}", started.text);
    let on = step_by_step(client, url);
    let (stop, stopped) = once(client, "record", json!({"action": "stop"}));
    assert!(
        stopped.text.contains("Recording stopped"),
        "{}",
        stopped.text
    );
    let steps: Value = serde_json::from_str(
        &std::fs::read_to_string(folder.join("steps.json")).expect("steps.json"),
    )
    .expect("steps JSON");
    let tools: Vec<&str> = steps
        .as_array()
        .expect("a step list")
        .iter()
        .filter_map(|step| step["tool"].as_str())
        .collect();
    assert!(
        tools.iter().filter(|tool| **tool == "fill").count() == 2 && tools.contains(&"click"),
        "the recording lacks the login's steps: {tools:?}"
    );
    let _ = std::fs::remove_dir_all(folder);
    vec![
        ("login B, recording off".into(), off),
        ("login B, recording on".into(), on),
        ("record start + stop".into(), start.plus(stop)),
    ]
}

/// Makes one timed call and returns its response tokens and wall time, or
/// `None` when the tool reported an error.
fn timed(client: &mut McpClient, name: &str, arguments: Value) -> Option<Timed> {
    let started = Instant::now();
    let reply = client.call_tool(name, arguments);
    let ms = started.elapsed().as_millis();
    (!reply.is_error).then(|| Timed {
        tokens: estimate_tokens(&reply.text),
        ms,
    })
}

/// Measures `navigate`, `grep` of one link, `read` as markdown and `snapshot` on one live page.
fn live_page(client: &mut McpClient, url: &str, pattern: &str) -> Option<LivePage> {
    reset(client);
    Some(LivePage {
        navigate: timed(client, "navigate", json!({"url": url}))?,
        grep: timed(client, "grep", json!({"pattern": pattern}))?,
        read: timed(client, "read", json!({"format": "markdown"}))?,
        snapshot: timed(client, "snapshot", json!({}))?,
    })
}

/// Measures every live page, `None` when any of them fails.
fn live_pages(client: &mut McpClient) -> Option<Vec<LivePage>> {
    SITES
        .iter()
        .map(|(_, url, pattern)| live_page(client, url, pattern))
        .collect()
}

/// Tells whether the live pages can be reached: their hosts resolve and accept a connection.
fn online() -> bool {
    SITES.iter().all(|(_, url, _)| {
        let host = url
            .trim_start_matches("https://")
            .split('/')
            .next()
            .unwrap_or_default();
        (host, 443)
            .to_socket_addrs()
            .ok()
            .and_then(|mut addrs| addrs.next())
            .is_some_and(|addr| TcpStream::connect_timeout(&addr, Duration::from_secs(5)).is_ok())
    })
}

/// One full run: a fresh `hermit-mcp` with its own cold helper, every mode in turn.
fn one_run(with_live: bool) -> RunResult {
    let profile = profile_path("bench");
    let downloads = profile.join("dl");
    let started = Instant::now();
    let mut client = McpClient::spawn(&[
        "--helper".into(),
        helper_path().display().to_string(),
        "--profile".into(),
        profile.display().to_string(),
        "--download-dir".into(),
        downloads.display().to_string(),
    ]);
    client.initialize();
    let warmup = client.call_tool("tab_list", json!({}));
    assert!(!warmup.is_error, "{}", warmup.text);
    let cold_start_ms = started.elapsed().as_millis();
    let url = format!("{}/login.html", base_url());
    let batched = batched(&mut client, &url);
    let stepwise = step_by_step(&mut client, &url);
    let stepwise_none = step_by_step_no_diff(&mut client, &url);
    let login_recipe = guarded(|| login_recipe(&mut client, &url));
    let form = guarded(|| form_rows(&mut client));
    let tools = guarded(|| tool_rows(&mut client, &downloads));
    let record = guarded(|| record_rows(&mut client, &url, &profile.join("recording")));
    let live = if with_live {
        live_pages(&mut client)
    } else {
        None
    };
    assert!(client.finish(), "hermit-mcp did not exit on EOF");
    let _ = std::fs::remove_dir_all(&profile);
    RunResult {
        cold_start_ms,
        batched,
        stepwise,
        stepwise_none,
        login_recipe,
        form,
        tools,
        record,
        live,
    }
}

/// The `result` of the `tools/list` reply of a tool profile (`full` or `run`).
fn definitions(profile: &str) -> Value {
    let mut client = McpClient::spawn(&[
        "--tools".into(),
        profile.into(),
        "--cdp".into(),
        "http://127.0.0.1:1".into(),
    ]);
    client.initialize();
    let reply = client.request("tools/list", json!({}));
    assert!(client.finish());
    reply["result"].clone()
}

/// Name and size in bytes of each tool of a `tools/list` result, largest first.
fn tool_sizes(list: &Value) -> Vec<(String, usize)> {
    let mut sizes: Vec<(String, usize)> = list["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .map(|tool| {
                    (
                        tool["name"].as_str().unwrap_or("?").to_string(),
                        tool.to_string().len(),
                    )
                })
                .collect()
        })
        .unwrap_or_default();
    sizes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    sizes
}

/// Median of a list of numbers.
fn median<T: Ord + Copy>(mut values: Vec<T>) -> T {
    values.sort();
    values[values.len() / 2]
}

/// Takes the per-field median of several measurements.
fn median_measure(all: &[Measure]) -> Measure {
    Measure {
        calls: median(all.iter().map(|m| m.calls).collect()),
        wall_ms: median(all.iter().map(|m| m.wall_ms).collect()),
        input_tokens: median(all.iter().map(|m| m.input_tokens).collect()),
        output_tokens: median(all.iter().map(|m| m.output_tokens).collect()),
    }
}

/// Takes the per-field median of several timed calls.
fn median_timed(all: &[Timed]) -> Timed {
    Timed {
        tokens: median(all.iter().map(|t| t.tokens).collect()),
        ms: median(all.iter().map(|t| t.ms).collect()),
    }
}

/// Formats one row of the login table.
fn login_row(label: &str, m: &Measure) -> String {
    format!(
        "{label:<28}{:>7}{:>10}{:>12}{:>13}{:>14}\n",
        m.calls,
        m.wall_ms,
        m.input_tokens,
        m.output_tokens,
        m.total_tokens()
    )
}

/// Formats the header line of a table of [`login_row`]s.
fn table_header(first_column: &str) -> String {
    format!(
        "{first_column:<28}{:>7}{:>10}{:>12}{:>13}{:>14}\n",
        "calls", "wall_ms", "in_tokens", "out_tokens", "total_tokens"
    )
}

/// Builds the login section from the medians of the runs.
fn login_section(runs: &[RunResult]) -> String {
    let pick = |f: fn(&RunResult) -> Measure| -> Measure {
        median_measure(&runs.iter().map(f).collect::<Vec<_>>())
    };
    let mut out = String::from("login task (local fixture)\n");
    out.push_str(&table_header("mode"));
    out.push_str(&login_row("A: one run call", &pick(|r| r.batched)));
    out.push_str(&login_row("B: step by step", &pick(|r| r.stepwise)));
    out.push_str(&login_row(
        "C: step by step, diff none",
        &pick(|r| r.stepwise_none),
    ));
    match all_ok(runs, |r| &r.login_recipe) {
        Ok(all) => out.push_str(&login_row("R: saved recipe", &median_measure(&all))),
        Err(why) => out.push_str(&format!("R: saved recipe: skipped: {why}\n")),
    }
    out
}

/// Builds the tool-definition section: both profiles, the original and the
/// newer tools of `--tools full`, and its largest definitions.
fn definitions_section() -> String {
    let mut out = String::from("tool definitions (tools/list result, tokens = bytes / 3)\n");
    out.push_str(&format!(
        "{:<28}{:>7}{:>7}{:>10}\n",
        "profile", "tools", "bytes", "tokens"
    ));
    let mut full_sizes = Vec::new();
    for profile in ["full", "run"] {
        let list = definitions(profile);
        let bytes = list.to_string().len();
        let sizes = tool_sizes(&list);
        out.push_str(&format!(
            "{:<28}{:>7}{:>7}{:>10}\n",
            format!("--tools {profile}"),
            sizes.len(),
            bytes,
            bytes.div_ceil(3)
        ));
        if profile == "full" {
            full_sizes = sizes;
        }
    }
    let (original, newer): (Vec<_>, Vec<_>) = full_sizes
        .iter()
        .partition(|(name, _)| ORIGINAL_TOOLS.contains(&name.as_str()));
    for (label, group) in [
        ("  the original tools of it", &original),
        ("  the newer tools of it", &newer),
    ] {
        let bytes: usize = group.iter().map(|(_, size)| size).sum();
        out.push_str(&format!(
            "{label:<28}{:>7}{:>7}{:>10}\n",
            group.len(),
            bytes,
            bytes.div_ceil(3)
        ));
    }
    let total: usize = full_sizes.iter().map(|(_, size)| size).sum();
    out.push_str(&format!(
        "\nlargest tool definitions of --tools full (each tool's own JSON)\n{:<28}{:>7}{:>10}{:>8}\n",
        "tool", "bytes", "tokens", "share"
    ));
    for (name, bytes) in full_sizes.iter().take(TOP_DEFINITIONS) {
        let share = f64::from(u32::try_from(*bytes).unwrap_or(u32::MAX)) * 100.0
            / f64::from(u32::try_from(total).unwrap_or(u32::MAX));
        out.push_str(&format!(
            "{name:<28}{bytes:>7}{:>10}{share:>7.1}%\n",
            bytes.div_ceil(3)
        ));
    }
    out
}

/// Builds the live-page section, or a note saying why there is none.
fn live_section(runs: &[RunResult], online: bool) -> String {
    let mut out = String::from("live pages (tokens of the response, wall ms)\n");
    let measured: Vec<&Vec<LivePage>> = runs.iter().filter_map(|r| r.live.as_ref()).collect();
    if !online || measured.len() < runs.len() {
        out.push_str("skipped: the live pages could not be reached (offline?)\n");
        return out;
    }
    out.push_str(&format!(
        "{:<24}{:>10}{:>8}{:>10}{:>8}{:>10}{:>8}\n",
        "page", "nav_tok", "nav_ms", "grep_tok", "grep_ms", "read_tok", "read_ms"
    ));
    for (index, (label, _, _)) in SITES.iter().enumerate() {
        let navigate = median_timed(
            &measured
                .iter()
                .map(|p| p[index].navigate)
                .collect::<Vec<_>>(),
        );
        let grep = median_timed(&measured.iter().map(|p| p[index].grep).collect::<Vec<_>>());
        let read = median_timed(&measured.iter().map(|p| p[index].read).collect::<Vec<_>>());
        out.push_str(&format!(
            "{label:<24}{:>10}{:>8}{:>10}{:>8}{:>10}{:>8}\n",
            navigate.tokens, navigate.ms, grep.tokens, grep.ms, read.tokens, read.ms
        ));
    }
    out
}

/// Takes the per-row median of the rows of several runs, which all have the same labels.
fn median_rows(all: &[Rows]) -> Rows {
    all[0]
        .iter()
        .enumerate()
        .map(|(index, (label, _))| {
            let column: Vec<Measure> = all.iter().map(|rows| rows[index].1).collect();
            (label.clone(), median_measure(&column))
        })
        .collect()
}

/// Collects the value `pick` takes from every run, or the first reason one run has none.
fn all_ok<T: Clone>(
    runs: &[RunResult],
    pick: fn(&RunResult) -> &Result<T, String>,
) -> Result<Vec<T>, String> {
    runs.iter().map(|run| pick(run).clone()).collect()
}

/// Takes the per-row median of the rows `pick` takes from every run, or the first reason there are none.
fn merged_rows(
    runs: &[RunResult],
    pick: fn(&RunResult) -> &Result<Rows, String>,
) -> Result<Rows, String> {
    all_ok(runs, pick).map(|all| median_rows(&all))
}

/// Builds a table section from rows, or a note saying why there are none.
fn rows_section(title: &str, first_column: &str, rows: &Result<Rows, String>) -> String {
    let mut out = format!("{title}\n");
    match rows {
        Ok(rows) => {
            out.push_str(&table_header(first_column));
            for (label, measure) in rows {
                out.push_str(&login_row(label, measure));
            }
        }
        Err(why) => out.push_str(&format!("skipped: {why}\n")),
    }
    out
}

/// A third-party browser MCP server measured on the same tasks as hermit.
#[derive(Debug, Clone, Copy)]
enum Baseline {
    /// `@playwright/mcp`.
    Playwright,
    /// `chrome-devtools-mcp`.
    DevTools,
}

/// Navigation and snapshot measurements of one baseline on one live page.
#[derive(Debug, Clone, Copy, Default)]
struct BaselinePage {
    /// The navigate call.
    navigate: Timed,
    /// The snapshot call.
    snapshot: Timed,
}

/// Everything one run of one baseline produced.
#[derive(Debug, Clone)]
struct BaselineRun {
    /// Login step by step.
    stepwise: Measure,
    /// One entry per live page, `None` when the pages could not be used.
    live: Option<Vec<BaselinePage>>,
    /// The order task step by step, or why it could not be measured.
    form: Result<Measure, String>,
    /// One call each of the tools that have an equivalent, or why they could not be measured.
    tools: Result<Rows, String>,
}

impl Baseline {
    /// Every baseline, in table order.
    const ALL: [Baseline; 2] = [Baseline::Playwright, Baseline::DevTools];

    /// Name and pinned version shown in the tables.
    fn label(self) -> &'static str {
        match self {
            Baseline::Playwright => "playwright-mcp 0.0.88",
            Baseline::DevTools => "chrome-devtools-mcp 1.17.0",
        }
    }

    /// Starts the server with `npx`, headless, with a throwaway profile.
    fn spawn(self) -> McpClient {
        let browser =
            std::env::var("HERMIT_TEST_BROWSER").unwrap_or_else(|_| "/usr/bin/chromium".into());
        let output = scratch_dir().join("playwright-mcp");
        let args: Vec<String> = match self {
            Baseline::Playwright => vec![
                "-y".into(),
                "@playwright/mcp@0.0.88".into(),
                "--headless".into(),
                "--isolated".into(),
                "--executable-path".into(),
                browser,
                "--output-dir".into(),
                output.display().to_string(),
            ],
            Baseline::DevTools => vec![
                "-y".into(),
                "chrome-devtools-mcp@1.17.0".into(),
                "--headless".into(),
                "--isolated".into(),
                "--no-usage-statistics".into(),
                "--executablePath".into(),
                browser,
                "--workspace".into(),
                scratch_dir().display().to_string(),
            ],
        };
        let mut client = McpClient::spawn_command("npx", &args);
        client.initialize();
        client
    }

    /// Name and arguments of the call that opens `url`.
    fn navigate(self, url: &str) -> (&'static str, Value) {
        match self {
            Baseline::Playwright => ("browser_navigate", json!({"url": url})),
            Baseline::DevTools => ("navigate_page", json!({"pageId": 1, "url": url})),
        }
    }

    /// Name and arguments of the call that returns the accessibility snapshot.
    fn snapshot(self) -> (&'static str, Value) {
        match self {
            Baseline::Playwright => ("browser_snapshot", json!({})),
            Baseline::DevTools => ("take_snapshot", json!({"pageId": 1})),
        }
    }

    /// Name and arguments of the call that types `text` into the element `target`.
    fn fill(self, target: &str, text: &str) -> (&'static str, Value) {
        match self {
            Baseline::Playwright => ("browser_type", json!({"target": target, "text": text})),
            Baseline::DevTools => ("fill", json!({"pageId": 1, "uid": target, "value": text})),
        }
    }

    /// Name and arguments of the call that clicks the element `target`.
    fn click(self, target: &str) -> (&'static str, Value) {
        match self {
            Baseline::Playwright => ("browser_click", json!({"target": target})),
            Baseline::DevTools => ("click", json!({"pageId": 1, "uid": target})),
        }
    }

    /// Finds the element id of the first snapshot line containing every needle.
    fn find_target(self, text: &str, needles: &[&str]) -> Option<String> {
        match self {
            Baseline::Playwright => find_ref(text, needles),
            Baseline::DevTools => {
                let line = text
                    .lines()
                    .find(|line| needles.iter().all(|needle| line.contains(needle)))?;
                let start = line.find("uid=")? + 4;
                let id = line[start..].split_whitespace().next()?;
                Some(id.to_string())
            }
        }
    }

    /// Name and arguments of the call that opens `url` in a new tab.
    fn new_tab(self, url: &str) -> (&'static str, Value) {
        match self {
            Baseline::Playwright => ("browser_tabs", json!({"action": "new", "url": url})),
            Baseline::DevTools => ("new_page", json!({"url": url})),
        }
    }

    /// Name and arguments of the call that closes the tab [`Baseline::new_tab`] opened.
    fn close_new_tab(self) -> (&'static str, Value) {
        match self {
            Baseline::Playwright => ("browser_tabs", json!({"action": "close"})),
            Baseline::DevTools => ("close_page", json!({"pageId": 2})),
        }
    }

    /// Name and arguments of the call that returns the snapshot of the tab [`Baseline::new_tab`] opened.
    fn snapshot_new_tab(self) -> (&'static str, Value) {
        match self {
            Baseline::Playwright => ("browser_snapshot", json!({})),
            Baseline::DevTools => ("take_snapshot", json!({"pageId": 2})),
        }
    }

    /// Name and arguments of the call that picks the option `label` of the drop-down `target`.
    fn select_option(self, target: &str, label: &str) -> (&'static str, Value) {
        match self {
            Baseline::Playwright => (
                "browser_select_option",
                json!({"target": target, "values": [label]}),
            ),
            Baseline::DevTools => ("fill", json!({"pageId": 1, "uid": target, "value": label})),
        }
    }

    /// The calls that attach the file at `path` to the file control `target`.
    fn upload(self, target: &str, path: &str) -> Vec<(&'static str, Value)> {
        match self {
            Baseline::Playwright => vec![
                ("browser_click", json!({"target": target})),
                ("browser_file_upload", json!({"paths": [path]})),
            ],
            Baseline::DevTools => vec![(
                "upload_file",
                json!({"pageId": 1, "uid": target, "filePaths": [path]}),
            )],
        }
    }

    /// Name and arguments of the call that lists the console messages of every level.
    fn console(self) -> (&'static str, Value) {
        match self {
            Baseline::Playwright => ("browser_console_messages", json!({"level": "debug"})),
            Baseline::DevTools => ("list_console_messages", json!({"pageId": 1})),
        }
    }

    /// Name and arguments of the call that lists the network requests.
    fn network(self) -> (&'static str, Value) {
        match self {
            Baseline::Playwright => ("browser_network_requests", json!({"static": false})),
            Baseline::DevTools => ("list_network_requests", json!({"pageId": 1})),
        }
    }

    /// Name and arguments of the call that goes back one page.
    fn back(self) -> (&'static str, Value) {
        match self {
            Baseline::Playwright => ("browser_navigate_back", json!({})),
            Baseline::DevTools => ("navigate_page", json!({"pageId": 1, "type": "back"})),
        }
    }

    /// Name and arguments of the call that reloads the page, `None` when the server has none.
    fn reload(self) -> Option<(&'static str, Value)> {
        match self {
            Baseline::Playwright => None,
            Baseline::DevTools => Some(("navigate_page", json!({"pageId": 1, "type": "reload"}))),
        }
    }

    /// Makes one counted call and returns its measurement and reply text.
    fn once(self, client: &mut McpClient, (name, arguments): (&str, Value)) -> (Measure, String) {
        let (measure, reply) = once(client, name, arguments);
        (measure, reply.text)
    }

    /// The order task step by step, as an agent reading targets from the
    /// responses would do it. The end state is checked afterwards.
    fn form(self, client: &mut McpClient, urls: &FormUrls) -> Measure {
        self.call(client, self.navigate("about:blank"));
        let (measure, receipt) = measured(client, |meter| {
            let (name, arguments) = self.navigate(&urls.order);
            let mut page = meter.call(name, arguments).text;
            if self.find_target(&page, &["textbox", "Name"]).is_none() {
                let (name, arguments) = self.snapshot();
                page = meter.call(name, arguments).text;
            }
            let form = FormRefs::find_with(&page, |text, needles| self.find_target(text, needles));
            let mut calls = vec![
                self.fill(&form.name, "Ada"),
                self.fill(&form.mail, "ada@example.org"),
                self.select_option(&form.size, "Large"),
                self.click(&form.news),
                self.click(&form.pro),
            ];
            calls.extend(self.upload(&form.file, &urls.file));
            calls.push(self.click(&form.submit));
            for (name, arguments) in calls {
                meter.call(name, arguments);
            }
            let (name, arguments) = self.new_tab(&urls.receipt);
            let mut receipt = meter.call(name, arguments).text;
            if !receipt.contains(RECEIPT) {
                let (name, arguments) = self.snapshot_new_tab();
                receipt = meter.call(name, arguments).text;
            }
            let (name, arguments) = self.close_new_tab();
            meter.call(name, arguments);
            receipt
        });
        assert!(
            receipt.contains(RECEIPT),
            "{}: receipt not shown:\n{receipt}",
            self.label()
        );
        let check = self.call(client, self.snapshot());
        assert!(
            check.contains("Order placed for Ada"),
            "{}: the order was not placed:\n{check}",
            self.label()
        );
        measure
    }

    /// One call each of the console, network and history tools on `tools.html`,
    /// with the answers checked.
    fn tool_rows(self, client: &mut McpClient) -> Rows {
        let base = base_url();
        self.call(client, self.navigate("about:blank"));
        self.call(client, self.navigate(&format!("{base}/tools.html")));
        let page = self.call(client, self.snapshot());
        for button in ["Warn", "Fail", "Fetch", "Post", "Missing"] {
            let target = self
                .find_target(&page, &["button", button])
                .unwrap_or_else(|| panic!("{}: no {button} button in:\n{page}", self.label()));
            self.call(client, self.click(&target));
        }
        std::thread::sleep(Duration::from_millis(400));
        let mut rows = Rows::new();
        let (measure, console) = self.once(client, self.console());
        assert!(
            console.contains("careful now"),
            "{}: {console}",
            self.label()
        );
        rows.push(("console, all levels".into(), measure));
        let (measure, list) = self.once(client, self.network());
        assert!(list.contains("data.json"), "{}: {list}", self.label());
        rows.push(("network, list".into(), measure));
        self.call(client, self.navigate(&format!("{base}/tools2.html")));
        let (measure, _) = self.once(client, self.back());
        let back = self.call(client, self.snapshot());
        assert!(back.contains("Warn"), "{}: {back}", self.label());
        rows.push(("back".into(), measure));
        if let Some(call) = self.reload() {
            let (measure, _) = self.once(client, call);
            let reloaded = self.call(client, self.snapshot());
            assert!(reloaded.contains("Warn"), "{}: {reloaded}", self.label());
            rows.push(("reload".into(), measure));
        }
        rows
    }

    /// Makes one uncounted call, asserting it succeeded, and returns its text.
    fn call(self, client: &mut McpClient, (name, arguments): (&str, Value)) -> String {
        let reply = client.call_tool(name, arguments);
        assert!(
            !reply.is_error,
            "{}: {name} failed: {}",
            self.label(),
            reply.text
        );
        reply.text
    }

    /// The login step by step, as an agent reading refs from the responses would do it.
    fn login(self, client: &mut McpClient, url: &str) -> Measure {
        self.call(client, self.navigate("about:blank"));
        let started = Instant::now();
        let mut meter = Meter {
            client,
            measure: Measure::default(),
        };
        let (name, arguments) = self.navigate(url);
        let mut page = meter.call(name, arguments).text;
        if self.find_target(&page, &["textbox", "Username"]).is_none() {
            let (name, arguments) = self.snapshot();
            page = meter.call(name, arguments).text;
        }
        let user = self
            .find_target(&page, &["textbox", "Username"])
            .expect("username ref");
        let pass = self
            .find_target(&page, &["textbox", "Password"])
            .expect("password ref");
        let submit = self
            .find_target(&page, &["button", "Log in"])
            .expect("submit ref");
        for (target, text) in [(&user, "alice"), (&pass, "secret")] {
            let (name, arguments) = self.fill(target, text);
            meter.call(name, arguments);
        }
        let (name, arguments) = self.click(&submit);
        if !meter.call(name, arguments).text.contains("Welcome, alice") {
            let (name, arguments) = self.snapshot();
            meter.call(name, arguments);
        }
        let mut measure = meter.measure;
        measure.wall_ms = started.elapsed().as_millis();
        let check = self.call(client, self.snapshot());
        assert!(
            check.contains("Welcome, alice"),
            "{}: login did not succeed:\n{check}",
            self.label()
        );
        measure
    }

    /// Makes one timed call, `None` when the tool reported an error.
    fn timed(client: &mut McpClient, (name, arguments): (&str, Value)) -> Option<Timed> {
        timed(client, name, arguments)
    }

    /// Measures navigate and snapshot on every live page, `None` when any fails.
    fn live_pages(self, client: &mut McpClient) -> Option<Vec<BaselinePage>> {
        SITES
            .iter()
            .map(|(_, url, _)| {
                self.call(client, self.navigate("about:blank"));
                Some(BaselinePage {
                    navigate: Baseline::timed(client, self.navigate(url))?,
                    snapshot: Baseline::timed(client, self.snapshot())?,
                })
            })
            .collect()
    }

    /// One full run with a fresh server: the login, the live pages, the
    /// order task and the per-tool calls. The last two are `Err` with the
    /// reason when a step or a check of the end state fails.
    fn one_run(self, with_live: bool) -> BaselineRun {
        let mut client = self.spawn();
        let url = format!("{}/login.html", base_url());
        let stepwise = self.login(&mut client, &url);
        let live = if with_live {
            self.live_pages(&mut client)
        } else {
            None
        };
        let form = guarded(|| self.form(&mut client, &form_urls()));
        let tools = guarded(|| self.tool_rows(&mut client));
        client.finish();
        BaselineRun {
            stepwise,
            live,
            form,
            tools,
        }
    }

    /// Size in bytes of the server's `tools/list` result.
    fn definitions_bytes(self) -> usize {
        let mut client = self.spawn();
        let reply = client.request("tools/list", json!({}));
        client.finish();
        reply["result"].to_string().len()
    }
}

/// Tells whether `npx` can be run, which the baselines need.
fn npx_available() -> bool {
    Command::new("npx")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Formats one row of the live comparison table.
fn compare_live_row(page: &str, server: &str, navigate: Timed, snapshot: Timed) -> String {
    format!(
        "{page:<24}{server:<28}{:>9}{:>8}{:>10}{:>8}\n",
        navigate.tokens, navigate.ms, snapshot.tokens, snapshot.ms
    )
}

/// Formats one row of the per-tool comparison table.
fn compare_tool_row(tool: &str, server: &str, m: &Measure) -> String {
    format!(
        "{tool:<24}{server:<28}{:>7}{:>10}{:>12}{:>13}{:>14}\n",
        m.calls,
        m.wall_ms,
        m.input_tokens,
        m.output_tokens,
        m.total_tokens()
    )
}

/// Collects the value `pick` takes from every run of a baseline, or the first reason one run has none.
fn baseline_values<T: Clone>(
    runs: &[BaselineRun],
    pick: fn(&BaselineRun) -> &Result<T, String>,
) -> Result<Vec<T>, String> {
    runs.iter().map(|run| pick(run).clone()).collect()
}

/// Builds the comparison section: hermit next to every baseline, or a note
/// saying why the baselines were skipped. A baseline that crashes, or a part
/// of it that fails, is named in a note and left out of the tables.
fn baseline_section(runs: &[RunResult], online: bool) -> String {
    let mut out = String::from(
        "comparison with other browser MCP servers (same steps, tokens = bytes / 3 for all)\n",
    );
    if std::env::var("HERMIT_BENCH_BASELINES").is_ok_and(|value| value == "0") {
        out.push_str("skipped: HERMIT_BENCH_BASELINES=0\n");
        return out;
    }
    if !npx_available() {
        out.push_str("skipped: npx is not installed\n");
        return out;
    }
    let outcomes: Vec<(Baseline, Result<Vec<BaselineRun>, String>)> = Baseline::ALL
        .iter()
        .map(|&b| {
            (
                b,
                guarded(|| (0..RUNS).map(|_| b.one_run(online)).collect::<Vec<_>>()),
            )
        })
        .collect();
    let measured: Vec<(Baseline, &Vec<BaselineRun>)> = outcomes
        .iter()
        .filter_map(|(b, result)| result.as_ref().ok().map(|runs| (*b, runs)))
        .collect();
    for (baseline, outcome) in &outcomes {
        if let Err(why) = outcome {
            out.push_str(&format!("{}: skipped: {why}\n", baseline.label()));
        }
    }
    out.push_str("login step by step\n");
    out.push_str(&table_header("server"));
    out.push_str(&login_row(
        "hermit (B)",
        &median_measure(&runs.iter().map(|r| r.stepwise).collect::<Vec<_>>()),
    ));
    out.push_str(&login_row(
        "hermit (A, one run call)",
        &median_measure(&runs.iter().map(|r| r.batched).collect::<Vec<_>>()),
    ));
    for (baseline, baseline_runs) in &measured {
        out.push_str(&login_row(
            baseline.label(),
            &median_measure(&baseline_runs.iter().map(|r| r.stepwise).collect::<Vec<_>>()),
        ));
    }
    out.push_str("\norder task step by step (text fields, select, checkbox, radio, upload, receipt in a second tab)\n");
    out.push_str(&table_header("server"));
    match merged_rows(runs, |r| &r.form) {
        Ok(rows) => {
            for (label, measure) in &rows {
                let letter = label.split(':').next().unwrap_or_default();
                out.push_str(&login_row(&format!("hermit ({letter})"), measure));
            }
        }
        Err(why) => out.push_str(&format!("hermit: skipped: {why}\n")),
    }
    for (baseline, baseline_runs) in &measured {
        match baseline_values(baseline_runs, |r| &r.form) {
            Ok(all) => out.push_str(&login_row(baseline.label(), &median_measure(&all))),
            Err(why) => out.push_str(&format!("{}: skipped: {why}\n", baseline.label())),
        }
    }
    out.push_str("\nnewer hermit tools that the other servers have an equivalent of (same page, same state)\n");
    out.push_str(&format!(
        "{:<24}{:<28}{:>7}{:>10}{:>12}{:>13}{:>14}\n",
        "tool", "server", "calls", "wall_ms", "in_tokens", "out_tokens", "total_tokens"
    ));
    let baseline_tools: Vec<(Baseline, Result<Rows, String>)> = measured
        .iter()
        .map(|(b, r)| {
            (
                *b,
                baseline_values(r, |run| &run.tools).map(|all| median_rows(&all)),
            )
        })
        .collect();
    for (baseline, result) in &baseline_tools {
        if let Err(why) = result {
            out.push_str(&format!("{}: skipped: {why}\n", baseline.label()));
        }
    }
    match merged_rows(runs, |r| &r.tools) {
        Ok(rows) => {
            for (label, measure) in &rows {
                let equivalents: Vec<(Baseline, &Measure)> = baseline_tools
                    .iter()
                    .filter_map(|(b, result)| {
                        let rows = result.as_ref().ok()?;
                        rows.iter().find(|(l, _)| l == label).map(|(_, m)| (*b, m))
                    })
                    .collect();
                if equivalents.is_empty() {
                    continue;
                }
                out.push_str(&compare_tool_row(label, "hermit", measure));
                for (baseline, other) in equivalents {
                    out.push_str(&compare_tool_row("", baseline.label(), other));
                }
            }
        }
        Err(why) => out.push_str(&format!("hermit: skipped: {why}\n")),
    }
    out.push_str(&format!(
        "\ntool definitions\n{:<28}{:>7}{:>10}\n",
        "server", "bytes", "tokens"
    ));
    for profile in ["full", "run"] {
        let bytes = definitions(profile).to_string().len();
        out.push_str(&format!(
            "{:<28}{bytes:>7}{:>10}\n",
            format!("hermit --tools {profile}"),
            bytes.div_ceil(3)
        ));
    }
    for baseline in Baseline::ALL {
        match guarded(|| baseline.definitions_bytes()) {
            Ok(bytes) => out.push_str(&format!(
                "{:<28}{bytes:>7}{:>10}\n",
                baseline.label(),
                bytes.div_ceil(3)
            )),
            Err(why) => out.push_str(&format!("{}: skipped: {why}\n", baseline.label())),
        }
    }
    out.push_str(
        "\nlive pages: navigate, then a full snapshot (tokens of the response, wall ms)\n",
    );
    let hermit_live: Vec<&Vec<LivePage>> = runs.iter().filter_map(|r| r.live.as_ref()).collect();
    let complete = measured
        .iter()
        .all(|(_, r)| r.iter().all(|run| run.live.is_some()));
    if !online || hermit_live.len() < runs.len() || !complete {
        out.push_str("skipped: the live pages could not be reached (offline?)\n");
        return out;
    }
    out.push_str(&format!(
        "{:<24}{:<28}{:>9}{:>8}{:>10}{:>8}\n",
        "page", "server", "nav_tok", "nav_ms", "snap_tok", "snap_ms"
    ));
    for (index, (page, _, _)) in SITES.iter().enumerate() {
        let pick = |f: &dyn Fn(&LivePage) -> Timed| {
            median_timed(&hermit_live.iter().map(|p| f(&p[index])).collect::<Vec<_>>())
        };
        out.push_str(&compare_live_row(
            page,
            "hermit",
            pick(&|p| p.navigate),
            pick(&|p| p.snapshot),
        ));
        for (baseline, baseline_runs) in &measured {
            let pages: Vec<&BaselinePage> = baseline_runs
                .iter()
                .filter_map(|r| r.live.as_ref().map(|l| &l[index]))
                .collect();
            out.push_str(&compare_live_row(
                "",
                baseline.label(),
                median_timed(&pages.iter().map(|p| p.navigate).collect::<Vec<_>>()),
                median_timed(&pages.iter().map(|p| p.snapshot).collect::<Vec<_>>()),
            ));
        }
    }
    out
}

/// Names the build directory a binary lives in, such as `build/release`.
fn build_dir(binary: &Path) -> String {
    let name = binary
        .parent()
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!("build/{name}")
}

/// Runs the benchmark, prints the table and writes it to `~/.cache/scratch/hermit/bench.txt`.
fn main() {
    let reachable = online();
    let runs: Vec<RunResult> = (0..RUNS).map(|_| one_run(reachable)).collect();
    let cold = median(runs.iter().map(|r| r.cold_start_ms).collect());
    let mut table = format!(
        "hermit-mcp benchmark: median of {RUNS} runs, headless hermit helper, {} build (hermit-mcp from {}, helper from {})\n\n",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        },
        build_dir(&common::mcp_binary()),
        build_dir(&helper_path())
    );
    table.push_str(&login_section(&runs));
    table.push('\n');
    table.push_str(&rows_section(
        "order task (local fixture: text fields, select, checkbox, radio, upload, receipt in a second tab)",
        "mode",
        &merged_rows(&runs, |r| &r.form),
    ));
    table.push('\n');
    table.push_str(&definitions_section());
    table.push('\n');
    table.push_str(&rows_section(
        "newer tools, one call each (local fixtures; tokens of the answer, wall ms)",
        "tool",
        &merged_rows(&runs, |r| &r.tools),
    ));
    table.push('\n');
    table.push_str(&rows_section(
        "session recording (login B with the record tool off and on)",
        "case",
        &merged_rows(&runs, |r| &r.record),
    ));
    table.push('\n');
    table.push_str(&live_section(&runs, reachable));
    table.push_str(&format!(
        "\nhelper cold start to first tool result (fresh profile): {cold} ms\n"
    ));
    table.push('\n');
    table.push_str(&baseline_section(&runs, reachable));
    print!("{table}");
    let _ = std::fs::remove_dir_all(scratch_dir().join("playwright-mcp"));
    let _ = std::fs::remove_file(scratch_dir().join("note.txt"));
    let path = scratch_dir().join("bench.txt");
    std::fs::write(&path, &table).expect("write benchmark table");
    println!("\nwritten to {}", path.display());
}
