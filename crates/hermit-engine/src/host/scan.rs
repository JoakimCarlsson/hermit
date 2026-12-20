//! Generic cosmetic filtering: finding the class names and ids a page uses and
//! hiding the ones the filter lists name.
//!
//! The filter engine lives in the browser process, the DOM in the renderer.
//! The browser asks a frame's renderer for its class names and ids with a
//! process message; the renderer evaluates a small script in the frame's own
//! context (no global is added to the page) and answers with a JSON list; the
//! browser asks the engine which generic selectors apply and adopts them in the
//! frame. A frame is scanned when it has loaded and twice more shortly after, to
//! catch containers that scripts add late. The structs come from `wrap_*!`
//! macros, which cannot carry doc comments, hence the module-level allow.

#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use cef::rc::Rc;
use cef::{
    App, Browser, CefString, Frame, ImplApp, ImplBrowser, ImplFrame, ImplListValue,
    ImplProcessMessage, ImplRenderProcessHandler, ImplV8Context, ImplV8Value, ProcessId,
    ProcessMessage, RenderProcessHandler, WrapApp, WrapRenderProcessHandler,
    process_message_create, wrap_app, wrap_render_process_handler,
};
use hermit_engine::adblock::cosmetic;
use serde::Deserialize;

use super::{adblock, ui};

/// Name of the message that asks a renderer for its classes and ids.
const SCAN_MESSAGE: &str = "hermit.scan";

/// Name of the renderer's answer.
const SCANNED_MESSAGE: &str = "hermit.scanned";

/// Delays after load at which a frame is scanned again, in milliseconds.
const RESCAN_AFTER_MS: [i64; 2] = [2000, 6000];

/// Most names taken from one answer.
const MAX_NAMES: usize = 30_000;

/// Most frames the browser remembers adopted selectors for.
const MAX_FRAMES: usize = 2000;

/// The script the renderer evaluates in the frame: returns a JSON string with
/// every class name (`c`) and id (`i`) in the document.
const SCAN_SCRIPT: &str = "(function(){try{var c=new Set(),i=new Set();\
var n=document.querySelectorAll('[class],[id]');\
for(var k=0;k<n.length;k++){var e=n[k];if(e.id&&typeof e.id==='string')i.add(e.id);\
var l=e.classList;if(l)for(var j=0;j<l.length;j++)c.add(l[j]);}\
return JSON.stringify({c:Array.from(c),i:Array.from(i)});}catch(x){return '';}})()";

/// The answer of a renderer.
#[derive(Debug, Deserialize)]
struct Names {
    /// Class names in use.
    c: Vec<String>,
    /// Ids in use.
    i: Vec<String>,
}

thread_local! {
    /// Selectors already adopted per frame id; UI thread only.
    static ADOPTED: RefCell<HashMap<String, HashSet<String>>> = RefCell::new(HashMap::new());
}

/// Returns the frame's identifier as text.
fn frame_key(frame: &Frame) -> String {
    CefString::from(&frame.identifier()).to_string()
}

/// Forgets what was adopted in a frame; call when the frame starts loading.
pub fn reset_frame(frame: &Frame) {
    let key = frame_key(frame);
    ADOPTED.with(|adopted| adopted.borrow_mut().remove(&key));
}

/// Sends the scan request to the frame's renderer.
fn request_scan(frame: &Frame) {
    if frame.is_valid() != 1 {
        return;
    }
    if let Some(mut message) = process_message_create(Some(&CefString::from(SCAN_MESSAGE))) {
        frame.send_process_message(ProcessId::RENDERER, Some(&mut message));
    }
}

/// Starts scanning a frame that finished loading: now and again after the delays.
pub fn schedule(browser: &Browser, frame: &Frame) {
    let Some(blocker) = adblock::get() else {
        return;
    };
    if !blocker.has_engine() || blocker.is_allowed(browser.identifier()) {
        return;
    }
    request_scan(frame);
    for delay in RESCAN_AFTER_MS {
        let (browser, frame) = (browser.clone(), frame.clone());
        ui::post_later(delay, move || {
            if adblock::get().is_some_and(|blocker| !blocker.is_allowed(browser.identifier())) {
                request_scan(&frame);
            }
        });
    }
}

/// Handles a renderer's answer in the browser process; returns true when the
/// message was ours.
pub fn on_answer(browser: &Browser, frame: &Frame, message: &mut ProcessMessage) -> bool {
    if CefString::from(&message.name()).to_string() != SCANNED_MESSAGE {
        return false;
    }
    let Some(blocker) = adblock::get() else {
        return true;
    };
    let text = message
        .argument_list()
        .map(|list| CefString::from(&list.string(0)).to_string())
        .unwrap_or_default();
    let Ok(mut names) = serde_json::from_str::<Names>(&text) else {
        return true;
    };
    names.c.truncate(MAX_NAMES);
    names.i.truncate(MAX_NAMES);
    let url = CefString::from(&frame.url()).to_string();
    let selectors = blocker.generic_selectors(browser.identifier(), &url, &names.c, &names.i);
    let key = frame_key(frame);
    let fresh: Vec<String> = ADOPTED.with(|adopted| {
        let mut adopted = adopted.borrow_mut();
        if adopted.len() > MAX_FRAMES {
            adopted.clear();
        }
        let seen = adopted.entry(key).or_default();
        selectors
            .into_iter()
            .filter(|selector| seen.insert(selector.clone()))
            .collect()
    });
    let css = cosmetic::stylesheet(fresh.iter().map(String::as_str));
    if let Some(script) = cosmetic::adopt_script(&css) {
        frame.execute_java_script(
            Some(&CefString::from(script.as_str())),
            Some(&CefString::from("hermit://adblock")),
            0,
        );
    }
    true
}

/// Evaluates the scan script in the frame's context and returns its JSON answer.
fn scan_frame(frame: &Frame) -> Option<String> {
    let context = frame.v8_context()?;
    if context.enter() != 1 {
        return None;
    }
    let mut value = None;
    let mut exception = None;
    let ran = context.eval(
        Some(&CefString::from(SCAN_SCRIPT)),
        Some(&CefString::from("hermit://scan")),
        0,
        Some(&mut value),
        Some(&mut exception),
    );
    context.exit();
    let value = value.filter(|value| ran == 1 && value.is_string() == 1)?;
    Some(CefString::from(&value.string_value()).to_string())
}

wrap_render_process_handler! {
    pub struct HermitRenderer;

    impl RenderProcessHandler {
        /// Answers a scan request with the classes and ids of the frame.
        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            let (Some(frame), Some(message)) = (frame, message) else {
                return 0;
            };
            if CefString::from(&message.name()).to_string() != SCAN_MESSAGE {
                return 0;
            }
            let answer = scan_frame(frame).unwrap_or_default();
            if let Some(mut reply) = process_message_create(Some(&CefString::from(SCANNED_MESSAGE)))
                && let Some(list) = reply.argument_list()
            {
                list.set_string(0, Some(&CefString::from(answer.as_str())));
                frame.send_process_message(ProcessId::BROWSER, Some(&mut reply));
            }
            1
        }
    }
}

wrap_app! {
    pub struct HermitRenderApp {
        renderer: RenderProcessHandler,
    }

    impl App {
        /// Returns the render process handler that answers scan requests.
        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(self.renderer.clone())
        }
    }
}

/// Builds the app object of renderer and other subprocesses.
pub fn new_subprocess_app() -> App {
    HermitRenderApp::new(HermitRenderer::new())
}
