//! Holds the navigation and script requests of a page to the origin
//! restriction, with the DevTools `Fetch` domain.
//!
//! Around a tool of an agent the page's requests of the kinds that matter are
//! paused, and each is let through or failed by the policy. A page that no
//! tool ran on lately is left alone, so ordinary browsing pays nothing for it.

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::cdp::Cdp;
use crate::ext::Shared;
use crate::origins::GRACE;
use crate::page::Page;

/// The kinds of request held while only navigation is watched.
const NAVIGATION: [&str; 1] = ["Document"];

/// The kinds of request held additionally while a script of an agent may run.
const SCRIPT: [&str; 6] = [
    "XHR",
    "Fetch",
    "EventSource",
    "Ping",
    "CSPViolationReport",
    "Other",
];

/// The `Fetch.enable` patterns for the kinds of request to hold.
fn patterns(scripted: bool) -> Value {
    let kinds = NAVIGATION
        .iter()
        .chain(SCRIPT.iter().filter(|_| scripted))
        .map(|kind| json!({ "urlPattern": "*", "resourceType": kind }))
        .collect::<Vec<_>>();
    Value::Array(kinds)
}

/// Starts holding the requests of `page` for a tool that begins,
/// when agents are restricted; failures are ignored, the restriction then
/// holds only for what the host vetoes itself.
pub(crate) async fn open(page: &Page) {
    let policy = &page.shared().origins;
    if !policy.restricted() {
        return;
    }
    let scripted = policy.scripted(page.id());
    let _ = page
        .call("Fetch.enable", json!({ "patterns": patterns(scripted) }))
        .await;
}

/// Stops holding the requests of `page` once the grace period after the last
/// tool passed without another tool starting.
pub(crate) fn close_later(page: &Page) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let page = page.clone();
    runtime.spawn(async move {
        tokio::time::sleep(GRACE + Duration::from_millis(250)).await;
        if page.shared().origins.idle(page.id(), Instant::now()) {
            let _ = page.call("Fetch.disable", json!({})).await;
        }
    });
}

/// Answers the paused request the event `params` describe on the page `id`:
/// fails it when the policy refuses it, lets it go otherwise.
async fn answer(cdp: Cdp, session: String, id: String, shared: Arc<Shared>, params: Value) {
    let Some(request) = params.get("requestId").and_then(Value::as_str) else {
        return;
    };
    let url = params
        .pointer("/request/url")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let kind = params
        .get("resourceType")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let frame = params.get("frameId").and_then(Value::as_str);
    let refusal = if kind.eq_ignore_ascii_case("document") {
        let subframe = frame.is_some_and(|frame| frame != id);
        shared.origins.guard(&id, url, subframe)
    } else {
        shared.origins.guard_request(&id, url, kind)
    };
    let (method, body) = if refusal.is_some() {
        (
            "Fetch.failRequest",
            json!({ "requestId": request, "errorReason": "BlockedByClient" }),
        )
    } else {
        ("Fetch.continueRequest", json!({ "requestId": request }))
    };
    let _ = cdp.send(Some(&session), method, body).await;
}

/// Answers the `Fetch.requestPaused` events of `page` for as long as the
/// connection lives.
pub(crate) fn listen(page: &Page) {
    let mut events = page.cdp().subscribe();
    let cdp = page.cdp().clone();
    let session = page.session().to_string();
    let id = page.id().to_string();
    let shared = page.shared().clone();
    tokio::spawn(async move {
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            };
            if event.session_id.as_deref() != Some(session.as_str())
                || event.method != "Fetch.requestPaused"
            {
                continue;
            }
            tokio::spawn(answer(
                cdp.clone(),
                session.clone(),
                id.clone(),
                shared.clone(),
                event.params,
            ));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Scripting adds the script kinds to the navigation kind.
    #[test]
    fn patterns_follow_scripting() {
        assert_eq!(patterns(false).as_array().map(Vec::len), Some(1));
        assert_eq!(patterns(true).as_array().map(Vec::len), Some(7));
    }
}
