//! The browser behind the server: attached over CDP, or started on first use.

use std::sync::Mutex;

use hermit_agent::{ToolOptions, ToolSet};
use hermit_engine::launcher::{Helper, HelperOptions};
use tokio::sync::OnceCell;

use crate::config::{BrowserSource, LaunchOptions};
use crate::rpc::session_id;

/// A lazily started browser and the default client of it.
///
/// Nothing is started or connected until the first tool call, so
/// `initialize` and `tools/list` answer instantly and need no browser. Every
/// client gets its own connection, and with it its own tabs: [`Session::tools`]
/// is the client of stdio and of HTTP requests without a session id,
/// [`Session::client`] makes another one.
pub struct Session {
    /// Where the browser comes from.
    source: BrowserSource,
    /// The CDP endpoint, once the browser is running or attached.
    endpoint: OnceCell<String>,
    /// The default client, once connected.
    tools: OnceCell<ToolSet>,
    /// The helper this session started, if any.
    helper: Mutex<Option<Helper>>,
    /// Options handed to every client's tools: the download directory and
    /// the directory holding one recording folder per client.
    options: ToolOptions,
}

impl Session {
    /// Creates a session; nothing is started yet.
    #[must_use]
    pub fn new(source: BrowserSource) -> Session {
        Session::with_options(source, ToolOptions::default())
    }

    /// Creates a session whose clients use `options`; with a `record_dir`,
    /// each client records into `record_dir/<its id>`.
    #[must_use]
    pub fn with_options(source: BrowserSource, options: ToolOptions) -> Session {
        Session {
            source,
            endpoint: OnceCell::new(),
            tools: OnceCell::new(),
            helper: Mutex::new(None),
            options,
        }
    }

    /// Returns the default client's tools, starting the helper and
    /// connecting on first use.
    ///
    /// A failed attempt is not remembered; the next call tries again.
    ///
    /// # Errors
    ///
    /// Returns a message when the helper cannot start or the CDP endpoint
    /// cannot be reached.
    pub async fn tools(&self) -> Result<&ToolSet, String> {
        self.tools
            .get_or_try_init(|| async {
                let id = session_id();
                self.client(&id).await
            })
            .await
    }

    /// Connects a new client, named `id` in the recording directory, to the
    /// browser, starting the helper when needed. The client owns the tabs it
    /// opens and sees no others unless it adopts them.
    ///
    /// # Errors
    ///
    /// Returns a message when the helper cannot start or the CDP endpoint
    /// cannot be reached.
    pub async fn client(&self, id: &str) -> Result<ToolSet, String> {
        let endpoint = self.endpoint.get_or_try_init(|| self.start()).await?;
        let options = ToolOptions {
            record_dir: self.options.record_dir.as_ref().map(|dir| dir.join(id)),
            ..self.options.clone()
        };
        ToolSet::connect_with(endpoint, options)
            .await
            .map_err(|error| format!("cannot connect to the browser at {endpoint}: {error}"))
    }

    /// Starts the helper when needed and returns the CDP endpoint.
    async fn start(&self) -> Result<String, String> {
        match &self.source {
            BrowserSource::Attach(endpoint) => Ok(endpoint.clone()),
            BrowserSource::Launch(options) => {
                let helper = spawn_helper(options.clone()).await?;
                let endpoint = helper.cdp_endpoint().to_string();
                *self.helper.lock().unwrap_or_else(|e| e.into_inner()) = Some(helper);
                Ok(endpoint)
            }
        }
    }

    /// Closes the tabs the default client opened, then stops the helper this
    /// session started, if any, and waits for it.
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
