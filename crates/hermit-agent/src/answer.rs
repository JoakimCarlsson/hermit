//! What a tool call of an agent session comes to: who called, and the answer
//! an embedder passes back, with the step a recording kept of it.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::error::Result;
use crate::ext::Shared;
use crate::host::PageHost;
use crate::tools::{ToolResponse, ToolSet};

/// A call of an agent running on a page; ends the run when dropped, however
/// the call ends.
struct Busy {
    /// What the connection shares.
    shared: Arc<Shared>,
    /// The page the call runs on.
    page: String,
}

impl Busy {
    /// Notes that a call starts on `page`.
    fn start(shared: &Arc<Shared>, page: &str) -> Busy {
        shared.origins.enter(page);
        Busy {
            shared: shared.clone(),
            page: page.to_string(),
        }
    }
}

impl Drop for Busy {
    /// Notes that the call ended.
    fn drop(&mut self) {
        self.shared.origins.leave(&self.page);
    }
}

/// How often a running tool is checked for a dialog that opened.
const DIALOG_LOOK: Duration = Duration::from_millis(50);

/// The tools that read what was recorded, so they answer while a dialog stops
/// the page.
const WORKS_WITH_DIALOG: [&str; 5] = ["console", "network", "record", "handle_dialog", "run"];

/// The agent session that made a call.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Caller {
    /// The session's key, unique among the callers of one connection.
    pub session: String,
    /// What the session is called, for its recording.
    pub name: String,
}

/// One step of a recording: a tool call, what it answered and a screenshot of
/// the page after it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Step {
    /// The folder of the recording the step belongs to.
    pub folder: String,
    /// Its number in the recording, from 1.
    pub index: u32,
    /// The tool that was called.
    pub tool: String,
    /// What the agent gave the tool, as JSON text, cut short.
    pub arguments: String,
    /// Whether the tool worked.
    pub ok: bool,
    /// The start of what the tool answered.
    pub text: String,
    /// When the tool ended, in milliseconds since the epoch.
    pub at: u64,
    /// The id of the page it ran on.
    pub page: String,
    /// The address of the page after the tool ran.
    pub url: String,
    /// The file of the screenshot taken after the tool ran, in the
    /// recording's folder; empty when none could be taken.
    pub picture: String,
    /// The key of the agent session that made the call.
    pub session: String,
    /// What that session is called.
    pub session_name: String,
}

/// What a call came to, in the form an embedder hands on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Answer {
    /// Whether the tool worked.
    pub ok: bool,
    /// What it says: the result, or why it failed.
    pub text: String,
    /// A PNG picture the tool took.
    pub image: Option<Vec<u8>>,
    /// The step the caller's recording kept of the call, when it is recorded.
    pub step: Option<Step>,
}

impl Answer {
    /// An answer that failed and says why.
    #[must_use]
    pub fn failed(text: impl Into<String>) -> Answer {
        Answer {
            ok: false,
            text: text.into(),
            image: None,
            step: None,
        }
    }

    /// The answer a finished call gives, with the step its recording kept.
    fn of(result: Result<ToolResponse>, step: Option<Step>) -> Answer {
        match result {
            Ok(response) => Answer {
                ok: true,
                text: response.text,
                image: response.image,
                step,
            },
            Err(error) => Answer {
                step,
                ..Answer::failed(error.to_string())
            },
        }
    }
}

/// The tool name without the `browser_` prefix an embedder may put before it.
pub(crate) fn bare(name: &str) -> &str {
    name.strip_prefix("browser_").unwrap_or(name)
}

/// The tab a call names in `args`, given as a string or a number.
pub(crate) fn tab_of(args: &Value) -> Option<String> {
    match args.get("tab")? {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// Runs `call` until it ends, or until a dialog opens on `page`, which stops
/// the page and so would keep the tool waiting for ever.
async fn until_dialog<F>(host: &dyn PageHost, page: &str, call: F) -> Answer
where
    F: std::future::Future<Output = (Result<ToolResponse>, Option<Step>)>,
{
    let before = host.dialog_epoch(page);
    tokio::pin!(call);
    loop {
        tokio::select! {
            (done, step) = &mut call => return Answer::of(done, step),
            () = tokio::time::sleep(DIALOG_LOOK) => {
                if host.dialog_epoch(page) != before {
                    return Answer {
                        ok: true,
                        text: "The page opened a dialog, so the tool may not have finished.".to_string(),
                        image: None,
                        step: None,
                    };
                }
            }
        }
    }
}

impl ToolSet {
    /// Whether a call made with [`ToolSet::run_as`] runs on the page `page`
    /// now, which tells an embedder that what the page does is the agent's
    /// doing.
    pub fn busy(&self, page: &str) -> bool {
        self.browser().shared().origins.busy(page)
    }

    /// Runs one tool for the agent session `caller` and gives its answer in the
    /// form an embedder passes on, with the step the session's recording kept
    /// of the call when it is recorded.
    ///
    /// On a hosted browser, a tool that works on a page does not wait for a
    /// dialog that stops the page: it is refused while one is open, and ends
    /// at once when one opens while it runs, and what happened to dialogs is
    /// added to the answer.
    pub async fn run_as(&self, caller: &Caller, name: &str, args: Value) -> Answer {
        let tab = tab_of(&args);
        let _busy = tab
            .as_deref()
            .map(|page| Busy::start(self.browser().shared(), page));
        let arguments = args.to_string();
        let host = self.browser().host().cloned();
        let (Some(host), Some(tab)) = (host, tab) else {
            let (result, step) = self.call_kept(caller, name, args).await;
            return Answer::of(result, step);
        };
        let call = self.call_kept(caller, name, args);
        let mut answer = if WORKS_WITH_DIALOG.contains(&bare(name)) {
            let (result, step) = call.await;
            Answer::of(result, step)
        } else if host.dialog_pending(&tab) {
            Answer::failed(format!("{name} cannot run while a dialog stops the page."))
        } else {
            until_dialog(host.as_ref(), &tab, call).await
        };
        if answer.step.is_none() {
            answer.step = self
                .record_external(caller, &tab, name, &arguments, answer.ok, &answer.text)
                .await;
        }
        answer.text.push_str(&host.dialog_report(&tab));
        answer
    }
}
