//! Benchmark of `hermit-mcp` with the real headless hermit helper, over stdio.
//!
//! It measures: (a) a login done as one batched `run` call, step by step, and
//! step by step with `diff: "none"`; (b) the size of the `tools/list` result
//! of both tool profiles; (c) `navigate`, `grep` and `read` on two live pages;
//! (d) the time from starting the server to the first tool result with a cold
//! helper; (e) the same login step by step, the `tools/list` size and
//! `navigate` plus a snapshot on the live pages through other browser MCP
//! servers ([`Baseline`]), started with `npx` and driving `/usr/bin/chromium`
//! (or `$HERMIT_TEST_BROWSER`), skipped with a note when `npx` is missing.
//! Tokens follow the tool layer's estimate: UTF-8 bytes divided by 3,
//! rounded up, for every server alike. Every number is the median of
//! [`RUNS`] runs. The live part is skipped with a note when the pages cannot
//! be reached. Run it with `make bench`.

#[path = "../tests/common/mod.rs"]
mod common;

use std::net::{TcpStream, ToSocketAddrs};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use common::{McpClient, ToolReply, base_url, helper_path, profile_path, scratch_dir};
use hermit_agent::tools::estimate_tokens;
use serde_json::{Value, json};

/// Number of independent runs the median is taken over.
const RUNS: usize = 3;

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
    /// One entry per live page, `None` when the pages could not be used.
    live: Option<Vec<LivePage>>,
}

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
    let started = Instant::now();
    let mut client = McpClient::spawn(&[
        "--helper".into(),
        helper_path().display().to_string(),
        "--profile".into(),
        profile.display().to_string(),
    ]);
    client.initialize();
    let warmup = client.call_tool("tab_list", json!({}));
    assert!(!warmup.is_error, "{}", warmup.text);
    let cold_start_ms = started.elapsed().as_millis();
    let url = format!("{}/login.html", base_url());
    let batched = batched(&mut client, &url);
    let stepwise = step_by_step(&mut client, &url);
    let stepwise_none = step_by_step_no_diff(&mut client, &url);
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
        live,
    }
}

/// Size in bytes of the `tools/list` result of a tool profile (`full` or `run`).
fn definitions_bytes(profile: &str) -> usize {
    let mut client = McpClient::spawn(&[
        "--tools".into(),
        profile.into(),
        "--cdp".into(),
        "http://127.0.0.1:1".into(),
    ]);
    client.initialize();
    let reply = client.request("tools/list", json!({}));
    assert!(client.finish());
    reply["result"].to_string().len()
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

/// Builds the login section from the medians of the runs.
fn login_section(runs: &[RunResult]) -> String {
    let pick = |f: fn(&RunResult) -> Measure| -> Measure {
        median_measure(&runs.iter().map(f).collect::<Vec<_>>())
    };
    let mut out = String::from("login task (local fixture)\n");
    out.push_str(&format!(
        "{:<28}{:>7}{:>10}{:>12}{:>13}{:>14}\n",
        "mode", "calls", "wall_ms", "in_tokens", "out_tokens", "total_tokens"
    ));
    out.push_str(&login_row("A: one run call", &pick(|r| r.batched)));
    out.push_str(&login_row("B: step by step", &pick(|r| r.stepwise)));
    out.push_str(&login_row(
        "C: step by step, diff none",
        &pick(|r| r.stepwise_none),
    ));
    out
}

/// Builds the tool-definition section for both profiles.
fn definitions_section() -> String {
    let mut out = String::from("tool definitions (tools/list result, tokens = bytes / 3)\n");
    out.push_str(&format!(
        "{:<28}{:>7}{:>10}\n",
        "profile", "bytes", "tokens"
    ));
    for profile in ["full", "run"] {
        let bytes = definitions_bytes(profile);
        out.push_str(&format!(
            "{:<28}{:>7}{:>10}\n",
            format!("--tools {profile}"),
            bytes,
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

    /// One full run with a fresh server: the login, then the live pages.
    fn one_run(self, with_live: bool) -> BaselineRun {
        let mut client = self.spawn();
        let url = format!("{}/login.html", base_url());
        let stepwise = self.login(&mut client, &url);
        let live = if with_live {
            self.live_pages(&mut client)
        } else {
            None
        };
        client.finish();
        BaselineRun { stepwise, live }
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

/// Builds the comparison section: hermit next to every baseline, or a note
/// saying why the baselines were skipped.
fn baseline_section(runs: &[RunResult], online: bool) -> String {
    let mut out = String::from(
        "comparison with other browser MCP servers (same steps, tokens = bytes / 3 for all)\n",
    );
    if !npx_available() {
        out.push_str("skipped: npx is not installed\n");
        return out;
    }
    let measured: Vec<(Baseline, Vec<BaselineRun>)> = Baseline::ALL
        .iter()
        .map(|&b| (b, (0..RUNS).map(|_| b.one_run(online)).collect()))
        .collect();
    out.push_str(&format!(
        "login step by step\n{:<28}{:>7}{:>10}{:>12}{:>13}{:>14}\n",
        "server", "calls", "wall_ms", "in_tokens", "out_tokens", "total_tokens"
    ));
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
    out.push_str(&format!(
        "\ntool definitions\n{:<28}{:>7}{:>10}\n",
        "server", "bytes", "tokens"
    ));
    for (label, bytes) in [
        ("hermit --tools full", definitions_bytes("full")),
        ("hermit --tools run", definitions_bytes("run")),
    ]
    .into_iter()
    .chain(
        Baseline::ALL
            .iter()
            .map(|b| (b.label(), b.definitions_bytes())),
    ) {
        out.push_str(&format!("{label:<28}{bytes:>7}{:>10}\n", bytes.div_ceil(3)));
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

/// Runs the benchmark, prints the table and writes it to `~/.cache/scratch/hermit/bench.txt`.
fn main() {
    let reachable = online();
    let runs: Vec<RunResult> = (0..RUNS).map(|_| one_run(reachable)).collect();
    let cold = median(runs.iter().map(|r| r.cold_start_ms).collect());
    let mut table = format!(
        "hermit-mcp benchmark: median of {RUNS} runs, headless hermit helper, {} build\n\n",
        if cfg!(debug_assertions) {
            "debug"
        } else {
            "release"
        }
    );
    table.push_str(&login_section(&runs));
    table.push('\n');
    table.push_str(&definitions_section());
    table.push('\n');
    table.push_str(&live_section(&runs, reachable));
    table.push_str(&format!(
        "\nhelper cold start to first tool result (fresh profile): {cold} ms\n"
    ));
    table.push('\n');
    table.push_str(&baseline_section(&runs, reachable));
    print!("{table}");
    let _ = std::fs::remove_dir_all(scratch_dir().join("playwright-mcp"));
    let path = scratch_dir().join("bench.txt");
    std::fs::write(&path, &table).expect("write benchmark table");
    println!("\nwritten to {}", path.display());
}
