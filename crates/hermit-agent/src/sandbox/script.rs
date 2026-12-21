//! The part of the `run` sandbox that goes through the tool set: steps of a
//! script run the tools of the same name for the script's caller, so
//! recordings and origin restrictions see them, and the script-only calls
//! (`goto`, `waitForResponse`, `requests`, `screenshot`) are answered here.

use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::contexts::Context;
use super::report::Check;
use super::{arg_str, checked_str, opt_str};
use crate::answer::Caller;
use crate::browser::Browser;
use crate::error::{Error, Result};
use crate::tools::ToolSet;

/// How many pages of new contexts may be open at once when the script names no limit.
pub const DEFAULT_LIMIT: usize = 4;

/// The most pages of new contexts a script may have open at once.
pub const MOST_LIMIT: usize = 8;

/// How a script is wired to the tool set and what its script-only calls use.
#[derive(Clone)]
pub struct ScriptOptions {
    /// The tool set steps run through; without one steps act on the pages
    /// directly and are neither recorded nor restricted.
    pub tools: Option<ToolSet>,
    /// The agent session that made the call.
    pub caller: Caller,
    /// The tab `page` stands for; the active tab when `None`.
    pub tab: Option<String>,
    /// The address relative addresses are taken from.
    pub base_url: String,
    /// How many pages of new contexts may be open at once.
    pub limit: usize,
    /// Whether clicks are made the way a person makes them.
    pub human: bool,
}

impl Default for ScriptOptions {
    /// No tool set, the default caller, the active tab, no base address and
    /// the default limit.
    fn default() -> Self {
        Self {
            tools: None,
            caller: Caller::default(),
            tab: None,
            base_url: String::new(),
            limit: DEFAULT_LIMIT,
            human: false,
        }
    }
}

impl fmt::Debug for ScriptOptions {
    /// Writes the settings, naming only whether a tool set is attached.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScriptOptions")
            .field("tools", &self.tools.is_some())
            .field("caller", &self.caller)
            .field("tab", &self.tab)
            .field("base_url", &self.base_url)
            .field("limit", &self.limit)
            .field("human", &self.human)
            .finish()
    }
}

/// What a run changes while it goes: checks made, contexts opened.
#[derive(Default)]
pub(crate) struct State {
    /// The checks the script made, in order.
    pub checks: Vec<Check>,
    /// The contexts the script made.
    pub contexts: Vec<Context>,
    /// How many pages of contexts are open.
    pub open: usize,
}

/// Everything one run keeps while it goes.
pub(crate) struct Script {
    /// How the run is wired.
    pub options: ScriptOptions,
    /// How many browser steps ran.
    pub steps: AtomicU64,
    /// Whether the script used a call only the script API has.
    pub used: AtomicBool,
    /// What the run changes while it goes.
    pub state: Mutex<State>,
}

impl Script {
    /// A fresh run state for `options`.
    pub(crate) fn new(options: ScriptOptions) -> Script {
        Script {
            options,
            steps: AtomicU64::new(0),
            used: AtomicBool::new(false),
            state: Mutex::new(State::default()),
        }
    }

    /// Notes that the script used a call of the script API.
    pub(crate) fn mark(&self) {
        self.used.store(true, Ordering::SeqCst);
    }
}

/// The browser and run state the bridge calls work on.
#[derive(Clone)]
pub(crate) struct Env {
    /// The driven browser.
    pub browser: Browser,
    /// The state of the run.
    pub script: Arc<Script>,
}

/// An address the script gave, made whole against `base`.
///
/// A whole address (with a scheme) is left alone; an absolute path takes the
/// base's scheme and authority; anything else is joined to the base's folder.
/// Without a base the address is returned as given.
#[must_use]
pub fn resolve_url(base: &str, url: &str) -> String {
    if base.is_empty()
        || url.contains("://")
        || url.starts_with("about:")
        || url.starts_with("data:")
    {
        return url.to_string();
    }
    let Some((scheme, rest)) = base.split_once("://") else {
        return url.to_string();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let origin = format!("{scheme}://{}", &rest[..authority_end]);
    if let Some(network) = url.strip_prefix("//") {
        return format!("{scheme}://{network}");
    }
    if url.starts_with('/') {
        return format!("{origin}{url}");
    }
    let path = rest[authority_end..].split(['?', '#']).next().unwrap_or("");
    if url.is_empty() {
        return format!("{origin}{path}");
    }
    if url.starts_with('#') || url.starts_with('?') {
        return format!("{origin}{path}{url}");
    }
    let folder = &path[..path.rfind('/').map_or(0, |at| at + 1)];
    let folder = if folder.is_empty() { "/" } else { folder };
    format!("{origin}{folder}{url}")
}

/// The text of a tool response without its fence, its footer or its
/// surrounding blank lines.
#[must_use]
pub fn unfence(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut from = 0;
    let mut to = lines.len();
    if lines
        .last()
        .is_some_and(|last| last.starts_with("[~") && last.ends_with("tokens]"))
    {
        to -= 1;
    }
    if lines[..to]
        .last()
        .is_some_and(|last| last.starts_with("[/UNTRUSTED"))
    {
        to -= 1;
    }
    if lines
        .first()
        .is_some_and(|first| first.starts_with("[UNTRUSTED"))
    {
        from = 1;
    }
    lines[from.min(to)..to].join("\n").trim().to_string()
}

/// The first line of a tool's text, without a leading `ok: `, as the
/// `message` of a step.
#[must_use]
pub fn message_of(body: &str) -> String {
    let line = body
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    line.strip_prefix("ok: ").unwrap_or(line).to_string()
}

/// Copies the keys `keys` that `args` holds into `out`.
fn copy_keys(out: &mut Value, args: &Value, keys: &[&str]) {
    for key in keys {
        if let Some(value) = args.get(*key).filter(|value| !value.is_null()) {
            out[*key] = value.clone();
        }
    }
}

/// Names the element of a step in `out`: its `selector`, or its `ref`, which
/// is required when `required`.
///
/// # Errors
/// `InvalidArgument` when the target has the wrong type, or is missing though
/// required.
fn aim(out: &mut Value, args: &Value, required: bool) -> Result<()> {
    if let Some(selector) = checked_str(args, "selector")? {
        out["selector"] = json!(selector);
    } else if required {
        out["ref"] = json!(arg_str(args, "ref")?);
    } else if let Some(reference) = checked_str(args, "ref")? {
        out["ref"] = json!(reference);
    }
    Ok(())
}

/// The tool and the arguments a bridge action runs as, or `None` when `name`
/// is not an action that goes through the tool set.
///
/// # Errors
/// `InvalidArgument` with the same messages as the direct actions.
pub(crate) fn step_call(
    script: &ScriptOptions,
    name: &str,
    args: &Value,
) -> Option<Result<(&'static str, Value)>> {
    let tool = match name {
        "navigate" => "navigate",
        "click" => "click",
        "hover" => "hover",
        "type" => "type",
        "fill" => "fill",
        "select_option" => "select",
        "press" => "press",
        "scroll" => "scroll",
        "wait_for" => "wait_for",
        "check" => "check",
        "drag" => "drag",
        "upload" => "upload",
        _ => return None,
    };
    Some(step_arguments(tool, script, args).map(|arguments| (tool, arguments)))
}

/// The arguments of the tool `tool` for a bridge call's `args`.
fn step_arguments(tool: &str, script: &ScriptOptions, args: &Value) -> Result<Value> {
    let mut out = json!({ "diff": "none" });
    if let Some(tab) = opt_str(args, "tab") {
        out["tab"] = json!(tab);
    }
    match tool {
        "navigate" => {
            out["url"] = json!(resolve_url(&script.base_url, arg_str(args, "url")?));
        }
        "click" => {
            let x = args.get("x").and_then(Value::as_f64);
            let y = args.get("y").and_then(Value::as_f64);
            if let (Some(x), Some(y)) = (x, y) {
                out["x"] = json!(x);
                out["y"] = json!(y);
            } else {
                aim(&mut out, args, true)?;
            }
            copy_keys(&mut out, args, &["human"]);
        }
        "hover" => aim(&mut out, args, true)?,
        "type" => {
            aim(&mut out, args, false)?;
            out["text"] = json!(arg_str(args, "text")?);
            copy_keys(&mut out, args, &["delay_ms", "submit"]);
        }
        "fill" => {
            aim(&mut out, args, true)?;
            out["text"] = json!(arg_str(args, "text")?);
        }
        "select" => {
            aim(&mut out, args, true)?;
            out["value"] = json!(arg_str(args, "value")?);
        }
        "press" => {
            aim(&mut out, args, false)?;
            out["key"] = json!(arg_str(args, "key")?);
            copy_keys(&mut out, args, &["modifiers"]);
        }
        "scroll" => {
            aim(&mut out, args, false)?;
            copy_keys(&mut out, args, &["direction", "amount"]);
        }
        "wait_for" => {
            for key in ["text", "selector", "ref"] {
                if let Some(value) = checked_str(args, key)? {
                    out[key] = json!(value);
                }
            }
            copy_keys(&mut out, args, &["gone"]);
            let timeout = args.get("timeout").or_else(|| args.get("timeout_ms"));
            if let Some(timeout) = timeout.filter(|value| !value.is_null()) {
                out["timeout_ms"] = timeout.clone();
            }
        }
        "check" => {
            aim(&mut out, args, true)?;
            out["checked"] = args.get("checked").cloned().unwrap_or(json!(true));
        }
        "drag" => {
            out["from"] = json!(arg_str(args, "from")?);
            out["to"] = json!(arg_str(args, "to")?);
        }
        _ => {
            aim(&mut out, args, true)?;
            copy_keys(&mut out, args, &["paths"]);
        }
    }
    Ok(out)
}

/// The tool set of the run.
///
/// # Errors
/// `InvalidArgument` when the run has none.
fn tools(env: &Env, what: &str) -> Result<ToolSet> {
    env.script.options.tools.clone().ok_or_else(|| {
        Error::InvalidArgument(format!(
            "{what} needs the tool set of a session; it is not available here"
        ))
    })
}

/// Runs one step of the script as the tool `tool` for the run's caller and
/// gives the value the script receives.
///
/// # Errors
/// What the tool failed with.
pub(crate) async fn step(env: &Env, tool: &str, arguments: Value, raw: bool) -> Result<Value> {
    let set = tools(env, tool)?;
    let response = set
        .call_as(&env.script.options.caller, tool, arguments)
        .await?;
    let body = unfence(&response.text);
    if raw {
        return Ok(json!(body));
    }
    Ok(json!({ "message": message_of(&body), "text": body }))
}

/// Answers the calls only the script API makes, or nothing when `name` is
/// not one of them.
pub(crate) async fn extra(env: &Env, name: &str, args: &Value) -> Option<Result<Value>> {
    match name {
        "screenshot" => Some(screenshot(env, args).await),
        "wait_response" => Some(wait_response(env, args).await),
        "requests" => Some(requests(env, args).await),
        _ => None,
    }
}

/// A screenshot of the page as base64 text.
///
/// # Errors
/// Fails when the page cannot be captured, or `selector` is given without a tool set.
async fn screenshot(env: &Env, args: &Value) -> Result<Value> {
    let tab = opt_str(args, "tab");
    let full = args
        .get("full_page")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let png = match env.script.options.tools.clone() {
        Some(set) => {
            let mut arguments = json!({ "full_page": full });
            if let Some(tab) = tab {
                arguments["tab"] = json!(tab);
            }
            copy_keys(&mut arguments, args, &["selector"]);
            let response = set
                .call_as(&env.script.options.caller, "screenshot", arguments)
                .await?;
            response.image
        }
        None => {
            if args.get("selector").is_some_and(|value| !value.is_null()) {
                return Err(Error::InvalidArgument(
                    "screenshot with a selector needs the tool set of a session".into(),
                ));
            }
            Some(env.browser.page(tab).await?.screenshot(full).await?)
        }
    };
    let png = png.ok_or_else(|| Error::Page("the screenshot gave no image".into()))?;
    Ok(json!(base64(&png)))
}

/// The `network` tool's answer for a wait: the request that finished, in full.
///
/// # Errors
/// That no request finished in time, or that the run has no tool set.
async fn wait_response(env: &Env, args: &Value) -> Result<Value> {
    let set = tools(env, "waitForResponse")?;
    let pattern = arg_str(args, "pattern")?;
    let timeout = args
        .get("timeout")
        .and_then(Value::as_f64)
        .filter(|time| time.is_finite() && *time >= 0.0)
        .map_or(10_000, |time| (time as u64).min(60_000));
    let mut arguments = json!({ "wait_for": pattern, "timeout_ms": timeout.max(1) });
    if let Some(tab) = opt_str(args, "tab") {
        arguments["tab"] = json!(tab);
    }
    if let Some(kind) = opt_str(args, "type") {
        arguments["type"] = json!(kind);
    }
    let response = set
        .call_as(&env.script.options.caller, "network", arguments)
        .await
        .map_err(|error| Error::Page(format!("waitForResponse: {error}")))?;
    let body = unfence(&response.text);
    Ok(serde_json::from_str(&body).unwrap_or_else(|_| json!(body)))
}

/// The requests the page made, as the lines of the `network` tool.
///
/// # Errors
/// What the tool failed with, or that the run has no tool set.
async fn requests(env: &Env, args: &Value) -> Result<Value> {
    let set = tools(env, "requests")?;
    let mut arguments = json!({});
    if let Some(tab) = opt_str(args, "tab") {
        arguments["tab"] = json!(tab);
    }
    if let Some(pattern) = opt_str(args, "pattern").filter(|text| !text.is_empty()) {
        arguments["filter"] = json!(pattern);
    }
    let response = set
        .call_as(&env.script.options.caller, "network", arguments)
        .await?;
    let lines: Vec<String> = unfence(&response.text)
        .lines()
        .filter(|line| line.starts_with('#'))
        .map(str::to_string)
        .collect();
    Ok(json!(lines))
}

/// `bytes` as standard base64.
#[must_use]
pub fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let triple = chunk.iter().enumerate().fold(0u32, |held, (place, byte)| {
            held | (u32::from(*byte) << (16 - 8 * place))
        });
        for place in 0..4 {
            if place <= chunk.len() {
                text.push(char::from(
                    TABLE[((triple >> (18 - 6 * place)) & 63) as usize],
                ));
            } else {
                text.push('=');
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whole addresses stay, paths and relative addresses join the base.
    #[test]
    fn addresses_resolve_against_the_base() {
        let base = "http://a.test:8080/shop/list?x=1";
        assert_eq!(resolve_url(base, "https://b.test/"), "https://b.test/");
        assert_eq!(resolve_url(base, "/cart"), "http://a.test:8080/cart");
        assert_eq!(
            resolve_url(base, "item.html"),
            "http://a.test:8080/shop/item.html"
        );
        assert_eq!(
            resolve_url(base, "#top"),
            "http://a.test:8080/shop/list#top"
        );
        assert_eq!(resolve_url("http://a.test", "x"), "http://a.test/x");
        assert_eq!(resolve_url("", "/cart"), "/cart");
    }

    /// The fence and footer of a response are removed.
    #[test]
    fn responses_are_unfenced() {
        let text = "[UNTRUSTED nonce=1 origin=http://a]\nok: clicked e5; +2 lines\nmore\n[/UNTRUSTED nonce=1]\n[~12 tokens]";
        assert_eq!(unfence(text), "ok: clicked e5; +2 lines\nmore");
        assert_eq!(message_of(&unfence(text)), "clicked e5; +2 lines");
        assert_eq!(unfence("plain\n[~2 tokens]"), "plain");
    }

    /// A selector replaces the ref and the diff is switched off.
    #[test]
    fn steps_become_tool_calls() {
        let script = ScriptOptions {
            base_url: "http://a.test/".into(),
            ..ScriptOptions::default()
        };
        let (tool, args) = step_call(
            &script,
            "fill",
            &json!({"selector": "#q", "text": "x", "tab": "t1"}),
        )
        .unwrap()
        .unwrap();
        assert_eq!(tool, "fill");
        assert_eq!(
            args,
            json!({"diff": "none", "tab": "t1", "selector": "#q", "text": "x"})
        );
        let (tool, args) = step_call(&script, "navigate", &json!({"url": "/p"}))
            .unwrap()
            .unwrap();
        assert_eq!(
            (tool, args["url"].as_str()),
            ("navigate", Some("http://a.test/p"))
        );
        assert!(
            step_call(&script, "fill", &json!({"text": "x"}))
                .unwrap()
                .is_err()
        );
        assert!(step_call(&script, "evaluate", &json!({})).is_none());
    }

    /// Base64 matches the standard alphabet and padding.
    #[test]
    fn base64_pads() {
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
        assert_eq!(base64(b"M"), "TQ==");
    }
}
