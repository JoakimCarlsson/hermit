//! End-to-end tests of the stdio transport against a real browser.

mod common;

use common::{
    Chromium, McpClient, base_url, helper_path, login_script, process_alive, profile_path,
};
use serde_json::json;

/// Runs initialize, tools/list and the one-call login against the client's browser.
fn exercise_login(client: &mut McpClient) {
    let init = client.initialize();
    assert_eq!(init["serverInfo"]["name"], "hermit-mcp");
    assert!(init["capabilities"]["tools"].is_object());

    let listed = client.request("tools/list", json!({}));
    let tools = listed["result"]["tools"].as_array().expect("tools array");
    let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    for expected in ["snapshot", "navigate", "click", "fill", "run", "screenshot"] {
        assert!(names.contains(&expected), "missing {expected} in {names:?}");
    }
    assert!(tools.iter().all(|t| t["inputSchema"]["type"] == "object"));

    let url = format!("{}/login.html", base_url());
    let reply = client.call_tool("run", json!({"script": login_script(&url)}));
    assert!(!reply.is_error, "{}", reply.text);
    assert!(reply.text.contains("Welcome, alice"), "{}", reply.text);
    assert!(!reply.text.contains("error:"), "{}", reply.text);

    let shot = client.call_tool("screenshot", json!({}));
    assert!(!shot.is_error, "{}", shot.text);
    assert_eq!(shot.images, 1);

    let missing = client.call_tool("click", json!({"ref": "e999"}));
    assert!(missing.is_error, "{}", missing.text);
}

/// Attaching with `--cdp` to a Chromium started by the test completes a login.
#[test]
fn login_over_cdp_attach() {
    let chromium = Chromium::start();
    let mut client = McpClient::spawn(&["--cdp".into(), chromium.endpoint.clone()]);
    exercise_login(&mut client);
    assert!(client.finish(), "server exits on stdin EOF");
}

/// The server starts the real hermit helper itself and completes a login.
#[test]
fn login_with_hermit_helper() {
    let profile = profile_path("helper");
    let mut client = McpClient::spawn(&[
        "--helper".into(),
        helper_path().display().to_string(),
        "--no-adblock".into(),
        "--profile".into(),
        profile.display().to_string(),
    ]);
    exercise_login(&mut client);
    assert!(client.finish(), "server exits on stdin EOF");
    let needle = profile.display().to_string();
    assert!(!process_alive(&needle), "helper left running");
    let _ = std::fs::remove_dir_all(&profile);
}

/// Without a browser configured, `initialize` and `tools/list` need none, and a
/// tool call reports the failure as a tool error.
#[test]
fn unreachable_cdp_is_a_tool_error() {
    let mut client = McpClient::spawn(&["--cdp".into(), "http://127.0.0.1:1".into()]);
    client.initialize();
    let reply = client.call_tool("tab_list", json!({}));
    assert!(reply.is_error);
    assert!(reply.text.contains("cannot connect"), "{}", reply.text);
    assert!(client.finish());
}

/// Finds the ref (`eN`) of the first line of `text` containing every needle.
fn find_ref(text: &str, needles: &[&str]) -> String {
    let line = text
        .lines()
        .find(|line| needles.iter().all(|needle| line.contains(needle)))
        .unwrap_or_else(|| panic!("no line with {needles:?} in:\n{text}"));
    let start = line.find("[ref=").expect("line has a ref") + 5;
    let end = line[start..].find(']').expect("ref closes") + start;
    line[start..end].to_string()
}

/// Tool calls written in one burst run strictly in order: refs learned by a
/// pipelined `navigate` are valid for the actions queued behind it.
#[test]
fn pipelined_tool_calls_run_in_order() {
    let chromium = Chromium::start();
    let mut client = McpClient::spawn(&["--cdp".into(), chromium.endpoint.clone()]);
    client.initialize();
    let url = format!("{}/login.html", base_url());
    let probe = client.call_tool("navigate", json!({"url": url}));
    let user = find_ref(&probe.text, &["textbox", "Username"]);
    let pass = find_ref(&probe.text, &["textbox", "Password"]);
    let submit = find_ref(&probe.text, &["button", "Log in"]);
    client.call_tool("navigate", json!({"url": "about:blank"}));

    let replies = client.pipeline_tools(&[
        ("navigate", json!({"url": url})),
        ("fill", json!({"ref": user, "text": "alice"})),
        ("fill", json!({"ref": pass, "text": "secret"})),
        ("click", json!({"ref": submit})),
        ("snapshot", json!({})),
    ]);
    for reply in &replies {
        assert!(!reply.is_error, "{}", reply.text);
    }
    assert!(
        replies[4].text.contains("Welcome, alice"),
        "{}",
        replies[4].text
    );
    assert!(client.finish());
}

/// Names of the tools `tools/list` returns.
fn listed_names(client: &mut McpClient) -> Vec<String> {
    let listed = client.request("tools/list", json!({}));
    listed["result"]["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .filter_map(|t| t["name"].as_str().map(String::from))
        .collect()
}

/// `--tools run` lists only `run` and `read_output`, `--tools full` (the default) lists every tool.
#[test]
fn tools_profile_selects_the_listing() {
    let mut run = McpClient::spawn(&[
        "--tools".into(),
        "run".into(),
        "--cdp".into(),
        "http://127.0.0.1:1".into(),
    ]);
    run.initialize();
    assert_eq!(listed_names(&mut run), ["run", "read_output"]);
    assert!(run.finish());
    let mut full = McpClient::spawn(&["--cdp".into(), "http://127.0.0.1:1".into()]);
    full.initialize();
    let names = listed_names(&mut full);
    for expected in [
        "snapshot", "grep", "read", "evaluate", "upload", "pdf", "drag", "run",
    ] {
        assert!(names.iter().any(|n| n == expected), "missing {expected}");
    }
    assert!(names.len() > 20, "{names:?}");
    assert!(full.finish());
}

/// With the `run` profile every tool is still callable, and a bad profile is a usage error.
#[test]
fn run_profile_keeps_every_tool_callable() {
    let chromium = Chromium::start();
    let mut client = McpClient::spawn(&[
        "--tools".into(),
        "run".into(),
        "--cdp".into(),
        chromium.endpoint.clone(),
    ]);
    client.initialize();
    let reply = client.call_tool("tab_list", json!({}));
    assert!(!reply.is_error, "{}", reply.text);
    assert!(client.finish());
    let status = std::process::Command::new(common::mcp_binary())
        .args(["--tools", "nope"])
        .output()
        .expect("run hermit-mcp")
        .status;
    assert_eq!(status.code(), Some(2));
}
