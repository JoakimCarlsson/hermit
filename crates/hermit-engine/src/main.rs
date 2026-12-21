//! The `hermit` helper binary: embeds CEF, serves CDP and speaks the wire protocol.
//!
//! The same executable is the CEF subprocess executable: CEF re-launches it
//! with a `--type=...` argument for renderer, GPU and utility processes. All
//! of the work is in [`hermit_engine::host`].

use std::process::ExitCode;

/// Entry point of the `hermit` helper process.
fn main() -> ExitCode {
    hermit_engine::host::main()
}
