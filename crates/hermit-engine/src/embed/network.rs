//! What the engine does to the requests of a browser: the ad and tracker blocker, which every ordinary browser is
//! held to while one is installed, and the sealed filter, which lets a sealed browser reach only what is inside its
//! document.
//!
//! The handlers come from `wrap_*!` macros, which cannot carry doc comments on the generated items, hence the
//! module-level allow. They run on Chromium's IO thread, so everything they read is shared through locks.

#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use std::sync::{Arc, RwLock};

use cef::rc::Rc;
use cef::{
    Browser, Callback, CefString, Frame, ImplBrowser, ImplFrame, ImplRequest,
    ImplResourceRequestHandler, Request, ResourceRequestHandler, ReturnValue,
    WrapResourceRequestHandler, wrap_resource_request_handler,
};

use crate::adblock::allow::{host_of, is_loopback};
use crate::adblock::blocker::Blocker;
use crate::adblock::kind::ResourceKind;

/// The ad and tracker blocker every ordinary browser is held to, or `None` while blocking is off.
static BLOCKER: RwLock<Option<Arc<Blocker>>> = RwLock::new(None);

/// The schemes whose requests a sealed browser may make: what is inside the document or made by it.
const SEALED_SCHEMES: [&str; 3] = ["data", "blob", "about"];

/// Turns the ad and tracker blocker on with `blocker`, or off with `None`. Browsers keep their counters across the change.
pub fn set_blocker(blocker: Option<Arc<Blocker>>) {
    if let Ok(mut slot) = BLOCKER.write() {
        *slot = blocker;
    }
}

/// The blocker in force, if blocking is on.
pub(super) fn blocker() -> Option<Arc<Blocker>> {
    BLOCKER.read().ok().and_then(|slot| slot.clone())
}

/// Forgets the counters of the closed browser `browser`.
pub(super) fn forget(browser: i32) {
    if let Some(blocker) = blocker() {
        blocker.forget(browser);
    }
}

/// Whether a sealed browser may make a request for `url`: only for a `data:`, `blob:` or `about:` address.
#[must_use]
pub fn sealed_allows(url: &str) -> bool {
    let Some((scheme, _)) = url.trim_start().split_once(':') else {
        return false;
    };
    let scheme = scheme.to_ascii_lowercase();
    scheme
        .chars()
        .all(|letter| letter.is_ascii_alphanumeric() || "+.-".contains(letter))
        && SEALED_SCHEMES.contains(&scheme.as_str())
}

/// Whether `url` is a web address the blocker may work on: `http` or `https` and not this machine.
fn blockable(url: &str) -> bool {
    (url.starts_with("http://") || url.starts_with("https://"))
        && host_of(url).is_some_and(|host| !is_loopback(&host))
}

/// Starts counting the top-level document `url` for `browser`, or stops counting for it when the blocker leaves the address alone.
fn navigated(blocker: &Blocker, browser: i32, url: &str) {
    if blockable(url) {
        blocker.navigated(browser, url);
    } else {
        blocker.forget(browser);
    }
}

/// The address of a CEF request.
fn request_url(request: &Request) -> String {
    CefString::from(&request.url()).to_string()
}

/// The resource kind of a CEF request.
fn request_kind(request: &Request) -> ResourceKind {
    ResourceKind::from_cef_code(*request.resource_type().as_ref() as i32)
}

/// Hides what the blocker's cosmetic rules hide in the frame that starts loading, when the blocker works on the page of `browser`.
pub(super) fn inject_cosmetics(browser: &Browser, frame: &Frame) {
    let Some(blocker) = blocker() else { return };
    let id = browser.identifier();
    if !blocker.tracks(id) {
        return;
    }
    let url = CefString::from(&frame.url()).to_string();
    if let Some(script) = blocker.cosmetic_script(id, &url) {
        frame.execute_java_script(
            Some(&CefString::from(script.as_str())),
            Some(&CefString::from("embed://adblock")),
            0,
        );
    }
}

wrap_resource_request_handler! {
    pub struct EmbedBlocking;

    impl ResourceRequestHandler {
        /// Cancels the requests the blocker stops and notes the top-level documents as the page a browser shows.
        fn on_before_resource_load(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            let (Some(blocker), Some(browser), Some(request)) = (blocker(), browser, request)
            else {
                return ReturnValue::CONTINUE;
            };
            let kind = request_kind(request);
            let url = request_url(request);
            if kind == ResourceKind::MainFrame {
                navigated(&blocker, browser.identifier(), &url);
                return ReturnValue::CONTINUE;
            }
            if blocker.should_block(browser.identifier(), &url, kind) {
                ReturnValue::CANCEL
            } else {
                ReturnValue::CONTINUE
            }
        }

        /// Follows the redirects of top-level documents, so that the counters and the allowlist see where the page ends up.
        fn on_resource_redirect(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _response: Option<&mut cef::Response>,
            new_url: Option<&mut CefString>,
        ) {
            let (Some(blocker), Some(browser), Some(request), Some(new_url)) =
                (blocker(), browser, request, new_url)
            else {
                return;
            };
            if request_kind(request) == ResourceKind::MainFrame {
                navigated(&blocker, browser.identifier(), &new_url.to_string());
            }
        }
    }
}

wrap_resource_request_handler! {
    pub struct EmbedSealed;

    impl ResourceRequestHandler {
        /// Cancels every request of a sealed browser that is not for a `data:`, `blob:` or `about:` address.
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            match request {
                Some(request) if sealed_allows(&request_url(request)) => ReturnValue::CONTINUE,
                _ => ReturnValue::CANCEL,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sealed browser reaches only addresses inside its document.
    #[test]
    fn sealed_browsers_reach_only_their_document() {
        for url in ["data:text/html,hi", "blob:null/1", "about:blank", " DATA:x"] {
            assert!(sealed_allows(url), "{url}");
        }
        for url in [
            "http://a.test/",
            "file:///etc/passwd",
            "ws://a.test/",
            "nothing",
            "",
            "ftp:x",
        ] {
            assert!(!sealed_allows(url), "{url}");
        }
    }

    /// The blocker works on web addresses that are not this machine.
    #[test]
    fn blocker_leaves_this_machine_alone() {
        assert!(blockable("https://example.com/a"));
        assert!(!blockable("http://localhost:8080/"));
        assert!(!blockable("http://127.0.0.1/"));
        assert!(!blockable("data:text/html,x"));
    }
}
