//! Process-wide state of the browser process of the helper.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use cef::{Browser, ImplBrowser, ImplBrowserHost, Window, quit_message_loop};
use hermit_engine::cli::CliOptions;
use hermit_engine::protocol::{Closed, HelperMessage};
use hermit_engine::writer::OutputHandle;

use super::ui;

/// How long the helper waits for a graceful close before it exits anyway.
const SHUTDOWN_WATCHDOG: Duration = Duration::from_secs(10);

/// The size and scale of the page view.
#[derive(Debug, Clone, Copy)]
pub struct ViewSize {
    /// Width in device-independent pixels.
    pub width: u32,
    /// Height in device-independent pixels.
    pub height: u32,
    /// Device scale factor.
    pub scale: f32,
}

/// Everything the CEF callbacks need to know, set once before CEF starts.
#[derive(Debug)]
pub struct Shared {
    /// The command line options of this run.
    pub options: CliOptions,
    /// Queue to the stdout writer thread.
    pub output: OutputHandle,
    /// Current view size.
    pub view: Mutex<ViewSize>,
    /// True once shutdown has begun.
    pub stopping: AtomicBool,
    /// True once the browser object exists.
    pub created: AtomicBool,
}

/// The one [`Shared`] instance.
static SHARED: OnceLock<Shared> = OnceLock::new();

thread_local! {
    /// The browser, only touched on the CEF UI thread.
    static BROWSER: RefCell<Option<Browser>> = const { RefCell::new(None) };
    /// Every open windowless browser, oldest first, only touched on the CEF UI thread.
    static BROWSERS: RefCell<Vec<Browser>> = const { RefCell::new(Vec::new()) };
    /// The top-level window in window mode, only touched on the CEF UI thread.
    static WINDOW: RefCell<Option<Window>> = const { RefCell::new(None) };
}

/// Stores the shared state; later calls are ignored.
pub fn init(shared: Shared) {
    let _ = SHARED.set(shared);
}

/// Returns the shared state.
///
/// # Panics
///
/// Panics when called before [`init`], which cannot happen once CEF runs.
#[must_use]
pub fn shared() -> &'static Shared {
    SHARED
        .get()
        .expect("shared state is initialised before CEF starts")
}

/// Remembers the browser; call on the UI thread.
pub fn set_browser(browser: Option<Browser>) {
    if browser.is_some() {
        shared().created.store(true, Ordering::SeqCst);
    }
    BROWSER.with(|slot| *slot.borrow_mut() = browser);
}

/// Registers a windowless browser; the oldest one still open is the primary
/// browser that host messages and offscreen frames refer to. Call on the UI thread.
pub fn add_browser(browser: Browser) {
    shared().created.store(true, Ordering::SeqCst);
    let primary_missing = BROWSER.with(|slot| slot.borrow().is_none());
    if primary_missing {
        BROWSER.with(|slot| *slot.borrow_mut() = Some(browser.clone()));
    }
    BROWSERS.with(|list| list.borrow_mut().push(browser));
}

/// Forgets a closed windowless browser and returns how many are left.
///
/// When the primary browser is the one that closed, the oldest remaining
/// browser takes its place. Call on the UI thread.
pub fn remove_browser(identifier: i32) -> usize {
    let remaining = BROWSERS.with(|list| {
        let mut list = list.borrow_mut();
        list.retain(|browser| browser.identifier() != identifier);
        list.clone()
    });
    BROWSER.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot
            .as_ref()
            .is_none_or(|browser| browser.identifier() == identifier)
        {
            *slot = remaining.first().cloned();
        }
    });
    remaining.len()
}

/// Reports whether `identifier` is the primary browser; call on the UI thread.
pub fn is_primary(identifier: i32) -> bool {
    BROWSER.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|browser| browser.identifier() == identifier)
    })
}

/// Runs `action` with the browser if there is one; call on the UI thread.
///
/// The slot is not borrowed while `action` runs, so `action` may trigger
/// callbacks that replace the browser.
pub fn with_browser<R>(action: impl FnOnce(&Browser) -> R) -> Option<R> {
    let browser = BROWSER.with(|slot| slot.borrow().clone());
    browser.as_ref().map(action)
}

/// Runs `action` with every open browser: all windowless ones, or the single
/// browser of window mode. Call on the UI thread.
///
/// The list is not borrowed while `action` runs, so `action` may trigger
/// callbacks that open or close browsers.
pub fn with_every_browser(action: impl Fn(&Browser)) {
    let listed = BROWSERS.with(|list| list.borrow().clone());
    if listed.is_empty() {
        with_browser(action);
    } else {
        listed.iter().for_each(action);
    }
}

/// Remembers the top-level window; call on the UI thread.
pub fn set_window(window: Option<Window>) {
    WINDOW.with(|slot| *slot.borrow_mut() = window);
}

/// Runs `action` with the top-level window if there is one; call on the UI thread.
///
/// The slot is not borrowed while `action` runs.
pub fn with_window<R>(action: impl FnOnce(&Window) -> R) -> Option<R> {
    let window = WINDOW.with(|slot| slot.borrow().clone());
    window.as_ref().map(action)
}

/// Marks shutdown as begun and reports it; returns false when it had begun already.
pub fn begin_shutdown(reason: &str) -> bool {
    let state = shared();
    if state.stopping.swap(true, Ordering::SeqCst) {
        return false;
    }
    state.output.send(HelperMessage::Closed(Closed {
        reason: reason.to_string(),
    }));
    true
}

/// Starts a graceful shutdown from any thread.
///
/// The browser is closed on the UI thread, which ends the message loop. A
/// watchdog exits the process if that takes too long.
pub fn request_shutdown(reason: &str) {
    if !begin_shutdown(reason) {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(SHUTDOWN_WATCHDOG);
        std::process::exit(1);
    });
    ui::post(close_browser);
}

/// Closes every browser, or ends the message loop when there is none; UI thread only.
fn close_browser() {
    let listed = BROWSERS.with(|list| list.borrow().clone());
    if listed.is_empty() {
        let closed = with_browser(|browser| {
            if let Some(host) = browser.host() {
                host.close_browser(1);
            }
        });
        if closed.is_none() {
            quit_message_loop();
        }
        return;
    }
    for browser in &listed {
        if let Some(host) = browser.host() {
            host.close_browser(1);
        }
    }
}
