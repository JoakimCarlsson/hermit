//! The tool families that sit beside the core page tools, and the state they
//! keep: what each page remembers and what the whole connection shares.
//!
//! Every family is a module with the same four entry points: a state type kept
//! per page in [`PageExt`], a `start` that begins listening once a page is
//! attached, `definitions` for the tool listing and `call` that runs a tool of
//! the family when it is the one named. This module only routes between them.

use serde_json::Value;

use crate::answer::Caller;
use crate::error::Result;
use crate::page::Page;
use crate::tools::{ToolDef, ToolSet};
use crate::{console, controls, emulation, network, origins, recording};

/// What a tool of a family answers with before the response is built.
pub(crate) struct Body {
    /// The text.
    pub text: String,
    /// A PNG picture, when the tool took one.
    pub image: Option<Vec<u8>>,
}

impl Body {
    /// A text answer without a picture.
    pub(crate) fn text(text: impl Into<String>) -> Body {
        Body {
            text: text.into(),
            image: None,
        }
    }
}

/// What the whole connection shares between its pages and its tool calls.
pub(crate) struct Shared {
    /// Which addresses agents may take pages to.
    pub origins: origins::Policy,
    /// The recordings of the agent sessions.
    pub recordings: recording::Recordings,
    /// Whether a host owns the pages and so answers their dialogs itself.
    pub hosted: bool,
}

impl Shared {
    /// Fresh shared state: nothing restricted, nothing recorded.
    pub(crate) fn new() -> Shared {
        Shared::with_host(false)
    }

    /// Fresh shared state for a browser that a host does or does not own.
    pub(crate) fn with_host(hosted: bool) -> Shared {
        Shared {
            origins: origins::Policy::default(),
            recordings: recording::Recordings::default(),
            hosted,
        }
    }
}

/// What the families remember about one page.
#[derive(Default)]
pub(crate) struct PageExt {
    /// The console messages the page wrote.
    pub console: console::State,
    /// The requests the page made.
    pub network: network::State,
    /// What the tools emulate on the page.
    pub emulation: emulation::State,
}

/// Lets every family begin listening to a page that was just attached.
pub(crate) async fn start(page: &Page) {
    console::start(page).await;
    network::start(page).await;
    emulation::start(page).await;
    origins::start(page).await;
}

/// The definitions of every family's tools.
pub(crate) fn definitions() -> Vec<ToolDef> {
    let mut all = Vec::new();
    all.extend(console::definitions());
    all.extend(network::definitions());
    all.extend(emulation::definitions());
    all.extend(controls::definitions());
    all.extend(recording::definitions());
    all
}

/// Runs `name` when one of the families has a tool of that name; nothing
/// otherwise.
pub(crate) async fn call(
    set: &ToolSet,
    caller: &Caller,
    name: &str,
    args: &Value,
) -> Option<Result<Body>> {
    if let Some(done) = console::call(set, caller, name, args).await {
        return Some(done);
    }
    if let Some(done) = network::call(set, caller, name, args).await {
        return Some(done);
    }
    if let Some(done) = emulation::call(set, caller, name, args).await {
        return Some(done);
    }
    if let Some(done) = controls::call(set, caller, name, args).await {
        return Some(done);
    }
    recording::call(set, caller, name, args).await
}
