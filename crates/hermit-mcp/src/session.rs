//! The browser behind the server: attached over CDP, or started on first use.

use std::path::PathBuf;
use std::sync::Mutex;

use hermit_agent::{ToolOptions, ToolSet};
use hermit_engine::launcher::{Helper, HelperOptions};
use tokio::sync::OnceCell;

use crate::config::{BrowserSource, LaunchOptions};

/// A lazily connected browser and its tools.
///
/// Nothing is started or connected until the first tool call, so
/// `initialize` and `tools/list` answer instantly and need no browser.
pub struct Session {
    /// Where the browser comes from.
    source: BrowserSource,
    /// The tools, once connected.
    tools: OnceCell<ToolSet>,
    /// The helper this session started, if any.
    helper: Mutex<Option<Helper>>,
    /// Download directory handed to the tools; their default when `None`.
    download_dir: Option<PathBuf>,
}

impl Session {
    /// Creates a session; nothing is started yet.
    #[must_use]
    pub fn new(source: BrowserSource) -> Session {
        Session::with_download_dir(source, None)
    }

    /// Creates a session whose downloads and PDFs go to `download_dir`.
    #[must_use]
    pub fn with_download_dir(source: BrowserSource, download_dir: Option<PathBuf>) -> Session {
        Session {
            source,
            tools: OnceCell::new(),
            helper: Mutex::new(None),
            download_dir,
        }
    }

    /// Returns the tools, starting the helper and connecting on first use.
    ///
    /// A failed attempt is not remembered; the next call tries again.
    ///
    /// # Errors
    ///
    /// Returns a message when the helper cannot start or the CDP endpoint
    /// cannot be reached.
    pub async fn tools(&self) -> Result<&ToolSet, String> {
        self.tools.get_or_try_init(|| self.connect()).await
    }

    /// Starts the helper when needed and connects to the CDP endpoint.
    async fn connect(&self) -> Result<ToolSet, String> {
        let endpoint = match &self.source {
            BrowserSource::Attach(endpoint) => endpoint.clone(),
            BrowserSource::Launch(options) => {
                let helper = spawn_helper(options.clone()).await?;
                let endpoint = helper.cdp_endpoint().to_string();
                *self.helper.lock().unwrap_or_else(|e| e.into_inner()) = Some(helper);
                endpoint
            }
        };
        let options = ToolOptions {
            download_dir: self.download_dir.clone(),
            ..ToolOptions::default()
        };
        match ToolSet::connect_with(&endpoint, options).await {
            Ok(tools) => Ok(tools),
            Err(error) => {
                self.shutdown().await;
                Err(format!(
                    "cannot connect to the browser at {endpoint}: {error}"
                ))
            }
        }
    }

    /// Closes the tabs this session opened, then stops the helper it started,
    /// if any, and waits for it.
    ///
    /// Tabs that were already open in an attached browser stay open, and
    /// attached browsers are left running.
    pub async fn shutdown(&self) {
        if let Some(tools) = self.tools.get() {
            tools.browser().close_created().await;
        }
        let helper = self.helper.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(helper) = helper {
            let _ = tokio::task::spawn_blocking(move || helper.shutdown()).await;
        }
    }
}

/// Starts the helper on a blocking thread.
async fn spawn_helper(options: LaunchOptions) -> Result<Helper, String> {
    let helper_options = HelperOptions {
        mode: options.mode,
        profile_dir: options.profile,
        helper_path: options.helper,
        net_log: options.net_log,
        allow_vendor_services: options.allow_vendor_services,
        adblock: options.adblock,
        adblock_lists: options.adblock_lists,
        ..HelperOptions::default()
    };
    tokio::task::spawn_blocking(move || Helper::spawn(helper_options))
        .await
        .map_err(|error| format!("helper start-up task failed: {error}"))?
        .map_err(|error| format!("cannot start the hermit helper: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Attaching to a closed port fails with a message and can be retried.
    #[tokio::test]
    async fn unreachable_endpoint_is_an_error() {
        let session = Session::new(BrowserSource::Attach("http://127.0.0.1:1".into()));
        let first = session.tools().await.err().expect("must fail");
        assert!(first.contains("cannot connect"), "{first}");
        assert!(session.tools().await.is_err());
        session.shutdown().await;
    }

    /// A missing helper binary is reported, not panicked on.
    #[tokio::test]
    async fn missing_helper_is_an_error() {
        let session = Session::new(BrowserSource::Launch(LaunchOptions {
            mode: hermit_engine::launcher::Mode::Headless,
            profile: None,
            helper: Some("/nonexistent/hermit".into()),
            allow_vendor_services: false,
            net_log: None,
            adblock: true,
            adblock_lists: Vec::new(),
        }));
        let error = session.tools().await.err().expect("must fail");
        assert!(error.contains("cannot start"), "{error}");
    }
}
