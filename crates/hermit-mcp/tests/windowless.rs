//! Tabs of a headless helper are windowless: opening one never adds a desktop window.

mod common;

use std::process::Command;

use common::{base_url, helper_path, profile_path};
use hermit_agent::Browser;
use hermit_engine::launcher::{Helper, HelperOptions, Mode};

/// Returns the ids of the top-level X windows that belong to process `pid`,
/// or `None` when there is no X display or `xprop` is not installed.
fn x_windows_of(pid: u32) -> Option<Vec<String>> {
    std::env::var_os("DISPLAY")?;
    let listed = Command::new("xprop")
        .args(["-root", "_NET_CLIENT_LIST"])
        .output()
        .ok()?;
    if !listed.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&listed.stdout).into_owned();
    let ids = text.split('#').nth(1).unwrap_or_default();
    let mut owned = Vec::new();
    for id in ids.split(',').map(str::trim).filter(|id| !id.is_empty()) {
        let props = Command::new("xprop")
            .args(["-id", id, "_NET_WM_PID"])
            .output()
            .ok()?;
        let line = String::from_utf8_lossy(&props.stdout).into_owned();
        if line.trim().ends_with(&format!("= {pid}")) {
            owned.push(id.to_string());
        }
    }
    Some(owned)
}

/// A tab opened through a headless helper is a second page target that can be
/// navigated, screenshotted and closed, and no desktop window appears for it.
#[test]
fn opened_tabs_get_no_desktop_window() {
    let profile = profile_path("windowless");
    let helper = Helper::spawn(HelperOptions {
        mode: Mode::Headless,
        profile_dir: Some(profile.clone()),
        helper_path: Some(helper_path()),
        adblock: false,
        ..HelperOptions::default()
    })
    .expect("start the helper");
    let runtime = tokio::runtime::Runtime::new().expect("runtime");
    let endpoint = helper.cdp_endpoint().to_string();
    let url = format!("{}/login.html", base_url());
    let before = x_windows_of(helper.pid());
    if before.is_none() {
        println!("no X display or no xprop: the window count is not checked");
    }
    let outcome = runtime.block_on(async {
        let browser = Browser::connect(&endpoint).await?;
        let first = browser.all_tabs().await?.len();
        let (page, _) = browser.open(&url).await?;
        let (second, _) = browser.open("about:blank").await?;
        let tabs = browser.all_tabs().await?;
        let shot = page.screenshot(false).await?;
        browser.close(second.id()).await?;
        let remaining = browser.all_tabs().await?.len();
        Ok::<_, hermit_agent::Error>((first, tabs, shot.len(), remaining, page.id().to_string()))
    });
    let (first, tabs, shot_bytes, remaining, opened) = outcome.expect("tab round trip");
    assert_eq!(first, 1, "the helper starts with one tab");
    assert_eq!(tabs.len(), 3, "{tabs:?}");
    assert!(tabs.iter().any(|tab| tab.id == opened && tab.url == url));
    assert!(shot_bytes > 100, "the new tab renders a screenshot");
    assert_eq!(remaining, 2, "closing a tab removes its target");
    let after = x_windows_of(helper.pid());
    assert_eq!(after, before, "tabs must not create desktop windows");
    helper.shutdown().expect("shutdown");
    let _ = std::fs::remove_dir_all(&profile);
}
