//! Starting and stopping CEF in the embedding process, and reaching its UI thread.
//!
//! The app structs come from `wrap_*!` macros, which cannot carry doc comments
//! on the generated items, hence the module-level allow.

#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use cef::args::Args;
use cef::rc::Rc;
use cef::{
    App, BrowserProcessHandler, CefString, CommandLine, ImplApp, ImplBrowserProcessHandler,
    ImplCommandLine, LogSeverity, Settings, WrapApp, WrapBrowserProcessHandler, api_hash,
    execute_process, initialize, quit_message_loop, run_message_loop, shutdown, wrap_app,
    wrap_browser_process_handler,
};

use super::config::{Config, EmbedError, Switch};
use crate::host::ui;

/// A closure that runs once, on the UI thread, when the CEF context is ready.
type ReadyJob = Box<dyn FnOnce() + Send + 'static>;

/// Set by the first call of [`run`], which CEF allows once per process.
static STARTED: AtomicBool = AtomicBool::new(false);

wrap_browser_process_handler! {
    pub struct EmbedBrowserProcess {
        ready: Arc<Mutex<Option<ReadyJob>>>,
    }

    impl BrowserProcessHandler {
        /// Runs the embedder's `ready` closure once the CEF context exists.
        fn on_context_initialized(&self) {
            let job = match self.ready.lock() {
                Ok(mut slot) => slot.take(),
                Err(_) => None,
            };
            if let Some(job) = job {
                job();
            }
        }
    }
}

wrap_app! {
    pub struct EmbedApp {
        switches: Vec<Switch>,
        browser_process: BrowserProcessHandler,
    }

    impl App {
        /// Adds the embedder's switches to the browser process command line.
        fn on_before_command_line_processing(
            &self,
            process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            let is_browser = process_type.is_none_or(|kind| kind.to_string().is_empty());
            let Some(command_line) = command_line else { return };
            if !is_browser {
                return;
            }
            for (name, value) in &self.switches {
                match value {
                    Some(value) => command_line.append_switch_with_value(
                        Some(&CefString::from(name.as_str())),
                        Some(&CefString::from(value.as_str())),
                    ),
                    None => command_line.append_switch(Some(&CefString::from(name.as_str()))),
                }
            }
        }

        /// Returns the browser process handler.
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(self.browser_process.clone())
        }
    }
}

/// Runs this process as a CEF subprocess when it is one.
///
/// Call it first in `main`, before anything else touches the environment or
/// starts a thread. In a renderer, GPU or utility process it runs CEF to the
/// end and returns the exit code the process must exit with; in the browser
/// process it returns `None` at once.
#[must_use]
pub fn run_subprocess() -> Option<i32> {
    let _ = api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    let args = Args::new();
    let is_browser = args
        .as_cmd_line()
        .is_some_and(|line| line.has_switch(Some(&CefString::from("type"))) == 0);
    if is_browser {
        return None;
    }
    Some(execute_process(
        Some(args.as_main_args()),
        None,
        std::ptr::null_mut(),
    ))
}

/// Initialises CEF, runs the message loop on the calling thread and shuts CEF down when it ends.
///
/// The calling thread becomes the CEF UI thread and must be the main thread.
/// `ready` runs on it once CEF is ready for browsers; create them from there or
/// later. The loop ends on [`quit`] or when [`close_all_and_quit`](super::close_all_and_quit)
/// has closed the last browser.
///
/// # Errors
///
/// Returns [`EmbedError::AlreadyRunning`] on a second call in one process, the
/// profile directory's error when it cannot be created, and
/// [`EmbedError::Initialize`] when CEF refuses, for example because another
/// process uses the profile.
pub fn run(config: &Config, ready: impl FnOnce() + Send + 'static) -> Result<(), EmbedError> {
    if STARTED.swap(true, Ordering::SeqCst) {
        return Err(EmbedError::AlreadyRunning);
    }
    let _ = api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    let args = Args::new();
    let profile = fs::create_dir_all(&config.cache_dir)
        .and_then(|()| fs::canonicalize(&config.cache_dir))
        .map_err(|error| EmbedError::Initialize(format!("profile directory: {error}")))?;
    let settings = build_settings(config, &profile);
    let job: ReadyJob = Box::new(ready);
    let mut app = EmbedApp::new(
        config.switches.clone(),
        EmbedBrowserProcess::new(Arc::new(Mutex::new(Some(job)))),
    );
    let started = initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    if started != 1 {
        return Err(EmbedError::Initialize(format!(
            "is another process using the profile {}?",
            profile.display()
        )));
    }
    run_message_loop();
    shutdown();
    Ok(())
}

/// Builds the CEF settings for a windowless embedder.
fn build_settings(config: &Config, profile: &std::path::Path) -> Settings {
    let text = |value: &std::path::Path| CefString::from(value.to_string_lossy().as_ref());
    let mut settings = Settings {
        no_sandbox: 1,
        command_line_args_disabled: 1,
        disable_signal_handlers: 1,
        persist_session_cookies: 1,
        windowless_rendering_enabled: 1,
        remote_debugging_port: i32::from(config.remote_debugging_port),
        log_severity: LogSeverity::WARNING,
        root_cache_path: text(profile),
        cache_path: text(profile),
        log_file: text(&profile.join("cef.log")),
        locale: CefString::from("en-US"),
        ..Default::default()
    };
    apply_resource_dirs(&mut settings);
    settings
}

/// Points CEF at the resources next to the loaded `libcef.so`, whose real
/// location is read from `/proc/self/maps` since it may come through the rpath.
#[cfg(target_os = "linux")]
fn apply_resource_dirs(settings: &mut Settings) {
    let maps = fs::read_to_string("/proc/self/maps").unwrap_or_default();
    if let Some(dir) = crate::paths::libcef_dir_from_maps(&maps) {
        settings.resources_dir_path = CefString::from(dir.to_string_lossy().as_ref());
        settings.locales_dir_path = CefString::from(dir.join("locales").to_string_lossy().as_ref());
    }
}

/// Leaves the resource directories to CEF, which finds them next to its library.
#[cfg(not(target_os = "linux"))]
fn apply_resource_dirs(_settings: &mut Settings) {}

/// Queues `job` to run on the CEF UI thread; callable from any thread.
pub fn post(job: impl FnOnce() + Send + 'static) {
    ui::post(job);
}

/// Queues `job` to run on the CEF UI thread after `delay_ms` milliseconds; callable from any thread.
pub fn post_later(delay_ms: i64, job: impl FnOnce() + Send + 'static) {
    ui::post_later(delay_ms, job);
}

/// Ends the message loop; call on the UI thread. Open browsers are not closed first.
pub fn quit() {
    quit_message_loop();
}
