//! Tools that move, inspect or steer a page beyond the core set: back,
//! forward, reload, raw protocol commands, highlighting and measuring
//! elements, forms and dialogs.

use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;

use crate::answer::Caller;
use crate::cdp::{Cdp, Event};
use crate::cdp_policy;
use crate::diff::DiffMode;
use crate::elements;
use crate::error::{Error, Result};
use crate::ext::Body;
use crate::keys;
use crate::page::Page;
use crate::settle::SettleKind;
use crate::tools::{ToolDef, ToolSet};

/// How long loading a page may take, in milliseconds.
const LOADING_MS: u64 = 20_000;

/// The most characters of a protocol command's result that are given back.
const MOST_RESULT: usize = 20_000;

/// How long a raw protocol command may take, in seconds.
const COMMAND_SECONDS: u64 = 30;

/// The schema of the `ref` argument.
fn ref_schema() -> Value {
    json!({
        "type": ["integer", "string"],
        "description": "Element ref from a snapshot, such as 5, \"5\" or \"e5\".",
    })
}

/// The schema of the `selector` argument.
fn selector_schema() -> Value {
    json!({ "type": "string", "description": "CSS selector of the element, when no ref is given." })
}

/// Builds the definition of a tool: `properties` plus the `tab` every page
/// tool takes.
pub(crate) fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolDef {
    let mut properties = properties;
    properties["tab"] =
        json!({ "type": "string", "description": "Tab id, default the active tab." });
    let mut schema = json!({ "type": "object", "properties": properties });
    if !required.is_empty() {
        schema["required"] = json!(required);
    }
    ToolDef {
        name: name.to_string(),
        description: description.to_string(),
        input_schema: schema,
    }
}

/// Adds the `diff` argument of tools whose answer carries a page change.
fn with_diff(mut def: ToolDef) -> ToolDef {
    def.input_schema["properties"]["diff"] = json!({
        "type": "string",
        "enum": ["full", "summary", "none"],
        "description": "How much of the page change the answer carries.",
    });
    def
}

/// The page of the `tab` argument, the active tab when absent.
///
/// # Errors
/// Fails with [`Error::NotFound`] for an unknown tab.
pub(crate) async fn page_of(set: &ToolSet, args: &Value) -> Result<Page> {
    set.browser()
        .page(args.get("tab").and_then(Value::as_str))
        .await
}

/// The `diff` argument: how much of the page change the answer carries.
///
/// # Errors
/// Fails with [`Error::InvalidArgument`] for an unknown mode.
pub(crate) fn diff_of(args: &Value) -> Result<DiffMode> {
    match args.get("diff") {
        None | Some(Value::Null) => Ok(DiffMode::default()),
        Some(given) => serde_json::from_value(given.clone())
            .map_err(|_| Error::InvalidArgument("give diff as full, summary or none".into())),
    }
}

/// The tools of this family for the tool listing.
pub(crate) fn definitions() -> Vec<ToolDef> {
    let element = || {
        json!({
            "ref": ref_schema(),
            "selector": selector_schema(),
        })
    };
    let mut highlight = element();
    highlight["duration_ms"] = json!({ "type": "integer" });
    highlight["label"] =
        json!({ "type": "string", "description": "A short caption shown on the outline." });
    vec![
        with_diff(tool(
            "back",
            "Go back one page in the history and wait for it to load and settle.",
            json!({}),
            &[],
        )),
        with_diff(tool(
            "forward",
            "Go forward one page in the history and wait for it to load and settle.",
            json!({}),
            &[],
        )),
        with_diff(tool(
            "reload",
            "Load the page again and wait for it to load and settle.",
            json!({}),
            &[],
        )),
        tool(
            "cdp",
            &format!(
                "Send one raw Chrome DevTools Protocol command to the page and get its JSON result, cut at {MOST_RESULT} characters (a cut result is no longer valid JSON). Only a conservative allowlist is accepted so that it cannot leave the agent origin restriction or touch files: {}. Everything else is refused with a message, including all navigation, `Target.*`, `Browser.*`, `IO.*`, `Fetch.*`, `Storage.*`, other `Network.*`, `Input.*` and the device-size and user-agent commands (use emulate for those). `Page.captureScreenshot` always gives a PNG, returned as a picture. Commands that change the page or its state (DOM and CSS edits, emulated media) are allowed and stay until undone. A command that takes over {COMMAND_SECONDS} seconds fails.",
                cdp_policy::allowed_text()
            ),
            json!({
                "method": { "type": "string", "description": "The command, such as DOM.getDocument or Runtime.evaluate." },
                "params": { "type": "object", "description": "The command's parameters, as the protocol defines them." },
            }),
            &["method"],
        ),
        tool(
            "highlight",
            "Outline an element, given by `ref` or `selector`, in the page for a moment so the person watching sees what you mean. It scrolls the element into view and returns at once; the outline fades after `duration_ms` (default 2000, from 200 to 10000), and a screenshot taken meanwhile shows it.",
            highlight,
            &[],
        ),
        tool(
            "bounding_box",
            "Say where an element, given by `ref` or `selector`, is, without moving the page: `x`, `y`, `width` and `height` in CSS pixels from the top left of the viewport, `pageX` and `pageY` from the top left of the page, and whether it is `inViewport`.",
            element(),
            &[],
        ),
        with_diff(tool(
            "fill_form",
            "Fill in several fields in one call, in order, stopping at the first that fails. A text field takes a string as `value` (as fill does, replacing what is there), a list (`select`) takes the option's value or text (as select does), a checkbox or radio button takes `true` to tick it or `false` to clear it.",
            json!({
                "fields": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": elements::MOST_FIELDS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "ref": ref_schema(),
                            "selector": selector_schema(),
                            "value": { "type": ["string", "boolean"] },
                        },
                        "required": ["value"],
                    },
                },
            }),
            &["fields"],
        )),
        tool(
            "handle_dialog",
            "Answer the JavaScript dialog that stops the page, accepting or dismissing it. Where dialogs are answered automatically, there is nothing to answer and this says so.",
            json!({
                "accept": { "type": "boolean", "description": "true presses OK, false presses Cancel." },
                "prompt_text": { "type": "string", "description": "Text for a prompt dialog." },
            }),
            &["accept"],
        ),
    ]
}

/// Runs `name` when it is a tool of this family; nothing otherwise.
pub(crate) async fn call(
    set: &ToolSet,
    _caller: &Caller,
    name: &str,
    args: &Value,
) -> Option<Result<Body>> {
    match name {
        "back" => Some(travel(set, args, -1).await),
        "forward" => Some(travel(set, args, 1).await),
        "reload" => Some(travel(set, args, 0).await),
        "cdp" => Some(cdp(set, args).await),
        "highlight" => Some(elements::highlight(set, args).await),
        "bounding_box" => Some(elements::bounding_box(set, args).await),
        "fill_form" => Some(elements::fill_form(set, args).await),
        "handle_dialog" => Some(handle_dialog(set, args).await),
        _ => None,
    }
}

/// The index of the history entry `step` places from `current`, `0` meaning
/// the one shown.
///
/// # Errors
/// Returns the message for the agent when the history has no such entry.
fn destination(
    entries: usize,
    current: i64,
    step: i64,
) -> std::result::Result<usize, &'static str> {
    if step < 0 && current <= 0 {
        return Err("There is no earlier page.");
    }
    let at =
        usize::try_from(current + step).map_err(|_| "There is no such page in the history.")?;
    if step > 0 && at >= entries {
        return Err("There is no later page.");
    }
    if at >= entries {
        return Err("There is no such page in the history.");
    }
    Ok(at)
}

/// Waits until the page has loaded, or a state of the same document took the
/// place of the one shown, or the main frame `frame` stopped loading (what a
/// page restored from the back-forward cache does instead of firing a load
/// event), or [`LOADING_MS`] passed.
async fn arrival(mut events: Receiver<Event>, session: &str, frame: &str) {
    let wait = async {
        loop {
            match events.recv().await {
                Ok(event) if event.session_id.as_deref() == Some(session) => {
                    let done = match event.method.as_str() {
                        "Page.loadEventFired" | "Page.navigatedWithinDocument" => true,
                        "Page.frameStoppedLoading" => {
                            event.params["frameId"].as_str() == Some(frame)
                        }
                        _ => false,
                    };
                    if done {
                        break;
                    }
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_millis(LOADING_MS), wait).await;
}

/// Moves `step` places through the history, `-1` for back and `1` for
/// forward, or reloads at `0`, and ends when the page has loaded and settled.
///
/// # Errors
/// Fails when the history has no such entry, for an unknown tab or when the
/// browser refuses.
async fn travel(set: &ToolSet, args: &Value, step: i64) -> Result<Body> {
    let page = page_of(set, args).await?.with_diff(diff_of(args)?);
    let history = page.call("Page.getNavigationHistory", json!({})).await?;
    let entries = history["entries"].as_array().cloned().unwrap_or_default();
    let current = history["currentIndex"].as_i64().unwrap_or(0);
    let at = destination(entries.len(), current, step).map_err(|why| Error::Page(why.into()))?;
    let url = entries[at]["url"].as_str().unwrap_or_default().to_string();
    let mark = page.mark();
    let events = page.cdp().subscribe();
    let message = match step {
        0 => {
            page.call("Page.reload", json!({})).await?;
            format!("reloaded {url}")
        }
        _ => {
            page.call(
                "Page.navigateToHistoryEntry",
                json!({ "entryId": entries[at]["id"] }),
            )
            .await?;
            let way = if step < 0 { "back" } else { "forward" };
            format!("went {way} to {url}")
        }
    };
    arrival(events, page.session(), page.id()).await;
    let outcome = page
        .finish(&mark, message, None, Some(SettleKind::Navigation))
        .await?;
    Ok(Body::text(outcome.render_capped(set.store())))
}

/// Cuts `text` to `most` characters, marking the cut.
fn cut(text: &str, most: usize) -> String {
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}\n[cut]", &text[..end]),
        None => text.to_string(),
    }
}

/// `cdp`: one DevTools command from the allowlist, with its result cut to a
/// size.
///
/// # Errors
/// Fails when the policy refuses the command, `params` is not an object, the
/// command fails or takes over [`COMMAND_SECONDS`].
async fn cdp(set: &ToolSet, args: &Value) -> Result<Body> {
    let method = args.get("method").and_then(Value::as_str).unwrap_or("");
    cdp_policy::check_method(method).map_err(Error::InvalidArgument)?;
    let mut params = match args.get("params") {
        None | Some(Value::Null) => json!({}),
        Some(given) if given.is_object() => given.clone(),
        Some(_) => return Err(Error::InvalidArgument("give params as an object".into())),
    };
    let shot = method == "Page.captureScreenshot";
    if shot {
        params["format"] = json!("png");
    }
    let page = page_of(set, args).await?;
    let sent = tokio::time::timeout(
        Duration::from_secs(COMMAND_SECONDS),
        page.call(method, params),
    )
    .await;
    let result = match sent {
        Err(_) => {
            return Err(Error::Timeout(format!(
                "{method} took over {COMMAND_SECONDS} seconds"
            )));
        }
        Ok(Err(error)) => return Err(Error::Page(format!("{method} failed: {error}"))),
        Ok(Ok(result)) => result,
    };
    if shot && let Some(data) = result.get("data").and_then(Value::as_str) {
        return Ok(Body {
            text: "Screenshot taken.".into(),
            image: Some(keys::base64_decode(data)?),
        });
    }
    Ok(Body::text(cut(&result.to_string(), MOST_RESULT)))
}

/// `handle_dialog`: answers the dialog that stops the page. On a hosted
/// browser the host answers it; otherwise the page's own protocol command is
/// tried, which fails when no dialog is open because they are answered by
/// themselves.
///
/// # Errors
/// Fails when `accept` is missing or the host cannot answer.
async fn handle_dialog(set: &ToolSet, args: &Value) -> Result<Body> {
    let Some(accept) = args.get("accept").and_then(Value::as_bool) else {
        return Err(Error::InvalidArgument(
            "say whether to accept the dialog: give accept as true or false".into(),
        ));
    };
    let text = args
        .get("prompt_text")
        .and_then(Value::as_str)
        .map(str::to_string);
    let page = page_of(set, args).await?;
    if let Some(host) = set.browser().host().cloned() {
        let id = page.id().to_string();
        let answered =
            tokio::task::spawn_blocking(move || host.answer_dialog(&id, accept, text.as_deref()))
                .await
                .map_err(|error| Error::Page(error.to_string()))?;
        return answered.map(Body::text).map_err(Error::Page);
    }
    let sent = answer_open_dialog(page.cdp(), page.session(), accept, text.as_deref()).await;
    match sent {
        Ok(()) => Ok(Body::text(format!(
            "{} the dialog.",
            if accept { "Accepted" } else { "Dismissed" }
        ))),
        Err(_) => Ok(Body::text(
            "No dialog is open: dialogs are answered automatically (the answer lists the ones that opened).",
        )),
    }
}

/// Answers the dialog the page `session` has open.
///
/// # Errors
/// Fails when the page has no dialog open.
async fn answer_open_dialog(
    cdp: &Cdp,
    session: &str,
    accept: bool,
    text: Option<&str>,
) -> Result<()> {
    let mut params = json!({ "accept": accept });
    if let Some(text) = text {
        params["promptText"] = json!(text);
    }
    cdp.send(Some(session), "Page.handleJavaScriptDialog", params)
        .await
        .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Back and forward stop at the ends of the history; reload stays.
    #[test]
    fn history_ends_are_refused() {
        assert_eq!(destination(1, 0, -1), Err("There is no earlier page."));
        assert_eq!(destination(1, 0, 1), Err("There is no later page."));
        assert_eq!(destination(3, 1, -1), Ok(0));
        assert_eq!(destination(3, 1, 1), Ok(2));
        assert_eq!(destination(3, 1, 0), Ok(1));
        assert_eq!(
            destination(0, 0, 0),
            Err("There is no such page in the history.")
        );
    }

    /// A result is cut at a character, not in the middle of one.
    #[test]
    fn results_are_cut_on_characters() {
        assert_eq!(cut("abc", 5), "abc");
        assert_eq!(cut("äöü", 2), "äö\n[cut]");
    }

    /// Every definition is an object schema and the page tools take a tab.
    #[test]
    fn definitions_are_objects() {
        let names: Vec<String> = definitions().into_iter().map(|d| d.name).collect();
        assert_eq!(
            names,
            [
                "back",
                "forward",
                "reload",
                "cdp",
                "highlight",
                "bounding_box",
                "fill_form",
                "handle_dialog"
            ]
        );
        for def in definitions() {
            assert_eq!(def.input_schema["type"], "object");
            assert!(def.input_schema["properties"]["tab"].is_object());
        }
    }
}
