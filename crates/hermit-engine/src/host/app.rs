//! The CEF app object: browser-process switches and browser creation.
//!
//! The structs come from `wrap_*!` macros, which cannot carry doc comments on
//! the generated items, hence the module-level allow.

#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use cef::rc::Rc;
use cef::{
    App, BrowserProcessHandler, BrowserSettings, CefString, CommandLine, ImplApp,
    ImplBrowserProcessHandler, ImplCommandLine, WindowInfo, WrapApp, WrapBrowserProcessHandler,
    browser_host_create_browser, wrap_app, wrap_browser_process_handler,
};
use hermit_engine::cli::Mode;

use super::state;
use super::{handlers, views};

/// Frame rate of windowless browsers in headless mode.
const HEADLESS_FPS: i32 = 30;

/// Frame rate of windowless browsers in offscreen mode.
const OFFSCREEN_FPS: i32 = 60;

/// Returns the Chromium switches (name, optional value) for the browser process.
pub fn browser_switches(mode: Mode) -> Vec<(&'static str, Option<&'static str>)> {
    let mut switches = vec![
        ("password-store", Some("basic")),
        ("use-mock-keychain", None),
        ("disable-features", Some("MediaRouter,Translate")),
        ("no-first-run", None),
    ];
    if std::env::var_os("DISPLAY").is_some() {
        switches.push(("ozone-platform", Some("x11")));
    } else if mode != Mode::Window {
        switches.push(("ozone-platform", Some("headless")));
    }
    switches
}

/// Creates the windowless browser used by headless and offscreen modes.
fn open_windowless() {
    let shared = state::shared();
    let rate = if shared.options.mode == Mode::Offscreen {
        OFFSCREEN_FPS
    } else {
        HEADLESS_FPS
    };
    let window_info = WindowInfo::default().set_as_windowless(0);
    let settings = BrowserSettings {
        windowless_frame_rate: rate,
        ..Default::default()
    };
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
        /// Creates the browser once the CEF context is ready.
        fn on_context_initialized(&self) {
            let options = &state::shared().options;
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
            for (name, value) in browser_switches(state::shared().options.mode) {
                match value {
                    Some(value) => command_line.append_switch_with_value(
                        Some(&CefString::from(name)),
                        Some(&CefString::from(value)),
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
