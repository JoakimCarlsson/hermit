//! Downloads land in the configured directory and responses name the file.
//!
//! These tests live in their own binary (and so their own browser): the
//! download directory is a browser-wide setting.

mod common;

use common::{Env, ref_in, scratch_dir};
use hermit_agent::{ToolOptions, ToolSet};
use serde_json::json;
use tokio::sync::Mutex;

/// Serialises the tests: the browser's download directory is global.
static SERIAL: Mutex<()> = Mutex::const_new(());

/// A click that downloads a file reports its final path, a second download
/// of the same name gets a unique name, and the file has the served bytes.
#[tokio::test(flavor = "multi_thread")]
async fn download_is_reported_with_its_path() {
    let _serial = SERIAL.lock().await;
    let env = Env::new().await;
    let dir = scratch_dir().join(format!("downloads-{}", std::process::id()));
    let options = ToolOptions {
        download_dir: Some(dir.clone()),
        ..ToolOptions::default()
    };
    let tools = ToolSet::connect_with(env.endpoint(), options)
        .await
        .unwrap();
    let dir = hermit_agent::downloads::canonical(&dir).unwrap();
    tools
        .call("navigate", json!({"url": env.url("download.html")}))
        .await
        .unwrap();
    let snap = tools.call("snapshot", json!({})).await.unwrap();
    let first = ref_in(&snap.text, "link \"Get report\"");
    let r = tools.call("click", json!({"ref": first})).await.unwrap();
    let want = dir.join("report.txt");
    assert!(
        r.text.contains(&format!("download: {}", want.display())),
        "{}",
        r.text
    );
    assert_eq!(
        std::fs::read_to_string(&want).unwrap(),
        "hermit download fixture\n"
    );
    let second = ref_in(&snap.text, "link \"Get report again\"");
    let r = tools
        .call("click", json!({"ref": second, "diff": "summary"}))
        .await
        .unwrap();
    let want = dir.join("report (1).txt");
    assert!(
        r.text.contains(&format!("; download: {}", want.display())),
        "{}",
        r.text
    );
    let quiet = tools.call("hover", json!({"ref": first})).await.unwrap();
    assert!(!quiet.text.contains("download:"), "{}", quiet.text);
    assert_eq!(tools.browser().downloads().len(), 2);
    assert_eq!(tools.browser().download_dir(), dir);
    let pdf = tools.call("pdf", json!({})).await.unwrap();
    let pdf_prefix = format!("ok: saved PDF to {}", dir.join("page-").display());
    assert!(pdf.text.contains(&pdf_prefix), "{}", pdf.text);
    let _ = std::fs::remove_dir_all(&dir);
    env.close().await;
}

/// The sandbox lists completed downloads.
#[tokio::test(flavor = "multi_thread")]
async fn sandbox_lists_downloads() {
    let _serial = SERIAL.lock().await;
    let env = Env::new().await;
    let dir = scratch_dir().join(format!("downloads-sandbox-{}", std::process::id()));
    env.browser.set_download_dir(&dir).await.unwrap();
    let script = format!(
        r#"
        await page.navigate("{}");
        const link = await page.find({{ role: "link", name: "Get report" }});
        await page.click(link);
        await page.waitFor({{ text: "Download" }});
        for (let i = 0; i < 100 && (await page.downloads()).length === 0; i++) {{
          await page.evaluate("new Promise(r => setTimeout(r, 50))");
        }}
        return await page.downloads();
        "#,
        env.url("download.html")
    );
    let out = hermit_agent::run(&env.browser, &script, hermit_agent::RunOptions::default())
        .await
        .unwrap();
    assert_eq!(out.error, None, "{out:?}");
    let listed = out.value.unwrap();
    let path = listed[0].as_str().unwrap().to_string();
    assert!(
        std::path::Path::new(&path).file_name() == Some("report.txt".as_ref()),
        "{listed}"
    );
    assert!(std::fs::read_to_string(&path).unwrap().contains("fixture"));
    let _ = std::fs::remove_dir_all(&dir);
    env.close().await;
}
