//! The CEF app object: browser-process switches and browser creation.
//!
//! The structs come from `wrap_*!` macros, which cannot carry doc comments on
//! the generated items, hence the module-level allow.

#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use cef::rc::Rc;
use cef::{
    App, BrowserProcessHandler, CefString, CommandLine, ImplApp, ImplBrowserProcessHandler,
    ImplCommandLine, WindowInfo, WrapApp, WrapBrowserProcessHandler, browser_host_create_browser,
    wrap_app, wrap_browser_process_handler,
};
use hermit_engine::cli::{CliOptions, Mode};
use hermit_engine::privacy::{self, Switch};

use super::state;
use super::{fetch, handlers, prefs, storage, views};

/// Returns the Chromium switches (name, optional value) for the browser process.
pub fn browser_switches(options: &CliOptions) -> Vec<Switch> {
    privacy::browser_switches(options, std::env::var_os("DISPLAY").is_some())
}

/// Creates the windowless browser used by headless and offscreen modes.
fn open_windowless() {
    let shared = state::shared();
    let window_info = WindowInfo::default().set_as_windowless(handlers::no_parent_window());
    let settings = handlers::windowless_settings();
    let mut client = handlers::new_client();
    let url = CefString::from(shared.options.url.as_str());
    let created = browser_host_create_browser(
        Some(&window_info),
        Some(&mut client),
        Some(&url),
        Some(&settings),
        None,
        None,
    );
    if created != 1 {
        eprintln!("hermit: could not create the browser");
        state::request_shutdown("error");
    }
}

wrap_browser_process_handler! {
    pub struct HermitBrowserProcess;

    impl BrowserProcessHandler {
        /// Creates the browser once the CEF context is ready, and starts the
        /// periodic flush of the cookie store.
        fn on_context_initialized(&self) {
            let options = &state::shared().options;
            if !options.allow_vendor_services {
                prefs::apply_and_report();
            }
            if options.mode != Mode::Window {
                prefs::disable_native_printing();
            }
            storage::keep_cookies_flushed();
            if options.adblock && options.adblock_lists.is_empty() {
                fetch::start();
            }
            match options.mode {
                Mode::Window => views::open_window(&options.url, options.width, options.height),
                Mode::Headless | Mode::Offscreen => open_windowless(),
            }
        }
    }
}

wrap_app! {
    pub struct HermitApp {
        browser_process: BrowserProcessHandler,
    }

    impl App {
        /// Adds hermit's switches to the browser process command line.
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
            for (name, value) in browser_switches(&state::shared().options) {
                match value {
                    Some(value) => command_line.append_switch_with_value(
                        Some(&CefString::from(name)),
                        Some(&CefString::from(value.as_str())),
                    ),
                    None => command_line.append_switch(Some(&CefString::from(name))),
                }
            }
        }

        /// Returns the browser process handler.
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(self.browser_process.clone())
        }
    }
}

/// Builds the app object.
pub fn new_app() -> App {
    HermitApp::new(HermitBrowserProcess::new())
}
