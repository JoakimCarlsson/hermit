//! Agent layer for hermit: speaks only CDP (snapshots, refs, diffs, settle, actions, run sandbox).
//!
//! The crate works identically against any CDP endpoint: the hermit helper,
//! a downloaded Chromium, or a user's Chrome started with
//! `--remote-debugging-port`. Start with [`tools::ToolSet`] for the
//! transport-neutral tool layer, or [`Browser`] and [`Page`] for the typed API.
//! See `docs/agent.md` for the formats and timings.

pub mod actions;
pub mod browser;
pub mod cdp;
mod clickable;
pub mod content;
pub mod definitions;
pub mod diff;
pub mod downloads;
pub mod error;
pub mod handoff;
mod input;
pub mod keys;
pub mod output;
pub mod page;
pub mod record;
pub mod refs;
pub mod sandbox;
pub mod settle;
pub mod snapshot;
pub mod tools;

pub use actions::{ScrollOptions, WaitOptions};
pub use browser::{Browser, TabInfo};
pub use definitions::Profile;
pub use diff::{Diff, DiffMode};
pub use error::{Error, Result};
pub use handoff::{Handoff, HandoffOptions};
pub use page::{Dialog, DialogPolicy, Mark, Outcome, Page};
pub use record::{Recorder, write_replay};
pub use sandbox::{RunOptions, RunOutcome, run};
pub use snapshot::SnapshotOptions;
pub use tools::{ToolDef, ToolOptions, ToolResponse, ToolSet};
