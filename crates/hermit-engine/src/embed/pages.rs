//! The registry of windowless browsers, their size and listener, and the commands that act on a whole browser.
//!
//! The registry lives on the CEF UI thread. No borrow of it is held while CEF
//! runs, because CEF calls back into the handlers, which read the registry.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use cef::{
    Browser, BrowserHost, BrowserSettings, CefString, Client, ImplBrowser, ImplBrowserHost,
    ImplFrame, PaintElementType, Registration, WindowInfo, browser_host_create_browser,
    quit_message_loop,
};

use super::client;
use super::config::{BrowserOptions, EmbedError};
use super::contexts;
use super::listener::{PageId, PageListener, ScriptFrame};
use super::network;
use crate::host::handlers::no_parent_window;

/// The size and scale a browser is shown at.
#[derive(Debug, Clone, Copy)]
pub(super) struct ViewSize {
    /// Width in device-independent pixels.
    pub width: u32,
    /// Height in device-independent pixels.
    pub height: u32,
    /// Device scale factor.
    pub scale: f32,
}

/// What the embedder's browser needs between calls.
struct Entry {
    /// The CEF browser, once CEF has created it.
    browser: Option<Browser>,
    /// The size and scale to paint at.
    view: ViewSize,
    /// Where reports go.
    listener: Rc<dyn PageListener>,
    /// Keeps the DevTools message observer alive.
    observer: Option<Registration>,
    /// The embedder asked to close the browser.
    closing: bool,
    /// An address asked for before the browser existed.
    pending_url: Option<String>,
    /// The zoom factor the embedder chose, kept across navigations; `None` until it chooses one.
    zoom: Option<f64>,
    /// Where the pointer last was, in device-independent pixels.
    pointer: (i32, i32),
    /// Whether the browser reports audio streams, which a popup of it does too.
    audio_events: bool,
    /// The frames per second the browser paints at most, which a popup of it does too.
    frame_rate: i32,
    /// The name of the request context the browser lives in, when it is not the shared one.
    context: Option<String>,
}

thread_local! {
    /// Every open browser by page id; only touched on the UI thread.
    static PAGES: RefCell<HashMap<PageId, Entry>> = RefCell::new(HashMap::new());
    /// Set once the embedder asked to close everything and quit.
    static QUITTING: Cell<bool> = const { Cell::new(false) };
}

/// Creates a windowless browser for `page`; call on the UI thread.
///
/// CEF creates the browser asynchronously: [`PageListener::on_created`] says
/// when it exists. Navigation requested before that is kept, input and resizes
/// before that only change the size it is created with.
///
/// # Errors
///
/// Returns [`EmbedError::DuplicatePage`] when `page` is open, and
/// [`EmbedError::CreateBrowser`] when CEF refuses.
pub fn create_browser(
    page: PageId,
    options: &BrowserOptions,
    listener: Rc<dyn PageListener>,
) -> Result<(), EmbedError> {
    let known = PAGES.with(|pages| pages.borrow().contains_key(&page));
    if known {
        return Err(EmbedError::DuplicatePage(page));
    }
    let (context_key, mut context) = match contexts::acquire(options) {
        Some((key, context)) => (Some(key), Some(context)),
        None => (None, None),
    };
    let entry = Entry {
        browser: None,
        view: ViewSize {
            width: options.width.max(1),
            height: options.height.max(1),
            scale: sanitised_scale(options.scale),
        },
        listener,
        observer: None,
        closing: false,
        pending_url: None,
        zoom: None,
        pointer: (0, 0),
        audio_events: options.audio_events,
        frame_rate: options.frame_rate.max(1),
        context: context_key,
    };
    PAGES.with(|pages| pages.borrow_mut().insert(page, entry));
    let window_info = WindowInfo::default().set_as_windowless(no_parent_window());
    let settings = BrowserSettings {
        windowless_frame_rate: options.frame_rate.max(1),
        ..Default::default()
    };
    let mut client = client::new_client(page, options.audio_events, options.sealed);
    let created = browser_host_create_browser(
        Some(&window_info),
        Some(&mut client),
        Some(&CefString::from(options.url.as_str())),
        Some(&settings),
        None,
        context.as_mut(),
    );
    if created == 1 {
        return Ok(());
    }
    if let Some(entry) = PAGES.with(|pages| pages.borrow_mut().remove(&page))
        && let Some(key) = entry.context
    {
        contexts::release(&key);
    }
    Err(EmbedError::CreateBrowser)
}

/// Registers the windowless browser CEF is about to make for a popup of `parent`, under `page`, and returns the client it is made with and the frame rate it paints at.
///
/// The popup takes its scale and audio reporting from `parent` and starts at `size` in device-independent pixels; `None` when `parent` is gone or `page` is open already.
pub(super) fn register_popup(
    parent: PageId,
    page: PageId,
    listener: Rc<dyn PageListener>,
    size: (u32, u32),
) -> Option<(Client, i32)> {
    let inherited = PAGES.with(|pages| {
        let pages = pages.borrow();
        if pages.contains_key(&page) {
            return None;
        }
        pages.get(&parent).map(|entry| {
            (
                entry.view.scale,
                entry.audio_events,
                entry.frame_rate,
                entry.context.clone(),
            )
        })
    });
    let (scale, audio_events, frame_rate, context) = inherited?;
    if let Some(key) = &context {
        contexts::share(key);
    }
    let entry = Entry {
        browser: None,
        view: ViewSize {
            width: size.0.max(1),
            height: size.1.max(1),
            scale,
        },
        listener,
        observer: None,
        closing: false,
        pending_url: None,
        zoom: None,
        pointer: (0, 0),
        audio_events,
        frame_rate,
        context,
    };
    PAGES.with(|pages| pages.borrow_mut().insert(page, entry));
    Some((client::new_client(page, audio_events, false), frame_rate))
}

/// The number Chromium gives the browser of `page`, which names it in the counters of the ad blocker; `None` until the browser exists.
#[must_use]
pub fn browser_identifier(page: PageId) -> Option<i32> {
    PAGES.with(|pages| {
        pages
            .borrow()
            .get(&page)
            .and_then(|entry| entry.browser.as_ref().map(ImplBrowser::identifier))
    })
}

/// Paints the whole view of `page` again, as after the embedder started showing it.
pub fn invalidate(page: PageId) {
    with_host(page, |host| host.invalidate(PaintElementType::VIEW));
}

/// Hands the reports of `page` to `listener` from now on, as when the embedder takes over a popup it held; returns whether `page` is open.
pub fn set_listener(page: PageId, listener: Rc<dyn PageListener>) -> bool {
    PAGES.with(|pages| {
        pages
            .borrow_mut()
            .get_mut(&page)
            .map(|entry| entry.listener = listener)
            .is_some()
    })
}

/// Returns a usable scale factor: finite and at least 1.
fn sanitised_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale >= 1.0 {
        scale
    } else {
        1.0
    }
}

/// Closes the browser of `page`; [`PageListener::on_closed`] follows with `requested` set.
pub fn close_browser(page: PageId) {
    let browser = PAGES.with(|pages| {
        let mut pages = pages.borrow_mut();
        pages.get_mut(&page).map(|entry| {
            entry.closing = true;
            entry.browser.clone()
        })
    });
    if let Some(host) = browser.flatten().and_then(|browser| browser.host()) {
        host.close_browser(1);
    }
}

/// Closes every browser and ends the message loop once the last one is gone; ends it at once when none is open.
pub fn close_all_and_quit() {
    QUITTING.with(|quitting| quitting.set(true));
    let pages: Vec<PageId> = PAGES.with(|pages| pages.borrow().keys().copied().collect());
    if pages.is_empty() {
        quit_message_loop();
        return;
    }
    for page in pages {
        close_browser(page);
    }
}

/// Gives the browser of `page` a new size and scale; call on the UI thread.
pub fn resize(page: PageId, width: u32, height: u32, scale: f32) {
    let browser = PAGES.with(|pages| {
        let mut pages = pages.borrow_mut();
        pages.get_mut(&page).map(|entry| {
            entry.view = ViewSize {
                width: width.max(1),
                height: height.max(1),
                scale: sanitised_scale(scale),
            };
            entry.browser.clone()
        })
    });
    if let Some(host) = browser.flatten().and_then(|browser| browser.host()) {
        host.notify_screen_info_changed();
        host.was_resized();
    }
}

/// Tells the browser of `page` whether it has the keyboard focus.
pub fn set_focus(page: PageId, focused: bool) {
    with_host(page, |host| host.set_focus(i32::from(focused)));
}

/// Navigates the main frame of `page` to `url`.
///
/// Before the browser exists the address is kept and loaded once it does.
pub fn load_url(page: PageId, url: &str) {
    let browser = PAGES.with(|pages| {
        let mut pages = pages.borrow_mut();
        pages.get_mut(&page).map(|entry| {
            if entry.browser.is_none() {
                entry.pending_url = Some(url.to_string());
            }
            entry.browser.clone()
        })
    });
    if let Some(frame) = browser.flatten().and_then(|browser| browser.main_frame()) {
        frame.load_url(Some(&CefString::from(url)));
    }
}

/// Goes back one entry of the history of `page`.
pub fn go_back(page: PageId) {
    with_browser(page, |browser| browser.go_back());
}

/// Goes forward one entry of the history of `page`.
pub fn go_forward(page: PageId) {
    with_browser(page, |browser| browser.go_forward());
}

/// Reloads `page`.
pub fn reload(page: PageId) {
    with_browser(page, |browser| browser.reload());
}

/// Reloads `page`, bypassing the cache.
pub fn reload_ignoring_cache(page: PageId) {
    with_browser(page, |browser| browser.reload_ignore_cache());
}

/// Looks for `text` in `page` and marks the matches; the count arrives at [`PageListener::on_find_result`].
///
/// `find_next` steps from the current match to the next one, backwards when
/// `forward` is false, instead of starting a new search.
pub fn find(page: PageId, text: &str, forward: bool, match_case: bool, find_next: bool) {
    with_host(page, |host| {
        host.find(
            Some(&CefString::from(text)),
            i32::from(forward),
            i32::from(match_case),
            i32::from(find_next),
        );
    });
}

/// Ends the search of `page`; the marks go away, and so does the selection when `clear_selection` is set.
pub fn stop_find(page: PageId, clear_selection: bool) {
    with_host(page, |host| host.stop_finding(i32::from(clear_selection)));
}

/// The CEF zoom level of a zoom factor: CEF zooms by 1.2 to the power of the level.
fn level_of(factor: f64) -> f64 {
    factor.ln() / 1.2_f64.ln()
}

/// The zoom factor of a CEF zoom level.
fn factor_of(level: f64) -> f64 {
    1.2_f64.powf(level)
}

/// Zooms the content of `page` to `factor` (1 is 100%) and keeps that zoom across navigations.
///
/// CEF remembers a zoom per host, so another page on the same host shows it
/// too until it is given a zoom of its own. A factor that is not positive and
/// finite is ignored.
pub fn set_zoom_factor(page: PageId, factor: f64) {
    if !(factor.is_finite() && factor > 0.0) {
        return;
    }
    PAGES.with(|pages| {
        if let Some(entry) = pages.borrow_mut().get_mut(&page) {
            entry.zoom = Some(factor);
        }
    });
    apply_zoom(page);
}

/// The zoom factor of `page` as the browser shows it, once the browser exists.
#[must_use]
pub fn zoom_factor(page: PageId) -> Option<f64> {
    with_host(page, |host| factor_of(host.zoom_level()))
}

/// Gives the browser of `page` the zoom its embedder chose, when the engine shows another one.
pub(super) fn apply_zoom(page: PageId) {
    let wanted = PAGES.with(|pages| pages.borrow().get(&page).and_then(|entry| entry.zoom));
    let Some(wanted) = wanted else { return };
    with_host(page, |host| {
        let level = level_of(wanted);
        if (host.zoom_level() - level).abs() > 1e-6 {
            host.set_zoom_level(level);
        }
    });
}

/// Runs the JavaScript `code` in a frame of `page`; nothing comes back, so a script reports through the console (see [`PageListener::on_console`]).
pub fn execute_script(page: PageId, frame: ScriptFrame, code: &str) {
    let found = with_browser(page, |browser| match frame {
        ScriptFrame::Main => browser.main_frame(),
        ScriptFrame::Focused => browser.focused_frame().or_else(|| browser.main_frame()),
    })
    .flatten();
    if let Some(frame) = found {
        frame.execute_java_script(Some(&CefString::from(code)), None, 0);
    }
}

/// Mutes or unmutes the sound of `page`.
pub fn set_audio_muted(page: PageId, muted: bool) {
    with_host(page, |host| host.set_audio_muted(i32::from(muted)));
}

/// Whether the sound of `page` is muted.
#[must_use]
pub fn is_audio_muted(page: PageId) -> bool {
    with_host(page, |host| host.is_audio_muted() == 1).unwrap_or(false)
}

/// Ends the fullscreen of an element of `page`.
pub fn exit_fullscreen(page: PageId) {
    with_host(page, |host| host.exit_fullscreen(0));
}

/// Stops the load under way in `page`.
pub fn stop_loading(page: PageId) {
    with_browser(page, |browser| browser.stop_load());
}

/// An editing command the focused frame of a browser runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditCommand {
    /// Cuts what is marked.
    Cut,
    /// Copies what is marked.
    Copy,
    /// Pastes the clipboard.
    Paste,
    /// Marks everything.
    SelectAll,
    /// Takes back the last change.
    Undo,
    /// Makes the change that was taken back again.
    Redo,
    /// Deletes what is marked.
    Delete,
}

/// Runs `command` in the frame of `page` that holds the keyboard, or its main frame when none does.
///
/// A windowless browser has no shell that binds editing shortcuts, so the
/// embedder runs them itself.
pub fn edit(page: PageId, command: EditCommand) {
    let frame = with_browser(page, |browser| {
        browser.focused_frame().or_else(|| browser.main_frame())
    })
    .flatten();
    let Some(frame) = frame else { return };
    match command {
        EditCommand::Cut => frame.cut(),
        EditCommand::Copy => frame.copy(),
        EditCommand::Paste => frame.paste(),
        EditCommand::SelectAll => frame.select_all(),
        EditCommand::Undo => frame.undo(),
        EditCommand::Redo => frame.redo(),
        EditCommand::Delete => frame.del(),
    }
}

/// Sends one DevTools protocol message, a JSON object with `id` and `method`, to `page`.
///
/// The answer arrives at [`PageListener::on_devtools_message`]. Returns whether
/// the message was handed to the browser.
pub fn send_devtools_message(page: PageId, message: &[u8]) -> bool {
    with_host(page, |host| host.send_dev_tools_message(Some(message)) == 1).unwrap_or(false)
}

/// Runs `action` with the CEF browser of `page` if it exists; call on the UI thread.
pub(super) fn with_browser<R>(page: PageId, action: impl FnOnce(&Browser) -> R) -> Option<R> {
    let browser = PAGES.with(|pages| {
        pages
            .borrow()
            .get(&page)
            .and_then(|entry| entry.browser.clone())
    });
    browser.as_ref().map(action)
}

/// Runs `action` with the browser host of `page` if the browser exists; call on the UI thread.
pub(super) fn with_host<R>(page: PageId, action: impl FnOnce(&BrowserHost) -> R) -> Option<R> {
    with_browser(page, |browser| browser.host())
        .flatten()
        .as_ref()
        .map(action)
}

/// Remembers where the pointer last was over `page`.
pub(super) fn note_pointer(page: PageId, x: i32, y: i32) {
    PAGES.with(|pages| {
        if let Some(entry) = pages.borrow_mut().get_mut(&page) {
            entry.pointer = (x, y);
        }
    });
}

/// Returns where the pointer last was over `page`.
pub(super) fn pointer_of(page: PageId) -> (i32, i32) {
    PAGES.with(|pages| {
        pages
            .borrow()
            .get(&page)
            .map_or((0, 0), |entry| entry.pointer)
    })
}

/// Returns the size and scale of `page`.
pub(super) fn view_of(page: PageId) -> Option<ViewSize> {
    PAGES.with(|pages| pages.borrow().get(&page).map(|entry| entry.view))
}

/// Returns the listener of `page`.
pub(super) fn listener_of(page: PageId) -> Option<Rc<dyn PageListener>> {
    PAGES.with(|pages| {
        pages
            .borrow()
            .get(&page)
            .map(|entry| Rc::clone(&entry.listener))
    })
}

/// Records the browser CEF created for `page`: closes it at once when the embedder
/// already asked, otherwise starts the DevTools observer, loads a pending address and reports.
pub(super) fn attach(page: PageId, browser: &Browser) {
    let attached = PAGES.with(|pages| {
        let mut pages = pages.borrow_mut();
        pages.get_mut(&page).map(|entry| {
            entry.browser = Some(browser.clone());
            (
                Rc::clone(&entry.listener),
                entry.closing,
                entry.pending_url.take(),
            )
        })
    });
    let Some((listener, closing, pending)) = attached else {
        if let Some(host) = browser.host() {
            host.close_browser(1);
        }
        return;
    };
    let Some(host) = browser.host() else { return };
    if closing {
        host.close_browser(1);
        return;
    }
    let mut observer = client::new_devtools_observer(page);
    let registration = host.add_dev_tools_message_observer(Some(&mut observer));
    PAGES.with(|pages| {
        if let Some(entry) = pages.borrow_mut().get_mut(&page) {
            entry.observer = registration;
        }
    });
    if let (Some(url), Some(frame)) = (pending, browser.main_frame()) {
        frame.load_url(Some(&CefString::from(url.as_str())));
    }
    listener.on_created(page);
}

/// Forgets the browser of `page` once CEF closed it, reports it, and ends the
/// message loop when a quit was asked for and this was the last browser.
pub(super) fn detach(page: PageId) {
    let removed = PAGES.with(|pages| pages.borrow_mut().remove(&page));
    if let Some(entry) = removed {
        let requested = entry.closing;
        if let Some(id) = entry.browser.as_ref().map(ImplBrowser::identifier) {
            network::forget(id);
        }
        if let Some(key) = &entry.context {
            contexts::release(key);
        }
        let listener = Rc::clone(&entry.listener);
        drop(entry);
        listener.on_closed(page, requested);
    }
    let finished = QUITTING.with(Cell::get) && PAGES.with(|pages| pages.borrow().is_empty());
    if finished {
        quit_message_loop();
    }
}
