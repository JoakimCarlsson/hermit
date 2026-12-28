//! Running one tool call of an agent session: the origin restriction around
//! it, the check of the fields it types into for secrets, and the recordings
//! that keep it.
//!
//! A call is run under the origin restriction (see [`crate::origins`]), its
//! refusals are added to its answer, and it is kept as a step of the always-on
//! recording of the connection (`steps.jsonl`) and of the recording of its own
//! session (the `record` tool), with secrets left out of both.

use std::sync::Arc;
use std::time::{Instant, SystemTime};

use serde_json::{Value, json};

use crate::answer::{Caller, Step, bare, tab_of};
use crate::error::{Error, Result};
use crate::ext::Shared;
use crate::gate;
use crate::page::Page;
use crate::record::{self, Recorder, redact_call};
use crate::recording::scrub;
use crate::secrets;
use crate::tools::{PAGE_TOOLS, ToolResponse, ToolSet, with_footer};

/// The tools that move a page to another address; a refusal of the origin
/// restriction makes them fail.
const MOVING: [&str; 5] = ["navigate", "back", "forward", "reload", "tab_open"];

/// A tool of an agent running on a page under the origin restriction; ends
/// the run when dropped, however the call ends.
struct Running {
    /// What the connection shares.
    shared: Arc<Shared>,
    /// The page the tool runs on.
    page: Page,
    /// The tool, without a prefix.
    tool: String,
}

impl Drop for Running {
    /// Notes that the tool ended and lets the request gate go after the grace
    /// period.
    fn drop(&mut self) {
        self.shared.origins.finish(self.page.id(), &self.tool);
        gate::close_later(&self.page);
    }
}

/// `response` with `note` added after its text, the token footer redone.
fn with_note(response: ToolResponse, note: &str) -> ToolResponse {
    let body = match response.text.rfind("\n[~") {
        Some(at) => &response.text[..at],
        None => &response.text,
    };
    let (text, tokens) = with_footer(&format!("{body}\n{note}"));
    ToolResponse {
        text,
        tokens,
        image: response.image,
    }
}

/// The notes a call's answer carries about what the restriction refused:
/// what was refused after the last tool ended, then what was refused during
/// this one.
fn notes(carried: Option<String>, fresh: Option<String>) -> Option<String> {
    let mut lines = Vec::new();
    if let Some(carried) = carried {
        lines.push(format!("Earlier, after the last tool ended: {carried}"));
    }
    lines.extend(fresh);
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Whether the tool `tool` works on a page, which a recording shows.
fn works_on_page(tool: &str) -> bool {
    (PAGE_TOOLS.contains(&tool) || tool == "screenshot") && tool != "tab_list"
}

/// Whether the tool `tool` works on a page that exists before it runs.
fn acts_on_open_page(tool: &str) -> bool {
    works_on_page(tool) && tool != "tab_open"
}

impl ToolSet {
    /// Sets which addresses agents may take pages to: with `restrict` off,
    /// any web address; with it on, `localhost`, `127.0.0.1` and `[::1]` on
    /// any port and the origins in `origins`, where an entry without a scheme
    /// such as `example.com` means either scheme on its usual port. Nothing is
    /// restricted until this is called.
    ///
    /// The restriction holds for navigation while a tool of an agent runs on
    /// the page and for a few seconds after, and for what a script fetches
    /// while a scripting tool (`evaluate`, `run`, `cdp`) runs and for the same
    /// time after. A refusal is added to the answer of the tool, and makes the
    /// tools that navigate fail.
    pub fn set_origins(&self, restrict: bool, origins: Vec<String>) {
        self.browser().shared().origins.set(restrict, &origins);
    }

    /// Checks an address the page `page` is about to navigate to, for hosts
    /// that veto navigations in their own callbacks: `subframe` says a frame
    /// inside the page goes there, not the page itself. Gives the refusal to
    /// show, or nothing when the navigation may go on, which is always the
    /// case when no tool of an agent ran on the page lately or nothing is
    /// restricted. The refusal is also added to the answer of the running or
    /// next tool of the page.
    pub fn guard_navigation(&self, page: &str, url: &str, subframe: bool) -> Option<String> {
        self.browser().shared().origins.guard(page, url, subframe)
    }

    /// Forgets what the restriction knows about the page `page`, as when it
    /// closes.
    pub fn forget_page(&self, page: &str) {
        self.browser().shared().origins.forget(page);
    }

    /// Runs a tool for the session `caller` and keeps what the session's
    /// recording made of the call, which is the step. The answer tells which
    /// popups opened or closed since the last one, except inside a script,
    /// whose own answer tells it.
    pub(crate) async fn call_kept(
        &self,
        caller: &Caller,
        name: &str,
        args: Value,
    ) -> (Result<ToolResponse>, Option<Step>) {
        let browser = self.browser();
        if browser.holds_popups() {
            return self.call_recorded(caller, name, args).await;
        }
        drop(browser.hold_popups().await);
        let (result, step) = self.call_recorded(caller, name, args).await;
        if browser.holds_popups() {
            return (result, step);
        }
        let notices = browser.popup_notices().await;
        if notices.is_empty() {
            return (result, step);
        }
        let note = notices.join("\n");
        let result = match result {
            Ok(response) => Ok(with_note(response, &note)),
            Err(error) => Err(Error::Page(format!("{error}\n{note}"))),
        };
        (result, step)
    }

    /// Runs a tool for the session `caller` under the origin restriction and
    /// writes it to the recordings.
    async fn call_recorded(
        &self,
        caller: &Caller,
        name: &str,
        args: Value,
    ) -> (Result<ToolResponse>, Option<Step>) {
        let args = if args.is_null() { json!({}) } else { args };
        let shared = self.browser().shared().clone();
        let restricted = shared.origins.restricted();
        let recorded = self.is_recording(caller);
        if !restricted && !recorded && self.recorder().is_none() {
            return (self.dispatch(caller, name, args).await, None);
        }
        let tool = bare(name).to_string();
        let tab = tab_of(&args);
        let page = if acts_on_open_page(&tool) {
            self.browser().page(tab.as_deref()).await.ok()
        } else {
            None
        };
        let secret = if recorded || self.recorder().is_some() {
            match &page {
                Some(page) => secrets::secret_fields(page, &tool, &args).await,
                None => vec![true; secrets::typed_fields(&tool, &args).len()],
            }
        } else {
            Vec::new()
        };
        let carried = page
            .as_ref()
            .and_then(|page| shared.origins.take_refusal(page.id()));
        let running = match (&page, restricted) {
            (Some(page), true) => {
                shared.origins.begin(page.id(), &tool);
                gate::open(page).await;
                Some(Running {
                    shared: shared.clone(),
                    page: page.clone(),
                    tool: tool.clone(),
                })
            }
            _ => None,
        };
        let started = SystemTime::now();
        let timer = Instant::now();
        let refusal = if restricted && matches!(tool.as_str(), "navigate" | "tab_open") {
            args.get("url")
                .and_then(Value::as_str)
                .and_then(|url| shared.origins.refuse_open(url))
        } else {
            None
        };
        let mut result = match refusal {
            Some(text) => Err(Error::Page(text)),
            None => self.dispatch(caller, name, args.clone()).await,
        };
        drop(running);
        let fresh = page
            .as_ref()
            .and_then(|page| shared.origins.take_refusal(page.id()));
        result = match (result, notes(carried, fresh.clone())) {
            (_, _) if fresh.is_some() && MOVING.contains(&tool.as_str()) => {
                Err(Error::Page(fresh.unwrap_or_default()))
            }
            (Ok(response), Some(note)) => Ok(with_note(response, &note)),
            (Err(error), Some(note)) => Err(Error::Page(format!("{error}\n{note}"))),
            (result, None) => result,
        };
        if !recorded && self.recorder().is_none() {
            return (result, None);
        }
        let ms = u64::try_from(timer.elapsed().as_millis()).unwrap_or(u64::MAX);
        let (ok, text) = match &result {
            Ok(response) => (true, response.text.clone()),
            Err(error) => (false, error.to_string()),
        };
        let seen = match page {
            Some(page) => Some(page),
            None if works_on_page(&tool) => self.browser().page(tab.as_deref()).await.ok(),
            None => None,
        };
        self.log_step(
            &tool,
            &args,
            &secret,
            (started, ms),
            (ok, &text),
            seen.as_ref(),
        )
        .await;
        let arguments = args.to_string();
        let step = self
            .keep_step(
                caller,
                seen.as_ref(),
                name,
                &arguments,
                (ok, &text),
                &secret,
            )
            .await;
        (result, step)
    }

    /// Writes the call as a line of the always-on recording of the
    /// connection, when it has one, with a screenshot of `page` taken with
    /// secret fields blurred; a failure to write is logged, never raised.
    async fn log_step(
        &self,
        tool: &str,
        args: &Value,
        secret: &[bool],
        timing: (SystemTime, u64),
        outcome: (bool, &str),
        page: Option<&Page>,
    ) {
        let Some(recorder) = self.recorder() else {
            return;
        };
        let (url, title, png) = observe(page).await;
        let text = scrub(tool, args, secret, outcome.1);
        let step = record::Step {
            tool,
            args: redact_call(tool, args, secret),
            started: timing.0,
            ms: timing.1,
            ok: outcome.0,
            result: &text,
            url,
            title,
            png,
        };
        write_logged(recorder, step, tool);
    }
}

/// Writes `step` with `recorder`, logging a failure.
fn write_logged(recorder: &Arc<Recorder>, step: record::Step<'_>, tool: &str) {
    if let Err(error) = recorder.write(step) {
        eprintln!("hermit-agent: cannot record {tool}: {error}");
    }
}

/// The address, title and screenshot of `page` after a call, when it worked
/// on one; the screenshot has secret fields blurred.
async fn observe(page: Option<&Page>) -> (Option<String>, Option<String>, Option<Vec<u8>>) {
    let Some(page) = page else {
        return (None, None, None);
    };
    let url = page.url().await.ok();
    let title = page
        .eval("document.title")
        .await
        .ok()
        .and_then(|v| v.as_str().map(str::to_string));
    let png = page.shoot_masked().await;
    (url, title, png)
}
