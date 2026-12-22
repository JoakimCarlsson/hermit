//! Human hand-off: the agent stops at something only a person can do (a
//! login, captcha, 2FA or payment confirmation), the tab comes to the front
//! with a banner carrying the reason and a Done button, and the call blocks
//! until the person is done, a wait condition holds or the time is up.
//!
//! The banner lives in a closed shadow root under an `aria-hidden` host, so
//! snapshots and refs never see it and the page cannot reach it. A script
//! registered for every new document puts it back after navigations, and
//! the click reaches the agent through a CDP binding that only accepts a
//! one-time nonce and a trusted (real) click.

use std::time::{Duration, Instant};

use serde_json::json;
use tokio::sync::broadcast::{Receiver, error::RecvError};

use crate::actions::WaitOptions;
use crate::cdp::Event;
use crate::error::{Error, Result};
use crate::page::{Outcome, Page};
use crate::settle::SettleKind;

/// Default hand-off timeout in milliseconds.
pub const DEFAULT_HANDOFF_MS: u64 = 300_000;

/// Largest hand-off timeout in milliseconds.
pub const MAX_HANDOFF_MS: u64 = 600_000;

/// Interval between checks of the completion condition, in milliseconds.
const CONDITION_POLL_MS: u64 = 250;

/// Name of the CDP binding the Done button calls.
const BINDING: &str = "__hermitHandoff";

/// Banner installer: `(reason, nonce, binding)` to nothing. It does nothing
/// in subframes, waits for the document element when it runs early, and the
/// Done button reports only trusted clicks.
const HANDOFF_JS: &str = "(reason, nonce, binding) => { if (window !== window.top) return; const send = window[binding]; const install = () => { if (!document.documentElement || document.querySelector('hermit-handoff')) return; const host = document.createElement('hermit-handoff'); host.setAttribute('aria-hidden', 'true'); host.style.cssText = 'all: initial; position: fixed; top: 0; left: 0; right: 0; z-index: 2147483647;'; const root = host.attachShadow({ mode: 'closed' }); const bar = document.createElement('div'); bar.style.cssText = 'display: flex; gap: 16px; align-items: center; padding: 14px 20px; background: #b45309; color: #fff; font: 600 16px system-ui, sans-serif; border-bottom: 4px solid #451a03; box-shadow: 0 4px 16px rgba(0,0,0,.4);'; const text = document.createElement('span'); text.style.cssText = 'flex: 1;'; text.textContent = 'The agent needs your help: ' + reason; const done = document.createElement('button'); done.textContent = 'Done'; done.style.cssText = 'font: inherit; padding: 8px 22px; border: 0; border-radius: 6px; background: #fff; color: #451a03; cursor: pointer;'; done.addEventListener('click', e => { if (e.isTrusted) (send || window[binding])(nonce); }); bar.append(text, done); root.append(bar); document.documentElement.append(host); }; install(); if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', install); }";

/// Removes the banner from the current document.
const REMOVE_JS: &str = "document.querySelectorAll('hermit-handoff').forEach(h => h.remove())";

/// Options of [`Page::handoff`].
#[derive(Clone, Debug, Default)]
pub struct HandoffOptions {
    /// Why a person is needed; shown in the banner.
    pub reason: String,
    /// Timeout in milliseconds, [`DEFAULT_HANDOFF_MS`] when `None`, capped at
    /// [`MAX_HANDOFF_MS`].
    pub timeout_ms: Option<u64>,
    /// Condition that also ends the hand-off, as for `wait_for` (`timeout_ms`
    /// of it is ignored).
    pub until: Option<WaitOptions>,
    /// Whether no person can see the page; then no banner is shown and only
    /// `until` can end the hand-off.
    pub headless: bool,
}

/// What ended a hand-off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handoff {
    /// The person clicked Done.
    Done,
    /// The completion condition held.
    Condition,
    /// The time ran out.
    Timeout,
}

impl Handoff {
    /// A short phrase for the result message.
    pub fn describe(self) -> &'static str {
        match self {
            Handoff::Done => "person clicked Done",
            Handoff::Condition => "condition met",
            Handoff::Timeout => "timed out",
        }
    }
}

impl Page {
    /// Hands the tab to a person and waits for the end of the hand-off: a
    /// click on Done, the completion condition, or the timeout. The page is
    /// snapshotted afterwards like after any action.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] for an empty reason, an invalid
    /// condition, or a headless page without a condition, and propagates CDP
    /// errors.
    pub async fn handoff(&self, opts: &HandoffOptions) -> Result<Outcome> {
        if opts.reason.trim().is_empty() {
            return Err(Error::InvalidArgument("handoff needs a reason".into()));
        }
        match (&opts.until, opts.headless) {
            (Some(until), _) => until.validate()?,
            (None, true) => {
                return Err(Error::InvalidArgument(
                    "handoff is impossible in headless mode: no person can see the page; give a wait condition (text, selector or ref) or run with --mode window".into(),
                ));
            }
            (None, false) => {}
        }
        let timeout = Duration::from_millis(
            opts.timeout_ms
                .unwrap_or(DEFAULT_HANDOFF_MS)
                .min(MAX_HANDOFF_MS),
        );
        let mark = self.mark();
        let start = Instant::now();
        let nonce = crate::tools::nonce();
        let events = self.inner.cdp.subscribe();
        let mut script = None;
        let ended =
            tokio::time::timeout(timeout, self.hand_off(opts, &nonce, events, &mut script)).await;
        self.clear_handoff(script.as_deref()).await;
        let ending = match ended {
            Ok(result) => result?,
            Err(_) => Handoff::Timeout,
        };
        self.finish(
            &mark,
            format!(
                "handoff ended: {} after {} ms",
                ending.describe(),
                start.elapsed().as_millis()
            ),
            None,
            Some(SettleKind::Action),
        )
        .await
    }

    /// Shows the banner (unless headless) and waits for the person or the
    /// condition, whichever comes first. `script` receives the id of the
    /// new-document script as soon as it exists, for cleanup.
    ///
    /// # Errors
    /// Propagates CDP errors.
    async fn hand_off(
        &self,
        opts: &HandoffOptions,
        nonce: &str,
        events: Receiver<Event>,
        script: &mut Option<String>,
    ) -> Result<Handoff> {
        if !opts.headless {
            self.show_handoff(&opts.reason, nonce, script).await?;
        }
        match (&opts.until, opts.headless) {
            (Some(until), false) => tokio::select! {
                r = self.button_pressed(events, nonce) => r,
                r = self.condition_holds(until) => r,
            },
            (Some(until), true) => self.condition_holds(until).await,
            (None, _) => self.button_pressed(events, nonce).await,
        }
    }

    /// Brings the tab to the front, enables the runtime domain (which makes the
    /// binding reach new documents), installs the Done binding and the banner
    /// script for every new document, and shows the banner in the current one.
    ///
    /// # Errors
    /// Propagates CDP errors.
    async fn show_handoff(
        &self,
        reason: &str,
        nonce: &str,
        script: &mut Option<String>,
    ) -> Result<()> {
        self.call("Page.bringToFront", json!({})).await?;
        let _ = self
            .inner
            .cdp
            .send(
                None,
                "Target.activateTarget",
                json!({"targetId": self.inner.target_id}),
            )
            .await;
        self.call("Runtime.enable", json!({})).await?;
        self.call("Runtime.addBinding", json!({"name": BINDING}))
            .await?;
        let call = format!(
            "({HANDOFF_JS})({}, {}, {})",
            json!(reason),
            json!(nonce),
            json!(BINDING)
        );
        let added = self
            .call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source": call}),
            )
            .await?;
        *script = added["identifier"].as_str().map(str::to_string);
        self.eval(&call).await?;
        Ok(())
    }

    /// Removes the binding, the new-document script and the banner, ignoring
    /// failures such as a tab that has gone. The runtime domain stays enabled,
    /// because the console view listens to it for the life of the page.
    async fn clear_handoff(&self, script: Option<&str>) {
        let _ = self
            .call("Runtime.removeBinding", json!({"name": BINDING}))
            .await;
        if let Some(id) = script {
            let _ = self
                .call(
                    "Page.removeScriptToEvaluateOnNewDocument",
                    json!({"identifier": id}),
                )
                .await;
        }
        let _ = self.eval(REMOVE_JS).await;
    }

    /// Waits for the Done button's binding call carrying `nonce`.
    ///
    /// # Errors
    /// Returns [`Error::Closed`] when the connection ends.
    async fn button_pressed(&self, mut events: Receiver<Event>, nonce: &str) -> Result<Handoff> {
        loop {
            match events.recv().await {
                Ok(ev)
                    if ev.session_id.as_deref() == Some(self.inner.session.as_str())
                        && ev.method == "Runtime.bindingCalled"
                        && ev.params["name"] == BINDING
                        && ev.params["payload"] == nonce =>
                {
                    return Ok(Handoff::Done);
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => {
                    return Err(Error::Closed("connection ended during handoff".into()));
                }
            }
        }
    }

    /// Polls the completion condition until it holds (or, with `gone`, stops
    /// holding).
    async fn condition_holds(&self, until: &WaitOptions) -> Result<Handoff> {
        loop {
            if self.wait_holds(until).await != until.gone {
                return Ok(Handoff::Condition);
            }
            tokio::time::sleep(Duration::from_millis(CONDITION_POLL_MS)).await;
        }
    }
}
