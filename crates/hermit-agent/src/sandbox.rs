//! The `run` sandbox: an async JavaScript script executed in QuickJS with
//! `page` and `browser` handles whose methods map to the page actions.
//!
//! The budget is a quiet-time limit: the script is stopped once it has gone
//! that long without starting or finishing a browser call (an interrupt
//! handler stops busy loops, a watcher stops never-resolving awaits), and
//! never runs longer than [`MAX_TOTAL`]. The JS heap is
//! limited to [`MEMORY_LIMIT`] bytes. Scripts get back small summaries of
//! each action, not diffs; [`run`] attaches a single final diff of the active
//! page versus before the script.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rquickjs::prelude::Async;
use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, Ctx, Function, Promise};
use serde_json::{Value, json};

use crate::actions::{ScrollOptions, WaitOptions};
use crate::browser::Browser;
use crate::cdp::lock;
use crate::content::{GrepOver, ReadFormat};
use crate::diff::DiffMode;
use crate::error::{Error, Result};
use crate::output::OutputStore;
use crate::page::{Dialog, Mark, Outcome};
use crate::snapshot::SnapshotOptions;

/// Heap limit of the sandbox runtime in bytes (64 MiB).
pub const MEMORY_LIMIT: usize = 64 * 1024 * 1024;

/// Default budget of a script: how long it may go without starting or
/// finishing a browser call.
pub const DEFAULT_BUDGET: Duration = Duration::from_secs(30);

/// Longest a script may run in total, however busy its browser calls keep it.
pub const MAX_TOTAL: Duration = Duration::from_secs(600);

/// JavaScript stack limit of the sandbox in bytes.
const STACK_LIMIT: usize = 512 * 1024;

/// Longest single `sleep` in milliseconds; longer requests are cut to it.
const MAX_SLEEP_MS: f64 = 10_000.0;

/// Script defining `page`, `browser`, `log`, `sleep` and `setTimeout` on top of the native bridge.
const PRELUDE: &str = r#"
(() => {
  const call = globalThis.__call;
  const emit = globalThis.__log;
  delete globalThis.__call;
  delete globalThis.__log;
  const nap = globalThis.__sleep;
  delete globalThis.__sleep;
  const sleep = (ms) => nap(Math.max(0, Number(ms) || 0));
  const timers = new Set();
  let nextTimer = 0;
  globalThis.sleep = sleep;
  globalThis.setTimeout = (fn, ms, ...args) => {
    const id = ++nextTimer;
    timers.add(id);
    sleep(ms).then(() => { if (timers.delete(id)) fn(...args); });
    return id;
  };
  globalThis.clearTimeout = (id) => { timers.delete(id); };
  const invoke = async (name, args) => {
    const r = JSON.parse(await call(name, JSON.stringify(args === undefined ? null : args, (k, v) => v instanceof RegExp ? { $regexp: String(v) } : v)));
    if (r.error !== undefined) throw new Error(r.error);
    return r.ok;
  };
  const rx = (p) => p instanceof RegExp ? `(?${p.flags.includes('s') ? 's' : ''}${p.flags.includes('m') ? 'm' : ''}${p.flags.includes('i') ? 'i' : '-i'})${p.source}` : p;
  const opts = (v, key) => (v !== null && typeof v === 'object' && !Array.isArray(v) && !(v instanceof RegExp)) ? v : (v === undefined ? {} : { [key]: v });
  const handle = (tab) => {
    const h = {
      navigate: (url) => invoke('navigate', { tab, url }),
      click: (ref) => invoke('click', (ref !== null && typeof ref === 'object') ? Object.assign({ tab }, ref) : { tab, ref }),
      hover: (ref) => invoke('hover', { tab, ref }),
      type: (ref, text) => invoke('type', { tab, ref, text }),
      fill: (ref, text) => invoke('fill', { tab, ref, text }),
      select: (ref, value) => invoke('select_option', { tab, ref, value }),
      press: (key, o) => invoke('press', Object.assign({ tab, key }, Array.isArray(o) ? { modifiers: o } : (o || {}))),
      scroll: (o) => invoke('scroll', Object.assign({ tab }, opts(o, 'direction'))),
      waitFor: (o) => invoke('wait_for', Object.assign({ tab }, opts(o, 'text'))),
      snapshot: (o) => invoke('snapshot', Object.assign({ tab }, o || {})),
      find: (o) => invoke('find', Object.assign({ tab }, o || {})),
      url: () => invoke('url', { tab }),
      text: () => invoke('text', { tab }),
      evaluate: (js) => invoke('evaluate', { tab, js }),
      check: (ref, checked) => invoke('check', { tab, ref, checked: checked === undefined ? true : checked }),
      drag: (from, to) => invoke('drag', { tab, from, to }),
      upload: (ref, paths) => invoke('upload', { tab, ref, paths: Array.isArray(paths) ? paths : [paths] }),
      pdf: (path) => invoke('pdf', { tab, path }),
      grep: (pattern, o) => invoke('grep', Object.assign({ tab, pattern: rx(pattern) }, typeof o === 'string' ? { over: o } : (o || {}))),
      read: (o) => invoke('read', Object.assign({ tab }, typeof o === 'string' ? { format: o } : (o || {}))),
      downloads: () => invoke('downloads', { tab }),
    };
    h.wait_for = h.waitFor;
    h.wait = sleep;
    return h;
  };
  globalThis.page = handle(null);
  globalThis.browser = {
    tabs: (all) => invoke('tabs', { all: all === true }),
    adopt: (id) => invoke('adopt', { id }),
    open: (url) => invoke('open', { url }),
    close: (id) => invoke('close', { id }),
    select: (id) => invoke('select', { id }),
    page: (id) => handle(id),
  };
  const fmt = (a) => a.map((x) => typeof x === 'string' ? x : JSON.stringify(x)).join(' ');
  globalThis.log = (...a) => emit(fmt(a));
  globalThis.console = { log: globalThis.log, info: globalThis.log, warn: globalThis.log, error: globalThis.log };
})();
"#;

/// Limits of one script run.
#[derive(Clone, Debug)]
pub struct RunOptions {
    /// How long the script may go without starting or finishing a browser
    /// call before it is stopped.
    pub budget: Duration,
    /// JS heap limit in bytes.
    pub memory_limit: usize,
    /// How much of the final page change the response carries.
    pub diff: DiffMode,
}

impl Default for RunOptions {
    /// 30 s budget, a 64 MiB heap and the full final diff.
    fn default() -> Self {
        Self {
            budget: DEFAULT_BUDGET,
            memory_limit: MEMORY_LIMIT,
            diff: DiffMode::Full,
        }
    }
}

/// What a script run produced.
#[derive(Clone, Debug)]
pub struct RunOutcome {
    /// The script's return value as JSON, `None` when it failed.
    pub value: Option<Value>,
    /// Lines passed to `log(...)`.
    pub logs: Vec<String>,
    /// Failure description (exception, budget or memory exceeded).
    pub error: Option<String>,
    /// Final diff of the active page versus before the script.
    pub outcome: Option<Outcome>,
    /// Milliseconds the script took.
    pub elapsed_ms: u64,
}

impl RunOutcome {
    /// Renders result, logs, error and final diff as response text.
    pub fn render(&self) -> String {
        self.render_with(|o| o.diff.render())
    }

    /// Like [`RunOutcome::render`] with the final diff cut to the inline
    /// caps; what does not fit is stored in `store`.
    pub fn render_capped(&self, store: &OutputStore) -> String {
        self.render_with(|o| o.diff.render_capped(store))
    }

    /// Renders the result with `diff` turning the final outcome into text.
    fn render_with(&self, diff: impl Fn(&Outcome) -> String) -> String {
        let mut out = Vec::new();
        match (&self.error, &self.value) {
            (Some(e), _) => out.push(format!("error: {e}")),
            (None, Some(v)) => out.push(format!("result: {v}")),
            (None, None) => out.push("result: null".to_string()),
        }
        if !self.logs.is_empty() {
            out.push("logs:".to_string());
            out.extend(self.logs.iter().map(|l| format!("  {l}")));
        }
        if let Some(o) = &self.outcome {
            if o.url_changed {
                out.push(format!("url: {}", o.url));
            }
            out.extend(o.dialogs.iter().map(Dialog::line));
            let text = diff(o);
            if !text.is_empty() {
                out.push(text);
            }
        }
        out.join("\n")
    }
}

/// Names the JavaScript type of a bridged argument for error messages.
fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(o) if o.contains_key("$regexp") => "RegExp",
        Value::Object(_) => "object",
    }
}

/// Reads a required string argument.
///
/// # Errors
/// `InvalidArgument` when the argument is absent (`missing string argument
/// "key"`) or not a string (`argument "key" must be a string, got <type>`).
fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    match args.get(key) {
        None | Some(Value::Null) => Err(Error::InvalidArgument(format!(
            "missing string argument {key:?}"
        ))),
        Some(Value::String(s)) => Ok(s),
        Some(other) => Err(Error::InvalidArgument(format!(
            "argument {key:?} must be a string, got {}",
            type_name(other)
        ))),
    }
}

/// Reads an optional string argument (`null` counts as absent).
fn opt_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

/// Reads an optional string argument, rejecting a present value of another type.
///
/// # Errors
/// `InvalidArgument` (`argument "key" must be a string, got <type>`) when the
/// value is neither absent, `null` nor a string.
fn checked_str<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(other) => Err(Error::InvalidArgument(format!(
            "argument {key:?} must be a string, got {}",
            type_name(other)
        ))),
    }
}

/// The id of a tab already showing `url`, ignoring a trailing slash and a
/// fragment; `None` for an empty or `about:` address or when no tab shows it.
///
/// # Errors
/// Fails when the tab list cannot be read.
async fn open_tab_at(browser: &Browser, url: &str) -> Result<Option<String>> {
    let key = |u: &str| {
        let u = u.split('#').next().unwrap_or(u);
        u.trim_end_matches('/').to_string()
    };
    let wanted = key(url);
    if wanted.is_empty() || wanted.starts_with("about:") {
        return Ok(None);
    }
    Ok(browser
        .tabs()
        .await?
        .into_iter()
        .find(|tab| key(&tab.url) == wanted)
        .map(|tab| tab.id))
}

/// Condenses an action outcome into the small value scripts receive.
fn summary(o: &Outcome) -> Value {
    json!({"message": o.message})
}

/// Executes one bridge call from the script.
///
/// # Errors
/// Propagates action errors, which reach the script as exceptions.
async fn dispatch(browser: &Browser, name: &str, args: &Value) -> Result<Value> {
    let tab = opt_str(args, "tab");
    match name {
        "tabs" => {
            let tabs = if args["all"].as_bool().unwrap_or(false) {
                browser.all_tabs().await?
            } else {
                browser.tabs().await?
            };
            Ok(serde_json::to_value(tabs)?)
        }
        "adopt" => {
            let page = browser.adopt(arg_str(args, "id")?).await?;
            Ok(json!({"id": page.id()}))
        }
        "open" => {
            let url = opt_str(args, "url").unwrap_or("");
            if let Some(tab) = open_tab_at(browser, url).await? {
                browser.select(&tab).await?;
                return Ok(json!({"id": tab, "reused": true}));
            }
            let page = browser.open_quick(url).await?;
            Ok(json!({"id": page.id()}))
        }
        "close" => {
            browser.close(arg_str(args, "id")?).await?;
            Ok(Value::Null)
        }
        "select" => {
            browser.select(arg_str(args, "id")?).await?;
            Ok(Value::Null)
        }
        _ => {
            let page = browser.page(tab).await?;
            let quick = page.quick();
            let page = &page;
            match name {
                "navigate" => Ok(summary(&quick.navigate(arg_str(args, "url")?).await?)),
                "click" => {
                    let coords = (
                        args.get("x").and_then(Value::as_f64),
                        args.get("y").and_then(Value::as_f64),
                    );
                    match coords {
                        (Some(x), Some(y)) => Ok(summary(&quick.click_at(x, y).await?)),
                        _ => Ok(summary(&quick.click(arg_str(args, "ref")?).await?)),
                    }
                }
                "hover" => Ok(summary(&quick.hover(arg_str(args, "ref")?).await?)),
                "type" => Ok(summary(
                    &quick
                        .type_text(opt_str(args, "ref"), arg_str(args, "text")?)
                        .await?,
                )),
                "fill" => Ok(summary(
                    &quick
                        .fill(arg_str(args, "ref")?, arg_str(args, "text")?)
                        .await?,
                )),
                "select_option" => Ok(summary(
                    &quick
                        .select(arg_str(args, "ref")?, arg_str(args, "value")?)
                        .await?,
                )),
                "press" => {
                    let modifiers: Vec<String> = args
                        .get("modifiers")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    Ok(summary(
                        &quick
                            .press(arg_str(args, "key")?, &modifiers, opt_str(args, "ref"))
                            .await?,
                    ))
                }
                "scroll" => Ok(summary(
                    &quick
                        .scroll(&ScrollOptions {
                            reference: opt_str(args, "ref").map(str::to_string),
                            direction: opt_str(args, "direction").map(str::to_string),
                            amount: args.get("amount").and_then(Value::as_f64),
                        })
                        .await?,
                )),
                "wait_for" => Ok(summary(
                    &quick
                        .wait_for(&WaitOptions {
                            text: checked_str(args, "text")?.map(str::to_string),
                            selector: checked_str(args, "selector")?.map(str::to_string),
                            reference: checked_str(args, "ref")?.map(str::to_string),
                            gone: args.get("gone").and_then(Value::as_bool).unwrap_or(false),
                            timeout_ms: args
                                .get("timeout")
                                .or_else(|| args.get("timeout_ms"))
                                .and_then(Value::as_u64),
                        })
                        .await?,
                )),
                "snapshot" => {
                    page.flush_settle().await;
                    let opts = SnapshotOptions {
                        interactive: args
                            .get("interactive")
                            .and_then(Value::as_bool)
                            .unwrap_or(true),
                        max_depth: args
                            .get("maxDepth")
                            .or_else(|| args.get("max_depth"))
                            .and_then(Value::as_u64)
                            .map(|d| d as usize),
                    };
                    Ok(json!(page.snapshot(opts).await?.text()))
                }
                "find" => {
                    page.flush_settle().await;
                    let r = page
                        .find(
                            opt_str(args, "role"),
                            opt_str(args, "name"),
                            args.get("exact").and_then(Value::as_bool).unwrap_or(false),
                            args.get("nth").and_then(Value::as_u64).unwrap_or(0) as usize,
                        )
                        .await?;
                    Ok(json!(r))
                }
                "url" => {
                    page.flush_settle().await;
                    Ok(json!(page.url().await?))
                }
                "text" => {
                    page.flush_settle().await;
                    Ok(json!(page.text().await?))
                }
                "evaluate" => {
                    page.flush_settle().await;
                    page.eval(arg_str(args, "js")?).await
                }
                "check" => Ok(summary(
                    &quick
                        .check(
                            arg_str(args, "ref")?,
                            args.get("checked").and_then(Value::as_bool).unwrap_or(true),
                        )
                        .await?,
                )),
                "drag" => Ok(summary(
                    &quick
                        .drag(arg_str(args, "from")?, arg_str(args, "to")?)
                        .await?,
                )),
                "upload" => {
                    let paths: Vec<String> = args
                        .get("paths")
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    Ok(summary(&quick.upload(arg_str(args, "ref")?, &paths).await?))
                }
                "pdf" => {
                    page.flush_settle().await;
                    let path = opt_str(args, "path").map(std::path::Path::new);
                    Ok(json!(page.pdf(path).await?.display().to_string()))
                }
                "grep" => {
                    page.flush_settle().await;
                    let over = GrepOver::parse(opt_str(args, "over").unwrap_or("snapshot"))?;
                    let limit = args
                        .get("limit")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize);
                    let found = page.grep(arg_str(args, "pattern")?, over, limit).await?;
                    Ok(json!(found.lines))
                }
                "read" => {
                    page.flush_settle().await;
                    let format = ReadFormat::parse(opt_str(args, "format").unwrap_or("text"))?;
                    let max = args
                        .get("max_chars")
                        .or_else(|| args.get("maxChars"))
                        .and_then(Value::as_u64)
                        .map(|n| n as usize);
                    Ok(json!(
                        page.read_content(format, opt_str(args, "selector"), max)
                            .await?
                    ))
                }
                "downloads" => Ok(json!(
                    page.downloads()
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect::<Vec<_>>()
                )),
                other => Err(Error::InvalidArgument(format!("unknown call {other}"))),
            }
        }
    }
}

/// Runs the bridge call `name` with JSON `args` and returns a JSON envelope:
/// `{"ok": value}` or `{"error": message}`.
async fn bridge(browser: &Browser, name: &str, args: &str) -> String {
    let parsed: Value = serde_json::from_str(args).unwrap_or(Value::Null);
    match dispatch(browser, name, &parsed).await {
        Ok(v) => json!({"ok": v}).to_string(),
        Err(e) => json!({"error": e.to_string()}).to_string(),
    }
}

/// When the script began, when it last started or finished a browser call
/// and how many calls are under way. It is out of time once it has been
/// quiet, with no call under way, for its budget, or has run for
/// [`MAX_TOTAL`].
#[derive(Clone)]
struct Clock {
    /// When the script began.
    start: Instant,
    /// Last start or end of a browser call, and the calls under way.
    state: Arc<Mutex<(Instant, usize)>>,
    /// Allowed quiet time.
    budget: Duration,
}

impl Clock {
    /// A clock starting now with `budget` of allowed quiet time.
    fn new(budget: Duration) -> Clock {
        let now = Instant::now();
        Clock {
            start: now,
            state: Arc::new(Mutex::new((now, 0))),
            budget,
        }
    }

    /// Records a browser call starting now.
    fn begin(&self) {
        let mut state = lock(&self.state);
        *state = (Instant::now(), state.1 + 1);
    }

    /// Records a browser call finishing now.
    fn end(&self) {
        let mut state = lock(&self.state);
        *state = (Instant::now(), state.1.saturating_sub(1));
    }

    /// When the script runs out of time if nothing changes.
    fn deadline(&self) -> Instant {
        let (last, busy) = *lock(&self.state);
        let cap = self.start + MAX_TOTAL;
        if busy > 0 {
            cap
        } else {
            (last + self.budget).min(cap)
        }
    }

    /// Whether the script is out of time.
    fn expired(&self) -> bool {
        Instant::now() >= self.deadline()
    }

    /// Resolves once the script is out of time, looking at least once a
    /// second.
    async fn expiry(&self) {
        while !self.expired() {
            let left = self.deadline().saturating_duration_since(Instant::now());
            tokio::time::sleep(left.min(Duration::from_secs(1)) + Duration::from_millis(50)).await;
        }
    }
}

/// Evaluates the script inside a fresh runtime and returns its JSON result
/// text, or an error description; an empty description means the script ran
/// out of time while awaiting.
async fn execute(
    browser: Browser,
    script: String,
    opts: RunOptions,
    logs: Arc<Mutex<Vec<String>>>,
    clock: Clock,
) -> std::result::Result<String, String> {
    let rt = AsyncRuntime::new().map_err(|e| e.to_string())?;
    rt.set_memory_limit(opts.memory_limit).await;
    rt.set_max_stack_size(STACK_LIMIT).await;
    let interrupt_clock = clock.clone();
    rt.set_interrupt_handler(Some(Box::new(move || interrupt_clock.expired())))
        .await;
    let ctx = AsyncContext::full(&rt).await.map_err(|e| e.to_string())?;
    let call_clock = clock.clone();
    let run = ctx.async_with(async move |ctx: Ctx<'_>| {
        let call_browser = browser.clone();
        let call = Function::new(
            ctx.clone(),
            Async(move |name: String, args: String| {
                let b = call_browser.clone();
                let c = call_clock.clone();
                async move {
                    c.begin();
                    let answer = bridge(&b, &name, &args).await;
                    c.end();
                    answer
                }
            }),
        )
        .catch(&ctx)
        .map_err(|e| e.to_string())?;
        let sink = logs.clone();
        let log = Function::new(ctx.clone(), move |line: String| {
            lock(&sink).push(line);
        })
        .catch(&ctx)
        .map_err(|e| e.to_string())?;
        let nap = Function::new(
            ctx.clone(),
            Async(move |ms: f64| async move {
                tokio::time::sleep(Duration::from_millis(ms.clamp(0.0, MAX_SLEEP_MS) as u64)).await;
            }),
        )
        .catch(&ctx)
        .map_err(|e| e.to_string())?;
        let globals = ctx.globals();
        globals
            .set("__call", call)
            .and_then(|_| globals.set("__sleep", nap))
            .and_then(|_| globals.set("__log", log))
            .catch(&ctx)
            .map_err(|e| e.to_string())?;
        ctx.eval::<(), _>(PRELUDE)
            .catch(&ctx)
            .map_err(|e| e.to_string())?;
        let source = format!(
            "(async () => {{\n{script}\n}})().then(v => JSON.stringify(v === undefined ? null : v))"
        );
        let promise: Promise = ctx
            .eval(source.as_str())
            .catch(&ctx)
            .map_err(|e| e.to_string())?;
        promise
            .into_future::<String>()
            .await
            .catch(&ctx)
            .map_err(|e| e.to_string())
    });
    tokio::select! {
        result = run => result.map_err(|e| format!("{e:?}")).and_then(|r| r),
        () = clock.expiry() => Err(String::new()),
    }
}

/// Runs a JavaScript script against the browser.
///
/// The script is the body of an `async` function: it may `await` and
/// `return` a JSON-serialisable value. In scope: `page` (active tab),
/// `browser`, `log(...)`, `sleep(ms)`, `setTimeout`. See `docs/agent.md` for the API.
///
/// Budget, memory and script errors are reported in
/// [`RunOutcome::error`], not as `Err`; the final diff is still attached.
///
/// # Errors
/// Fails only when no tab is available or the sandbox thread panics.
pub async fn run(browser: &Browser, script: &str, opts: RunOptions) -> Result<RunOutcome> {
    let page = browser.active().await?;
    let mark = page.mark();
    let start_tab = page.id().to_string();
    let logs = Arc::new(Mutex::new(Vec::new()));
    let clock = Clock::new(opts.budget);
    let handle = tokio::runtime::Handle::current();
    let (b, s, o, l, c) = (
        browser.clone(),
        script.to_string(),
        opts.clone(),
        logs.clone(),
        clock.clone(),
    );
    let joined = tokio::task::spawn_blocking(move || handle.block_on(execute(b, s, o, l, c))).await;
    let raw = joined.map_err(|e| Error::Script(format!("sandbox thread failed: {e}")))?;
    let elapsed = clock.start.elapsed();
    let (value, error) = match raw {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(v) => (Some(v), None),
            Err(e) => (None, Some(format!("result is not JSON: {e}"))),
        },
        Err(e) if clock.expired() => (None, Some(out_of_time(&opts, elapsed, &e))),
        Err(e) => (None, Some(e)),
    };
    let outcome = final_outcome(browser, &mark, &start_tab, opts.diff).await;
    let logs = lock(&logs).clone();
    Ok(RunOutcome {
        value,
        logs,
        error,
        outcome,
        elapsed_ms: elapsed.as_millis() as u64,
    })
}

/// The error of a script stopped for time: quiet for its budget, or at
/// [`MAX_TOTAL`], with the script's own error `e` when there was one.
fn out_of_time(opts: &RunOptions, elapsed: Duration, e: &str) -> String {
    let why = if elapsed >= MAX_TOTAL {
        format!("it ran for the maximum of {} ms", MAX_TOTAL.as_millis())
    } else {
        format!(
            "it went {} ms without starting or finishing a browser call",
            opts.budget.as_millis()
        )
    };
    let detail = if e.is_empty() {
        String::new()
    } else {
        format!(" ({e})")
    };
    format!("script exceeded the wall-clock budget: {why}{detail}")
}

/// Settles and diffs the active page against the pre-script mark; when the
/// active tab changed, returns a full snapshot of the new tab.
async fn final_outcome(
    browser: &Browser,
    mark: &Mark,
    start_tab: &str,
    mode: DiffMode,
) -> Option<Outcome> {
    let page = browser.active().await.ok()?.with_diff(mode);
    let base = if page.id() == start_tab {
        mark.clone()
    } else {
        Mark::empty()
    };
    page.flush_settle().await;
    page.finish(&base, "script finished".into(), None, None)
        .await
        .ok()
}
