//! The origin restriction and the `record` tool of an agent session.

mod common;

use std::fs;

use common::{Env, ref_in, scratch_dir};
use hermit_agent::{Caller, ToolOptions, ToolSet};
use serde_json::json;

/// Navigation to an address that is not allowed fails with the refusal, local
/// addresses still open; and a recorded session keeps steps without the
/// password typed into a secret field.
#[tokio::test(flavor = "multi_thread")]
async fn restricted_navigation_and_session_recording() {
    let env = Env::new().await;
    let root = scratch_dir().join(format!("recordings-{}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let tools = ToolSet::connect_with(
        env.endpoint(),
        ToolOptions {
            recordings_dir: Some(root.clone()),
            ..ToolOptions::default()
        },
    )
    .await
    .unwrap();
    tools.set_origins(true, vec!["allowed.test".to_string()]);
    tools
        .call("tab_open", json!({"url": env.url("login.html")}))
        .await
        .unwrap();
    let refused = tools
        .call("navigate", json!({"url": "https://blocked.example/"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refused.contains("not an origin agents may open"),
        "{refused}"
    );

    let caller = Caller {
        session: "s1".into(),
        name: "Login Agent".into(),
    };
    let started = tools
        .run_as(&caller, "record", json!({"action": "start"}))
        .await;
    assert!(started.ok, "{}", started.text);
    let snap = tools.run_as(&caller, "snapshot", json!({})).await;
    let step = snap.step.expect("a step of the recorded session");
    assert_eq!(step.index, 1);
    let pass = ref_in(&snap.text, "textbox \"Password\"");
    let typed = tools
        .run_as(&caller, "fill", json!({"ref": pass, "text": "hunter2"}))
        .await;
    assert!(typed.step.is_some_and(|s| !s.arguments.contains("hunter2")));
    let stopped = tools
        .run_as(&caller, "record", json!({"action": "stop"}))
        .await;
    assert!(
        stopped.ok && stopped.text.contains("2 steps"),
        "{}",
        stopped.text
    );
    let folder = fs::read_dir(&root).unwrap().next().unwrap().unwrap().path();
    let steps = fs::read_to_string(folder.join("steps.json")).unwrap();
    assert!(!steps.contains("hunter2"));
    assert!(folder.join("summary.md").exists());
    let _ = fs::remove_dir_all(&root);
    env.close().await;
}
