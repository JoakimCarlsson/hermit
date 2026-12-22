//! Request contexts: one per profile, so the cookies, storage and cache of a profile are apart from every other's.
//!
//! A context of a profile kept on disk lives as long as the process. One kept
//! in memory is dropped when its last browser closes, which empties it. The
//! sealed context is of the second kind and is hardened when it is made. All
//! of it runs on the CEF UI thread.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;

use cef::{
    CefString, ImplDictionaryValue, ImplPreferenceManager, ImplValue, RequestContext,
    RequestContextSettings, dictionary_value_create, request_context_create_context, value_create,
};

use super::config::BrowserOptions;

/// The name the sealed documents' context is kept under; no profile can have it.
const SEALED_KEY: &str = "\0sealed-documents";

/// The proxy the sealed context is given, which accepts no connection, so nothing a document starts can leave the machine.
const DEAD_PROXY: &str = "socks5://127.0.0.1:1";

/// A request context and how many browsers use it.
struct Held {
    /// The context.
    context: RequestContext,
    /// How many open browsers live in it.
    users: usize,
    /// Whether it stays when its last browser closes, as a profile kept on disk does.
    kept: bool,
}

thread_local! {
    /// The contexts made so far, by profile name.
    static CONTEXTS: RefCell<HashMap<String, Held>> = RefCell::new(HashMap::new());
}

/// Sets the preference `name` of `context` to the dictionary of `pairs`, and says why it could not be set.
fn set_dictionary(context: &RequestContext, name: &str, pairs: &[(&str, &str)]) -> Option<String> {
    let mut dictionary = dictionary_value_create()?;
    for (key, value) in pairs {
        dictionary.set_string(Some(&CefString::from(*key)), Some(&CefString::from(*value)));
    }
    let mut value = value_create()?;
    value.set_dictionary(Some(&mut dictionary));
    let mut error = CefString::from("");
    let key = CefString::from(name);
    (context.set_preference(Some(&key), Some(&mut value), Some(&mut error)) != 1)
        .then(|| format!("{name}: {error}"))
}

/// Sets the string preference `name` of `context` to `text`, and says why it could not be set.
fn set_text(context: &RequestContext, name: &str, text: &str) -> Option<String> {
    let mut value = value_create()?;
    value.set_string(Some(&CefString::from(text)));
    let mut error = CefString::from("");
    let key = CefString::from(name);
    (context.set_preference(Some(&key), Some(&mut value), Some(&mut error)) != 1)
        .then(|| format!("{name}: {error}"))
}

/// Gives a sealed context its proxy that goes nowhere and its WebRTC policy that opens no direct route, and reports on stderr what it could not.
fn harden(context: &RequestContext) {
    let failures = [
        set_dictionary(
            context,
            "proxy",
            &[
                ("mode", "fixed_servers"),
                ("server", DEAD_PROXY),
                ("bypass_list", "<-loopback>"),
            ],
        ),
        set_text(
            context,
            "webrtc.ip_handling_policy",
            "disable_non_proxied_udp",
        ),
    ];
    for failure in failures.into_iter().flatten() {
        eprintln!("hermit: sealed context: preference not set: {failure}");
    }
}

/// Makes the context of `key`, kept on disk at `path` when there is one.
fn make(path: Option<&std::path::Path>) -> Option<RequestContext> {
    let mut settings = RequestContextSettings::default();
    if let Some(path) = path {
        fs::create_dir_all(path).ok()?;
        let path = fs::canonicalize(path).ok()?;
        settings.cache_path = CefString::from(path.to_string_lossy().as_ref());
        settings.persist_session_cookies = 1;
    }
    request_context_create_context(Some(&settings), None)
}

/// The context the browser of `options` lives in, counted as one more user of it, and the name it is kept under; `None` when it lives in the shared one or the context could not be made.
pub(super) fn acquire(options: &BrowserOptions) -> Option<(String, RequestContext)> {
    let (key, path, sealed) = if options.sealed {
        (SEALED_KEY.to_string(), None, true)
    } else {
        let profile = options.profile.as_ref()?;
        (profile.key.clone(), profile.path.clone(), false)
    };
    let held = CONTEXTS.with(|contexts| {
        let mut contexts = contexts.borrow_mut();
        contexts.get_mut(&key).map(|held| {
            held.users += 1;
            held.context.clone()
        })
    });
    if let Some(context) = held {
        return Some((key, context));
    }
    let context = make(path.as_deref())?;
    if sealed {
        harden(&context);
    }
    CONTEXTS.with(|contexts| {
        contexts.borrow_mut().insert(
            key.clone(),
            Held {
                context: context.clone(),
                users: 1,
                kept: path.is_some(),
            },
        );
    });
    Some((key, context))
}

/// Counts one more user of the context kept under `key`, as when a popup opens in the context of its opener.
pub(super) fn share(key: &str) {
    CONTEXTS.with(|contexts| {
        if let Some(held) = contexts.borrow_mut().get_mut(key) {
            held.users += 1;
        }
    });
}

/// Counts one user fewer of the context kept under `key`, and drops the context when it is kept in memory and none is left.
pub(super) fn release(key: &str) {
    CONTEXTS.with(|contexts| {
        let mut contexts = contexts.borrow_mut();
        let gone = contexts.get_mut(key).is_some_and(|held| {
            held.users = held.users.saturating_sub(1);
            held.users == 0 && !held.kept
        });
        if gone {
            contexts.remove(key);
        }
    });
}
