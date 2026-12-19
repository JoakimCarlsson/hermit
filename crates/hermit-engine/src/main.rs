//! The `hermit` helper binary: embeds CEF, serves CDP and speaks the wire protocol.
//!
//! The same executable is the CEF subprocess executable: CEF re-launches it
//! with a `--type=...` argument for renderer, GPU and utility processes.

mod host;

use std::process::ExitCode;

/// Entry point of the `hermit` helper process.
fn main() -> ExitCode {
    host::main()
}
