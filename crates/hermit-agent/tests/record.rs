//! Session recording: the files of a short session, secret redaction, the
//! off switch and the replay page.

mod common;

use std::fs;
use std::path::PathBuf;

use common::{Env, ref_in, scratch_dir};
use hermit_agent::{ToolOptions, ToolSet, write_replay};
use serde_json::{Value, json};

/// A fresh recording directory below the scratch directory, named after the
/// test and the process; nothing is created.
fn recording_dir(test: &str) -> PathBuf {
    let dir = scratch_dir().join(format!("record-{test}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    dir
}

/// The steps of a recording, one JSON value per line.
fn steps(dir: &std::path::Path) -> Vec<Value> {
    fs::read_to_string(dir.join("steps.jsonl"))
        .expect("steps.jsonl")
        .lines()
        .map(|line| serde_json::from_str(line).expect("json line"))
        .collect()
}

/// A short login session leaves steps and screenshots, hides the password
/// and its echo, and replays into one page.
#[tokio::test(flavor = "multi_thread")]
async fn session_is_recorded_and_redacted() {
    let env = Env::new().await;
    let dir = recording_dir("session");
    let tools = ToolSet::connect_with(
        env.endpoint(),
        ToolOptions {
            record_dir: Some(dir.clone()),
            ..ToolOptions::default()
        },
    )
    .await
    .unwrap();
    tools
        .call("tab_open", json!({"url": env.url("login.html")}))
        .await
        .unwrap();
    let snap = tools.call("snapshot", json!({})).await.unwrap();
    let user = ref_in(&snap.text, "textbox \"Username\"");
    let pass = ref_in(&snap.text, "textbox \"Password\"");
    tools
        .call("fill", json!({"ref": user, "text": "alice"}))
        .await
        .unwrap();
    tools
        .call("fill", json!({"ref": pass, "text": "hunter2"}))
        .await
        .unwrap();
    tools
        .call(
            "evaluate",
            json!({"expression": "1", "api_token": "tok-123"}),
        )
        .await
        .ok();
    tools.call("tab_list", json!({})).await.unwrap();

    let recorded = steps(&dir);
    assert_eq!(recorded.len(), 6);
    for (i, step) in recorded.iter().enumerate() {
        assert_eq!(step["seq"], i + 1);
        assert!(step["ts"].as_str().unwrap().ends_with('Z'));
        assert!(step["ms"].is_u64());
    }
    assert_eq!(recorded[0]["tool"], "tab_open");
    assert_eq!(recorded[0]["ok"], true);
    assert_eq!(recorded[0]["title"], "Login");
    assert!(recorded[0]["url"].as_str().unwrap().ends_with("login.html"));
    let shot = fs::read(dir.join(recorded[0]["screenshot"].as_str().unwrap())).unwrap();
    assert_eq!(&shot[..4], b"\x89PNG");
    assert!(recorded[5]["screenshot"].is_null());
    assert_eq!(recorded[2]["args"]["text"], "alice");
    assert_eq!(recorded[3]["args"]["text"], "[redacted]");
    assert_eq!(recorded[4]["args"]["api_token"], "[redacted]");
    let raw = fs::read_to_string(dir.join("steps.jsonl")).unwrap();
    assert!(!raw.contains("hunter2"), "{raw}");
    assert!(!raw.contains("tok-123"), "{raw}");

    let page = write_replay(&dir).unwrap();
    let html = fs::read_to_string(page).unwrap();
    assert!(html.contains("tab_open") && html.contains("0001.png"));
    assert!(!html.contains("hunter2"));
    assert!(!html.contains("src=\"http"));
    let _ = fs::remove_dir_all(&dir);
    env.close().await;
}

/// Without a recording directory nothing is written.
#[tokio::test(flavor = "multi_thread")]
async fn recording_is_off_by_default() {
    let env = Env::at("login.html").await;
    let dir = recording_dir("off");
    let tools = ToolSet::connect(env.endpoint()).await.unwrap();
    tools.call("snapshot", json!({})).await.unwrap();
    assert!(!dir.exists());
    env.close().await;
}

/// A recording that cannot be written never fails the call.
#[tokio::test(flavor = "multi_thread")]
async fn recording_failure_does_not_fail_the_call() {
    let env = Env::at("login.html").await;
    let blocker = recording_dir("blocked");
    fs::create_dir_all(blocker.parent().unwrap()).unwrap();
    fs::write(&blocker, "a file, not a directory").unwrap();
    let tools = ToolSet::connect_with(
        env.endpoint(),
        ToolOptions {
            record_dir: Some(blocker.join("session")),
            ..ToolOptions::default()
        },
    )
    .await
    .unwrap();
    assert!(tools.call("snapshot", json!({})).await.is_ok());
    let _ = fs::remove_file(&blocker);
    env.close().await;
}

/// The replay page embeds the steps without letting their text close the
/// script element, and fails clearly without steps.
#[test]
fn replay_escapes_markup() {
    let dir = recording_dir("replay");
    assert!(write_replay(&dir).is_err());
    fs::create_dir_all(&dir).unwrap();
    let line = json!({
        "seq": 1, "ts": "2026-01-01T00:00:00.000Z", "tool": "read", "args": {},
        "ms": 3, "ok": true, "result": "</script><b>x", "url": null, "title": null,
        "screenshot": null,
    });
    fs::write(dir.join("steps.jsonl"), format!("{line}\nnot json\n")).unwrap();
    let html = fs::read_to_string(write_replay(&dir).unwrap()).unwrap();
    assert!(html.contains("\\u003c/script>\\u003cb>x"));
    assert_eq!(html.matches("</script>").count(), 2);
    let _ = fs::remove_dir_all(&dir);
}
