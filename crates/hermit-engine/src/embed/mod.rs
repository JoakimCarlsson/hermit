//! Embedding API: run CEF inside another program and drive any number of windowless browsers.
//!
//! The embedding program is its own CEF subprocess executable. Its `main` must
//! start with [`run_subprocess`], which runs a renderer, GPU or utility process
//! to completion and returns its exit code, and returns `None` in the browser
//! process. The browser process then calls [`run`] on its main thread: that
//! initialises CEF, calls the `ready` closure on the UI thread once the CEF
//! context is up, and runs the message loop until [`quit`] or
//! [`close_all_and_quit`].
//!
//! Every function that touches a page ([`create_browser`], [`resize`], [`load_url`],
//! the input functions and so on) must run on the CEF UI thread, which is the
//! thread that called [`run`]. Other threads hand work to it with [`post`] and
//! [`post_later`]. Each browser is named by a [`PageId`] the embedder chooses
//! and reports through its own [`PageListener`]: paints with the BGRA buffer,
//! dirty rectangles and size in device pixels, titles, addresses, cursors,
//! loading state, load start, end and failure, DevTools protocol messages and
//! closing.
//!
//! # Building a dependent crate
//!
//! CEF is found at run time through an rpath. `cargo::rustc-link-arg` of this
//! crate's build script does not reach dependents, so the dependent crate's
//! own `build.rs` must emit the link arguments. This crate publishes the
//! directory holding the CEF runtime as the build metadata `cef_dir`, which a
//! dependent crate reads as `DEP_HERMIT_ENGINE_CEF_DIR`:
//!
//! ```no_run
//! if let Ok(dir) = std::env::var("DEP_HERMIT_ENGINE_CEF_DIR") {
//!     println!("cargo::rustc-link-arg=-Wl,-rpath,{dir}");
//!     println!("cargo::rustc-link-arg=-Wl,-rpath,$ORIGIN");
//! }
//! ```
//!
//! The CEF runtime is found through `CEF_PATH`, as for the `hermit` binary.
//! On Linux the resource directory is taken from the loaded `libcef.so`, so
//! nothing needs to be copied next to the executable. The macOS bundle layout
//! is not supported by this API yet.

mod actions;
mod client;
mod config;
mod contexts;
mod downloads;
mod fetch;
mod handlers;
mod input;
mod listener;
mod network;
mod pages;
mod prompts;
mod runtime;
mod windows;

pub use actions::{drop_files, fetch_image, replace_misspelling};
pub use config::{BrowserOptions, Config, EmbedError, Profile, Switch};
pub use downloads::{
    DownloadDecision, DownloadStart, DownloadState, DownloadStatus, cancel_download, start_download,
};
pub use fetch::fetch;
pub use input::{
    KeyInput, KeyKind, MouseButton, commit_text, compose, key, mouse_button, mouse_move,
    mouse_wheel,
};
pub use listener::{
    DirtyRect, FindResult, LoadError, LoadingState, PageId, PageListener, ScriptFrame, Termination,
    TerminationKind, ViewRect,
};
pub use network::{sealed_allows, set_blocker};
pub use pages::{
    EditCommand, browser_identifier, close_all_and_quit, close_browser, create_browser, edit,
    execute_script, exit_fullscreen, find, go_back, go_forward, invalidate, is_audio_muted,
    load_url, reload, reload_ignoring_cache, resize, send_devtools_message, set_audio_muted,
    set_focus, set_listener, set_zoom_factor, stop_find, stop_loading, zoom_factor,
};
pub use prompts::{
    DialogReply, FileDialog, FileDialogKind, FileReply, JsDialog, JsDialogKind, PermissionKind,
    PermissionReply, PermissionRequest,
};
pub use runtime::{post, post_later, quit, run, run_subprocess};
pub use windows::{
    CertificateProblem, CertificateReply, ContextMenuInfo, Navigation, NewWindow, NewWindowChoice,
    NewWindowKind, certificate_error_name, unix_seconds,
};
