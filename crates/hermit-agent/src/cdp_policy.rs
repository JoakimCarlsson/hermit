//! What the `cdp` tool may send to a page: a short allowlist of read-mostly
//! protocol commands, decided by one pure function.
//!
//! Raw protocol access could navigate (past the origin restriction), read
//! files, intercept traffic or detach the tools' own listeners, so everything
//! not named here is refused.

/// The domains every command of which is allowed, except the ones in `DENIED`.
const WHOLE_DOMAINS: [&str; 5] = ["DOM", "CSS", "Accessibility", "DOMSnapshot", "Performance"];

/// The commands allowed one by one, for the domains that hold others that are
/// not.
const ALLOWED_COMMANDS: [&str; 20] = [
    "Runtime.evaluate",
    "Runtime.callFunctionOn",
    "Runtime.getProperties",
    "Runtime.releaseObject",
    "Runtime.releaseObjectGroup",
    "Runtime.globalLexicalScopeNames",
    "Runtime.getHeapUsage",
    "Page.getLayoutMetrics",
    "Page.getFrameTree",
    "Page.captureScreenshot",
    "Network.getResponseBody",
    "Emulation.setEmulatedMedia",
    "Emulation.setEmulatedVisionDeficiency",
    "Emulation.setScrollbarsHidden",
    "Overlay.enable",
    "Overlay.disable",
    "Overlay.highlightNode",
    "Overlay.highlightRect",
    "Overlay.highlightQuad",
    "Overlay.hideHighlight",
];

/// The commands of an allowed domain that are refused, with why.
const DENIED: [(&str, &str); 2] = [
    ("DOM.setFileInputFiles", "it hands local files to the page"),
    ("DOM.getFileInfo", "it reads local file paths"),
];

/// The commands that would work against what the tools keep, with what to use
/// instead.
const REDIRECTED: [(&str, &str); 4] = [
    (
        "Emulation.setDeviceMetricsOverride",
        "use emulate or resize, which keep the size when the pane is resized",
    ),
    (
        "Emulation.clearDeviceMetricsOverride",
        "use emulate or resize with reset",
    ),
    (
        "Emulation.setUserAgentOverride",
        "use emulate with user_agent",
    ),
    (
        "Emulation.setTouchEmulationEnabled",
        "use emulate with mobile",
    ),
];

/// Commands and domains that are refused by name, so that the refusal says why.
const REFUSED_PREFIXES: [(&str, &str); 14] = [
    (
        "Page.navigate",
        "it would move the page past the agent origin restriction",
    ),
    ("Target.", "it can open pages and reach other targets"),
    (
        "Browser.",
        "it reaches the whole browser, such as downloads and permissions",
    ),
    ("IO.", "it reads streams, which can hold files"),
    ("Fetch.", "it intercepts and rewrites the page's traffic"),
    (
        "Network.",
        "it reads or changes traffic and cookies; use network",
    ),
    ("Storage.", "it reads and clears site storage and cookies"),
    ("FileSystem.", "it reaches local files"),
    ("Page.setDocumentContent", "it replaces the page"),
    (
        "Page.addScriptToEvaluateOnNewDocument",
        "it plants scripts that run on every page",
    ),
    ("Page.setDownloadBehavior", "it controls downloads to disk"),
    (
        "Page.setInterceptFileChooserDialog",
        "it is about local files",
    ),
    ("Debugger.", "it pauses the page"),
    ("Input.", "use the click, type and press tools"),
];

/// The allowed commands, as a message lists them.
pub(crate) fn allowed_text() -> String {
    let domains: Vec<String> = WHOLE_DOMAINS
        .iter()
        .map(|domain| format!("{domain}.*"))
        .collect();
    format!(
        "{} (except DOM.setFileInputFiles and DOM.getFileInfo), and only {}",
        domains.join(", "),
        ALLOWED_COMMANDS.join(", ")
    )
}

/// Whether `method` has the shape of a protocol command: letters, a dot, then
/// letters and digits.
fn well_formed(method: &str) -> bool {
    match method.split_once('.') {
        Some((domain, name)) => {
            !domain.is_empty()
                && domain.bytes().all(|byte| byte.is_ascii_alphabetic())
                && !name.is_empty()
                && name.bytes().all(|byte| byte.is_ascii_alphanumeric())
        }
        None => false,
    }
}

/// Whether a protocol command may be sent by an agent.
///
/// # Errors
/// Returns the reason, which says why and what is allowed, when the command is
/// refused.
pub(crate) fn check_method(method: &str) -> Result<(), String> {
    if !well_formed(method) {
        return Err(format!(
            "give method as a protocol command such as DOM.getDocument. Allowed: {}.",
            allowed_text()
        ));
    }
    let listed = DENIED
        .iter()
        .chain(REDIRECTED.iter())
        .find(|(name, _)| *name == method);
    if let Some((_, why)) = listed {
        return Err(format!("{method} is refused: {why}."));
    }
    if ALLOWED_COMMANDS.contains(&method) {
        return Ok(());
    }
    let domain = method.split('.').next().unwrap_or_default();
    if WHOLE_DOMAINS.contains(&domain) {
        return Ok(());
    }
    let why = REFUSED_PREFIXES
        .iter()
        .find(|(prefix, _)| method.starts_with(prefix))
        .map_or("it is not on the allowlist", |(_, why)| why);
    Err(format!(
        "{method} is refused: {why}. Allowed: {}.",
        allowed_text()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Allowed commands and whole domains pass.
    #[test]
    fn allows_listed() {
        assert!(check_method("DOM.getDocument").is_ok());
        assert!(check_method("Runtime.evaluate").is_ok());
    }

    /// Denied, redirected and unlisted commands are refused with reasons.
    #[test]
    fn refuses_others() {
        assert_eq!(
            check_method("DOM.getFileInfo").unwrap_err(),
            "DOM.getFileInfo is refused: it reads local file paths."
        );
        assert!(
            check_method("Page.navigate")
                .unwrap_err()
                .contains("past the agent origin restriction")
        );
        assert!(
            check_method("Log.enable")
                .unwrap_err()
                .contains("not on the allowlist")
        );
    }

    /// Malformed names get the usage text.
    #[test]
    fn refuses_malformed() {
        assert!(
            check_method("nodot")
                .unwrap_err()
                .starts_with("give method as")
        );
        assert!(check_method("A.b.c").is_err());
    }
}
