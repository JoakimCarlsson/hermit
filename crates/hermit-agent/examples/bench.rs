//! Measurements of the tool layer: size of the tool definitions, size of the
//! `navigate` response for real pages, and per-tool latency on the login
//! fixture.
//!
//! Run with `cargo run -p hermit-agent --example bench -- defs`,
//! `-- pages [URL...]` or `-- latency [RUNS]`. A headless `/usr/bin/chromium`
//! is launched with a profile under `~/.cache/scratch/hermit`
//! (`HERMIT_TEST_BROWSER` overrides the binary, `HERMIT_TEST_CDP` attaches to
//! a running browser). Tokens are UTF-8 bytes divided by 3, rounded up.

#[path = "../tests/common/mod.rs"]
mod common;

use std::time::Instant;

use common::{Env, ref_in};
use hermit_agent::definitions::Profile;
use hermit_agent::{ToolOptions, ToolSet};
use serde_json::{Value, json};

/// Pages measured by `pages` when none are given.
const DEFAULT_PAGES: &[&str] = &[
    "https://news.ycombinator.com",
    "https://en.wikipedia.org/wiki/Rust_(programming_language)",
];

/// The tools that existed before the profiles and the new tools, for
/// comparing definition sizes like for like.
const ORIGINAL_TOOLS: &[&str] = &[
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

/// Prints the size of a list of tool definitions as an MCP listing carries them.
fn print_size(label: &str, defs: &[hermit_agent::ToolDef]) {
    let json = serde_json::to_string(
        &defs
            .iter()
            .map(|d| json!({"name": d.name, "description": d.description, "inputSchema": d.input_schema}))
            .collect::<Vec<_>>(),
    )
    .expect("definitions serialize");
    println!(
        "{label:<14} {:>2} tools, {} bytes, ~{} tokens",
        defs.len(),
        json.len(),
        json.len() / 3
    );
}

/// Prints the estimated token size of the tool definitions of each profile.
fn defs() {
    let full = ToolSet::definitions_for(Profile::Full);
    print_size("full", &full);
    let original: Vec<_> = full
        .into_iter()
        .filter(|d| ORIGINAL_TOOLS.contains(&d.name.as_str()))
        .collect();
    print_size("full (original)", &original);
    print_size("run", &ToolSet::definitions_for(Profile::Run));
}

/// Prints the interactive `navigate` response size of each URL.
///
/// # Panics
/// Panics when the browser cannot be reached or navigation fails.
async fn pages(urls: &[String]) {
    let env = Env::new().await;
    let dump = std::path::PathBuf::from(std::env::var("HOME").expect("HOME is set"))
        .join(".cache/scratch/hermit/bench-pages");
    std::fs::create_dir_all(&dump).expect("create dump dir");
    let options = ToolOptions {
        output_dir: Some(dump.clone()),
        ..ToolOptions::default()
    };
    let tools = ToolSet::from_browser(env.browser.clone(), options);
    for (i, url) in urls.iter().enumerate() {
        let r = tools
            .call("navigate", json!({"url": url}))
            .await
            .expect("navigate");
        std::fs::write(dump.join(format!("page-{i}.txt")), &r.text).expect("write dump");
        println!(
            "{url}: {} lines, ~{} tokens",
            r.text.lines().count(),
            r.tokens
        );
    }
    env.close().await;
}

/// Median of a list of millisecond measurements.
fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    v[v.len() / 2]
}

/// Measures one tool call in milliseconds.
///
/// # Panics
/// Panics when the call fails.
async fn timed(tools: &ToolSet, name: &str, args: Value) -> f64 {
    let start = Instant::now();
    tools.call(name, args).await.expect(name);
    start.elapsed().as_secs_f64() * 1000.0
}

/// Prints the median latency of each tool on the login fixture.
///
/// # Panics
/// Panics when the browser cannot be reached or a call fails.
async fn latency(runs: usize) {
    let env = Env::new().await;
    let tools = ToolSet::from_browser(env.browser.clone(), ToolOptions::default());
    let url = env.url("login.html");
    let names = [
        "navigate", "snapshot", "fill", "type", "hover", "scroll", "press", "click", "wait_for",
    ];
    let mut samples: Vec<Vec<f64>> = vec![Vec::new(); names.len()];
    for _ in 0..runs {
        samples[0].push(timed(&tools, "navigate", json!({"url": url})).await);
        let start = Instant::now();
        let snap = tools.call("snapshot", json!({})).await.expect("snapshot");
        samples[1].push(start.elapsed().as_secs_f64() * 1000.0);
        let user = ref_in(&snap.text, "textbox \"Username\"");
        let submit = ref_in(&snap.text, "button \"Log in\"");
        samples[2].push(timed(&tools, "fill", json!({"ref": user, "text": "alice"})).await);
        samples[3].push(timed(&tools, "type", json!({"ref": user, "text": "x"})).await);
        samples[4].push(timed(&tools, "hover", json!({"ref": submit})).await);
        samples[5].push(timed(&tools, "scroll", json!({"direction": "down"})).await);
        samples[6].push(timed(&tools, "press", json!({"key": "Tab"})).await);
        samples[7].push(timed(&tools, "click", json!({"ref": submit})).await);
        samples[8].push(timed(&tools, "wait_for", json!({"text": "Sign in"})).await);
    }
    println!("median latency over {runs} runs (ms)");
    for (name, s) in names.iter().zip(samples) {
        println!("{name:<10} {:>7.1}", median(s));
    }
    env.close().await;
}

/// Entry point: `defs`, `pages [URL...]` or `latency [RUNS]`.
#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("defs") => defs(),
        Some("pages") => {
            let urls: Vec<String> = if args.len() > 1 {
                args[1..].to_vec()
            } else {
                DEFAULT_PAGES.iter().map(|s| s.to_string()).collect()
            };
            pages(&urls).await;
        }
        Some("latency") => {
            let runs = args.get(1).and_then(|r| r.parse().ok()).unwrap_or(9);
            latency(runs).await;
        }
        _ => eprintln!("usage: bench defs | pages [URL...] | latency [RUNS]"),
    }
}
