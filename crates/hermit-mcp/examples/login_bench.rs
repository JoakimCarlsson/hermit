//! Login benchmark: the same form task done with one batched `run` call and
//! with one MCP call per action, measured through a real `hermit-mcp` over
//! stdio with the real hermit helper (headless).
//!
//! Tokens follow the tool layer's estimate: UTF-8 bytes divided by 3, rounded
//! up. Input tokens are the tool name plus serialized arguments of each call;
//! output tokens are the response texts. Run it with `make bench-login`.

#[path = "../tests/common/mod.rs"]
mod common;

use std::time::Instant;

use common::{McpClient, ToolReply, base_url, helper_path, profile_path, scratch_dir};
use hermit_agent::tools::estimate_tokens;
use serde_json::json;

/// Number of independent runs the median is taken over.
const RUNS: usize = 3;

/// Measurements of one way of doing the task.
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

/// Counts calls and tokens of the calls made through it.
struct Meter<'a> {
    /// The client the calls go through.
    client: &'a mut McpClient,
    /// What was measured so far.
    measure: Measure,
}

impl Meter<'_> {
    /// Makes one counted tool call.
    fn call(&mut self, name: &str, arguments: serde_json::Value) -> ToolReply {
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

/// Navigates to a blank page, uncounted, so both modes start from fresh page state.
fn reset(client: &mut McpClient) {
    let reply = client.call_tool("navigate", json!({"url": "about:blank"}));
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

/// One full run: a fresh `hermit-mcp` with its own helper, both modes in turn.
fn one_run() -> (Measure, Measure) {
    let profile = profile_path("bench");
    let mut client = McpClient::spawn(&[
        "--helper".into(),
        helper_path().display().to_string(),
        "--profile".into(),
        profile.display().to_string(),
    ]);
    client.initialize();
    let warmup = client.call_tool("tab_list", json!({}));
    assert!(!warmup.is_error, "{}", warmup.text);
    let url = format!("{}/login.html", base_url());
    let a = batched(&mut client, &url);
    let b = step_by_step(&mut client, &url);
    assert!(client.finish(), "hermit-mcp did not exit on EOF");
    let _ = std::fs::remove_dir_all(&profile);
    (a, b)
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

/// Formats one table row.
fn row(label: &str, m: &Measure) -> String {
    format!(
        "{label:<24}{:>7}{:>10}{:>12}{:>13}{:>14}\n",
        m.calls,
        m.wall_ms,
        m.input_tokens,
        m.output_tokens,
        m.total_tokens()
    )
}

/// Runs the benchmark, prints the table and writes it to `~/.cache/scratch/hermit/login-bench.txt`.
fn main() {
    let mut a_runs = Vec::new();
    let mut b_runs = Vec::new();
    for _ in 0..RUNS {
        let (a, b) = one_run();
        a_runs.push(a);
        b_runs.push(b);
    }
    let header = format!(
        "{:<24}{:>7}{:>10}{:>12}{:>13}{:>14}\n",
        "mode", "calls", "wall_ms", "in_tokens", "out_tokens", "total_tokens"
    );
    let mut table = format!("login benchmark: median of {RUNS} runs, headless hermit helper\n\n");
    table.push_str(&header);
    table.push_str(&row("A: one run call", &median_measure(&a_runs)));
    table.push_str(&row("B: step by step", &median_measure(&b_runs)));
    table.push_str("\nindividual runs\n");
    table.push_str(&header);
    for (i, (a, b)) in a_runs.iter().zip(&b_runs).enumerate() {
        table.push_str(&row(&format!("run {} A", i + 1), a));
        table.push_str(&row(&format!("run {} B", i + 1), b));
    }
    print!("{table}");
    let path = scratch_dir().join("login-bench.txt");
    std::fs::write(&path, &table).expect("write benchmark table");
    println!("\nwritten to {}", path.display());
}
