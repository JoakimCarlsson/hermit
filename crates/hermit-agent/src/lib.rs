//! Agent layer for hermit: speaks only CDP (snapshots, refs, diffs, settle, actions, run sandbox).
//!
//! The crate works identically against any CDP endpoint: the hermit helper,
//! a downloaded Chromium, a user's Chrome started with
//! `--remote-debugging-port`, or the pages of an embedding program driven
//! in-process through [`host::PageHost`] (see [`Browser::hosted`]), where the
//! DevTools protocol never leaves the process. Start with [`tools::ToolSet`]
//! for the transport-neutral tool layer, or [`Browser`] and [`Page`] for the
//! typed API. See `docs/agent.md` for the formats and timings.

pub mod actions;
pub mod answer;
pub mod browser;
pub mod cdp;
mod cdp_policy;
mod clickable;
mod console;
pub mod content;
mod controls;
pub mod definitions;
mod devices;
pub mod diff;
pub mod downloads;
mod elements;
mod emulation;
pub mod error;
mod ext;
mod gate;
pub mod handoff;
pub mod host;
mod input;
pub mod keys;
mod netview;
mod network;
mod origins;
pub mod output;
pub mod page;
pub mod record;
mod recording;
pub mod refs;
pub mod sandbox;
mod secrets;
mod session;
pub mod settle;
pub mod snapshot;
pub mod tools;

pub use actions::{ScrollOptions, WaitOptions};
pub use answer::{Answer, Caller, Step};
pub use browser::{Browser, TabInfo};
pub use definitions::Profile;
pub use diff::{Diff, DiffMode};
pub use error::{Error, Result};
pub use handoff::{Handoff, HandoffOptions};
pub use host::{HostFeed, PageEntry, PageHost};
pub use page::{Dialog, DialogPolicy, Mark, Outcome, Page};
pub use record::{Recorder, write_replay};
pub use sandbox::{RunOptions, RunOutcome, ScriptOptions, run};
pub use snapshot::SnapshotOptions;
pub use tools::{ToolDef, ToolOptions, ToolResponse, ToolSet};
