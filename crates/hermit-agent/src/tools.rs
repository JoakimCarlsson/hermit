//! Transport-neutral tool layer: a [`ToolSet`] exposes the agent's tools as
//! JSON-schema definitions and a single `call(name, args)` entry point that
//! MCP (or any other transport) can wrap.
//!
//! Every response text ends with a footer line `[~N tokens]`, where `N` is
//! the estimate for the whole text including that footer: its UTF-8 byte
//! length divided by 3, rounded up. Texts longer than
//! [`INLINE_LIMIT`](crate::output::INLINE_LIMIT) bytes are stored and replaced
//! by an id and a preview; `read_output` fetches slices.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::actions::{ScrollOptions, WaitOptions};
use crate::browser::Browser;
use crate::content::{GrepOver, ReadFormat};
use crate::diff::DiffMode;
use crate::downloads;
use crate::error::{Error, Result};
use crate::output::{INLINE_LIMIT, OutputStore, READ_INLINE, SNAPSHOT_INLINE};
use crate::page::Page;
use crate::sandbox::{self, RunOptions};
use crate::snapshot::SnapshotOptions;

/// Longest script budget a caller may request, in milliseconds.
const MAX_RUN_MS: u64 = 600_000;

/// Tools whose responses carry a page change and so accept `diff`.
const DIFF_TOOLS: &[&str] = &[
    "navigate", "click", "hover", "type", "fill", "select", "press", "scroll", "wait_for",
    "tab_open", "run", "check", "drag", "upload",
];

/// Definition of one tool for a tool-listing transport.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolDef {
    /// Tool name.
    pub name: String,
    /// Terse description.
    pub description: String,
    /// JSON Schema of the arguments object.
    pub input_schema: Value,
}

/// A tool result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolResponse {
    /// Response text, ending in the `[~N tokens]` footer.
    pub text: String,
    /// Token estimate: `ceil(text.len() / 3)`.
    pub tokens: usize,
    /// PNG bytes, only for `screenshot`.
    pub image: Option<Vec<u8>>,
}

/// Options for connecting a [`ToolSet`].
#[derive(Clone, Debug, Default)]
pub struct ToolOptions {
    /// Directory also receiving stored outputs (for example
    /// `~/.cache/hermit/outputs`); memory only when `None`.
    pub output_dir: Option<PathBuf>,
    /// Directory downloads and PDFs are saved in; `~/.cache/hermit/downloads`
    /// when `None`. Applied by [`ToolSet::connect_with`].
    pub download_dir: Option<PathBuf>,
}

/// The agent's tools bound to one browser.
#[derive(Clone)]
pub struct ToolSet {
    /// The driven browser.
    browser: Browser,
    /// Store for oversized outputs.
    store: Arc<OutputStore>,
}

/// Estimates tokens as UTF-8 bytes divided by 3, rounded up.
pub fn estimate_tokens(text: &str) -> usize {
    text.len().div_ceil(3)
}

/// Appends the `[~N tokens]` footer, choosing `N` so that it equals the
/// estimate of the final text (footer included). Returns text and `N`.
pub fn with_footer(body: &str) -> (String, usize) {
    let mut n = estimate_tokens(body);
    for _ in 0..8 {
        let total = body.len() + format!("\n[~{n} tokens]").len();
        let want = total.div_ceil(3);
        if want == n {
            break;
        }
        n = want;
    }
    (format!("{body}\n[~{n} tokens]"), n)
}

/// Builds a JSON Schema object from `(name, type, description)` properties.
fn schema(props: &[(&str, &str, &str)], required: &[&str]) -> Value {
    let mut p = serde_json::Map::new();
    for (name, ty, desc) in props {
        let mut spec = if *ty == "string[]" {
            json!({"type": "array", "items": {"type": "string"}})
        } else {
            json!({"type": ty})
        };
        spec["description"] = json!(desc);
        p.insert((*name).to_string(), spec);
    }
    json!({"type": "object", "properties": p, "required": required})
}

/// Builds a tool definition.
fn def(name: &str, description: &str, input_schema: Value) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: description.into(),
        input_schema,
    }
}

/// Serde default for options that are on unless switched off.
fn default_true() -> bool {
    true
}

/// Arguments every page tool accepts.
#[derive(Deserialize, Default)]
struct Common {
    /// Tab id, the active tab when absent.
    tab: Option<String>,
    /// How much of the page change the response carries.
    #[serde(default)]
    diff: DiffMode,
}

/// Arguments of `snapshot`.
#[derive(Deserialize)]
struct SnapshotArgs {
    /// Keep controls and headings only (default true).
    #[serde(default = "default_true")]
    interactive: bool,
    /// Depth limit.
    max_depth: Option<usize>,
    /// Tab id.
    tab: Option<String>,
}

/// Arguments of `navigate`.
#[derive(Deserialize)]
struct NavigateArgs {
    /// Target URL.
    url: String,
    /// Tab and diff mode.
    #[serde(flatten)]
    common: Common,
}

/// Arguments of `click` and `hover`.
#[derive(Deserialize)]
struct RefArgs {
    /// Element ref.
    #[serde(rename = "ref")]
    reference: String,
    /// Tab and diff mode.
    #[serde(flatten)]
    common: Common,
}

/// Arguments of `type`.
#[derive(Deserialize)]
struct TypeArgs {
    /// Element ref, the focused element when absent.
    #[serde(rename = "ref")]
    reference: Option<String>,
    /// Text to type.
    text: String,
    /// Tab and diff mode.
    #[serde(flatten)]
    common: Common,
}

/// Arguments of `fill` and `select`.
#[derive(Deserialize)]
struct ValueArgs {
    /// Element ref.
    #[serde(rename = "ref")]
    reference: String,
    /// Text (fill) or option value/label (select).
    #[serde(alias = "text")]
    value: String,
    /// Tab and diff mode.
    #[serde(flatten)]
    common: Common,
}

/// Arguments of `press`.
#[derive(Deserialize)]
struct PressArgs {
    /// Key or chord.
    key: String,
    /// Extra modifiers.
    #[serde(default)]
    modifiers: Vec<String>,
    /// Element to focus first.
    #[serde(rename = "ref")]
    reference: Option<String>,
    /// Tab and diff mode.
    #[serde(flatten)]
    common: Common,
}

/// Arguments of `scroll`.
#[derive(Deserialize)]
struct ScrollArgs {
    /// Element to scroll into view.
    #[serde(rename = "ref")]
    reference: Option<String>,
    /// Direction.
    direction: Option<String>,
    /// Pixels.
    amount: Option<f64>,
    /// Tab and diff mode.
    #[serde(flatten)]
    common: Common,
}

/// Arguments of `wait_for`.
#[derive(Deserialize)]
struct WaitArgs {
    /// Text to wait for.
    text: Option<String>,
    /// CSS selector to wait for.
    selector: Option<String>,
    /// Ref to wait for.
    #[serde(rename = "ref")]
    reference: Option<String>,
    /// Wait for disappearance.
    #[serde(default)]
    gone: bool,
    /// Timeout in milliseconds.
    timeout_ms: Option<u64>,
    /// Tab and diff mode.
    #[serde(flatten)]
    common: Common,
}

/// Arguments of `click`.
#[derive(Deserialize)]
struct ClickArgs {
    /// Element ref.
    #[serde(rename = "ref")]
    reference: Option<String>,
    /// Viewport x, with `y`, instead of a ref.
    x: Option<f64>,
    /// Viewport y.
    y: Option<f64>,
    /// Tab and diff mode.
    #[serde(flatten)]
    common: Common,
}

/// Arguments of `check`.
#[derive(Deserialize)]
struct CheckArgs {
    /// Element ref.
    #[serde(rename = "ref")]
    reference: String,
    /// Wanted state (default true).
    #[serde(default = "default_true")]
    checked: bool,
    /// Tab and diff mode.
    #[serde(flatten)]
    common: Common,
}

/// Arguments of `drag`.
#[derive(Deserialize)]
struct DragArgs {
    /// Source element ref.
    from: String,
    /// Target element ref.
    to: String,
    /// Tab and diff mode.
    #[serde(flatten)]
    common: Common,
}

/// Arguments of `upload`.
#[derive(Deserialize)]
struct UploadArgs {
    /// File input ref.
    #[serde(rename = "ref")]
    reference: String,
    /// Files to put into the input.
    paths: Vec<String>,
    /// Tab and diff mode.
    #[serde(flatten)]
    common: Common,
}

/// Arguments of `pdf`.
#[derive(Deserialize)]
struct PdfArgs {
    /// Output path, a file in the download directory when absent.
    path: Option<String>,
    /// Tab id.
    tab: Option<String>,
}

/// Arguments of `grep`.
#[derive(Deserialize)]
struct GrepArgs {
    /// Regular expression.
    pattern: String,
    /// `snapshot` (default) or `text`.
    over: Option<String>,
    /// Most matches returned.
    limit: Option<usize>,
    /// Tab id.
    tab: Option<String>,
}

/// Arguments of `read`.
#[derive(Deserialize)]
struct ReadContentArgs {
    /// `text` (default), `markdown` or `links`.
    format: Option<String>,
    /// CSS selector of the part to read.
    selector: Option<String>,
    /// Cut the content after this many characters.
    max_chars: Option<usize>,
    /// Tab id.
    tab: Option<String>,
}

/// Arguments of `evaluate`.
#[derive(Deserialize)]
struct EvaluateArgs {
    /// JavaScript expression.
    js: String,
    /// Tab id.
    tab: Option<String>,
}

/// Arguments of `tab_open`.
#[derive(Deserialize)]
struct TabOpenArgs {
    /// URL to open, blank when absent.
    url: Option<String>,
    /// How much of the page change the response carries.
    #[serde(default)]
    diff: DiffMode,
}

/// Arguments of `tab_close`.
#[derive(Deserialize)]
struct TabCloseArgs {
    /// Tab id.
    id: String,
}

/// Arguments of `screenshot`.
#[derive(Deserialize)]
struct ScreenshotArgs {
    /// Capture beyond the viewport.
    #[serde(default)]
    full_page: bool,
    /// Tab id.
    tab: Option<String>,
}

/// Arguments of `run`.
#[derive(Deserialize)]
struct RunArgs {
    /// Script body.
    script: String,
    /// Wall-clock budget in milliseconds.
    timeout_ms: Option<u64>,
    /// How much of the final page change the response carries.
    #[serde(default)]
    diff: DiffMode,
}

/// Arguments of `read_output`.
#[derive(Deserialize)]
struct ReadArgs {
    /// Output id.
    id: String,
    /// Byte offset.
    #[serde(default)]
    offset: usize,
    /// Maximum bytes.
    limit: Option<usize>,
}

/// Decodes a tool's JSON arguments.
///
/// # Errors
/// Returns [`Error::InvalidArgument`] when they do not match the tool.
fn parse<T: for<'de> Deserialize<'de>>(args: Value) -> Result<T> {
    serde_json::from_value(args).map_err(|e| Error::InvalidArgument(e.to_string()))
}

impl ToolSet {
    /// Connects to a CDP endpoint (`http://127.0.0.1:PORT` or `ws://...`)
    /// with default options.
    ///
    /// # Errors
    /// Fails when the browser cannot be reached.
    pub async fn connect(endpoint: &str) -> Result<ToolSet> {
        Self::connect_with(endpoint, ToolOptions::default()).await
    }

    /// Connects with explicit [`ToolOptions`].
    ///
    /// # Errors
    /// Fails when the browser cannot be reached.
    pub async fn connect_with(endpoint: &str, options: ToolOptions) -> Result<ToolSet> {
        let browser = Browser::connect(endpoint).await?;
        let dir = options
            .download_dir
            .clone()
            .unwrap_or_else(downloads::default_dir);
        let _ = browser.set_download_dir(&dir).await;
        Ok(Self::from_browser(browser, options))
    }

    /// Wraps an already connected browser.
    pub fn from_browser(browser: Browser, options: ToolOptions) -> ToolSet {
        let store = match options.output_dir {
            Some(dir) => OutputStore::with_dir(dir),
            None => OutputStore::new(),
        };
        ToolSet {
            browser,
            store: Arc::new(store),
        }
    }

    /// The underlying browser.
    pub fn browser(&self) -> &Browser {
        &self.browser
    }

    /// The tool definitions, with terse descriptions.
    pub fn definitions() -> Vec<ToolDef> {
        let tab = ("tab", "string", "tab id (default active)");
        let r = ("ref", "string", "element ref like e5");
        let mut defs = vec![
            def(
                "snapshot",
                "Accessibility snapshot of the page: lines `- role \"name\" [ref=eN]`.",
                schema(
                    &[
                        (
                            "interactive",
                            "boolean",
                            "controls+headings only (default true); false = full tree",
                        ),
                        ("max_depth", "integer", "depth limit"),
                        tab,
                    ],
                    &[],
                ),
            ),
            def(
                "navigate",
                "Go to a URL; returns the page snapshot.",
                schema(&[("url", "string", "URL"), tab], &["url"]),
            ),
            def(
                "click",
                "Click an element (ref) or a point (x, y); returns the page diff.",
                schema(
                    &[
                        r,
                        ("x", "number", "viewport x, with y"),
                        ("y", "number", "viewport y"),
                        tab,
                    ],
                    &[],
                ),
            ),
            def(
                "type",
                "Type text key by key into an element or the focused one.",
                schema(&[r, ("text", "string", "text"), tab], &["text"]),
            ),
            def(
                "fill",
                "Replace an input's value, firing input/change.",
                schema(&[r, ("text", "string", "value"), tab], &["ref", "text"]),
            ),
            def(
                "select",
                "Choose a <select> option by value or label.",
                schema(
                    &[r, ("value", "string", "value or label"), tab],
                    &["ref", "value"],
                ),
            ),
            def(
                "press",
                "Press a key or chord, e.g. Enter, Control+a.",
                schema(
                    &[
                        ("key", "string", "key or chord"),
                        ("modifiers", "string[]", "extra modifiers"),
                        r,
                        tab,
                    ],
                    &["key"],
                ),
            ),
            def(
                "scroll",
                "Scroll an element into view or the page up/down/left/right/top/bottom.",
                schema(
                    &[
                        r,
                        ("direction", "string", "up|down|left|right|top|bottom"),
                        ("amount", "number", "pixels"),
                        tab,
                    ],
                    &[],
                ),
            ),
            def(
                "hover",
                "Move the pointer over an element.",
                schema(&[r, tab], &["ref"]),
            ),
            def(
                "wait_for",
                "Wait for text, a CSS selector or a ref (or its absence with gone).",
                schema(
                    &[
                        ("text", "string", "visible text"),
                        ("selector", "string", "CSS selector"),
                        r,
                        ("gone", "boolean", "wait until absent"),
                        ("timeout_ms", "integer", "default 5000"),
                        tab,
                    ],
                    &[],
                ),
            ),
            def(
                "tab_open",
                "Open a new tab (becomes active).",
                schema(&[("url", "string", "URL")], &[]),
            ),
            def(
                "tab_close",
                "Close a tab.",
                schema(&[("id", "string", "tab id")], &["id"]),
            ),
            def("tab_list", "List tabs.", schema(&[], &[])),
            def(
                "screenshot",
                "PNG screenshot (only when asked).",
                schema(&[("full_page", "boolean", "whole page"), tab], &[]),
            ),
            def(
                "grep",
                "Regex (case-insensitive) over snapshot lines (full tree, refs kept) or page text; max 100 matches.",
                schema(
                    &[
                        ("pattern", "string", "regex"),
                        ("over", "string", "snapshot (default)|text"),
                        ("limit", "integer", "max matches, default 100"),
                        tab,
                    ],
                    &["pattern"],
                ),
            ),
            def(
                "read",
                "Page content as text, markdown or links; large results are stored.",
                schema(
                    &[
                        ("format", "string", "text (default)|markdown|links"),
                        ("selector", "string", "CSS selector, default whole page"),
                        ("max_chars", "integer", "cut the content here"),
                        tab,
                    ],
                    &[],
                ),
            ),
            def(
                "evaluate",
                "Run JavaScript in the page; returns its JSON result.",
                schema(&[("js", "string", "expression"), tab], &["js"]),
            ),
            def(
                "check",
                "Set a checkbox, radio or switch to checked or unchecked.",
                schema(&[r, ("checked", "boolean", "default true"), tab], &["ref"]),
            ),
            def(
                "drag",
                "Drag one element onto another.",
                schema(
                    &[
                        ("from", "string", "source ref"),
                        ("to", "string", "target ref"),
                        tab,
                    ],
                    &["from", "to"],
                ),
            ),
            def(
                "upload",
                "Put files into a file input.",
                schema(
                    &[r, ("paths", "string[]", "file paths"), tab],
                    &["ref", "paths"],
                ),
            ),
            def(
                "pdf",
                "Save the page as a PDF; returns the path.",
                schema(&[("path", "string", "default: download dir"), tab], &[]),
            ),
            def(
                "run",
                "Run an async JS script: page.{navigate,click,fill,type,select,press,scroll,hover,waitFor,snapshot,find,url,text,evaluate}, browser.{tabs,open,close,select}, log(). Return JSON.",
                schema(
                    &[
                        ("script", "string", "async function body"),
                        ("timeout_ms", "integer", "budget, default 30000"),
                    ],
                    &["script"],
                ),
            ),
            def(
                "read_output",
                "Read a slice of a stored large output.",
                schema(
                    &[
                        ("id", "string", "output id"),
                        ("offset", "integer", "byte offset"),
                        ("limit", "integer", "max bytes"),
                    ],
                    &["id"],
                ),
            ),
        ];
        for d in &mut defs {
            if DIFF_TOOLS.contains(&d.name.as_str()) {
                d.input_schema["properties"]["diff"] =
                    json!({"type": "string", "enum": ["full", "summary", "none"]});
            }
        }
        defs
    }

    /// Calls a tool by name with a JSON arguments object.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] for unknown tools or malformed
    /// arguments and the action's own error otherwise.
    pub async fn call(&self, name: &str, args: Value) -> Result<ToolResponse> {
        let args = if args.is_null() { json!({}) } else { args };
        let mut image = None;
        let body = match name {
            "snapshot" => {
                let a: SnapshotArgs = parse(args)?;
                let page = self.browser.page(a.tab.as_deref()).await?;
                let text = page
                    .snapshot(SnapshotOptions {
                        interactive: a.interactive,
                        max_depth: a.max_depth,
                    })
                    .await?
                    .text();
                if text.is_empty() {
                    "(empty page)".to_string()
                } else {
                    self.store.cap(&text, SNAPSHOT_INLINE)
                }
            }
            "navigate" => {
                let a: NavigateArgs = parse(args)?;
                let page = self.page_for(&a.common).await?;
                page.navigate(&a.url).await?.render_capped(&self.store)
            }
            "click" => {
                let a: ClickArgs = parse(args)?;
                let page = self.page_for(&a.common).await?;
                let outcome = match (a.reference, a.x, a.y) {
                    (Some(r), _, _) => page.click(&r).await?,
                    (None, Some(x), Some(y)) => page.click_at(x, y).await?,
                    _ => {
                        return Err(Error::InvalidArgument(
                            "click needs ref, or both x and y".into(),
                        ));
                    }
                };
                outcome.render_capped(&self.store)
            }
            "hover" => {
                let a: RefArgs = parse(args)?;
                let page = self.page_for(&a.common).await?;
                page.hover(&a.reference).await?.render_capped(&self.store)
            }
            "type" => {
                let a: TypeArgs = parse(args)?;
                let page = self.page_for(&a.common).await?;
                page.type_text(a.reference.as_deref(), &a.text)
                    .await?
                    .render_capped(&self.store)
            }
            "fill" => {
                let a: ValueArgs = parse(args)?;
                let page = self.page_for(&a.common).await?;
                page.fill(&a.reference, &a.value)
                    .await?
                    .render_capped(&self.store)
            }
            "select" => {
                let a: ValueArgs = parse(args)?;
                let page = self.page_for(&a.common).await?;
                page.select(&a.reference, &a.value)
                    .await?
                    .render_capped(&self.store)
            }
            "press" => {
                let a: PressArgs = parse(args)?;
                let page = self.page_for(&a.common).await?;
                page.press(&a.key, &a.modifiers, a.reference.as_deref())
                    .await?
                    .render_capped(&self.store)
            }
            "scroll" => {
                let a: ScrollArgs = parse(args)?;
                let page = self.page_for(&a.common).await?;
                page.scroll(&ScrollOptions {
                    reference: a.reference,
                    direction: a.direction,
                    amount: a.amount,
                })
                .await?
                .render_capped(&self.store)
            }
            "wait_for" => {
                let a: WaitArgs = parse(args)?;
                let page = self.page_for(&a.common).await?;
                page.wait_for(&WaitOptions {
                    text: a.text,
                    selector: a.selector,
                    reference: a.reference,
                    gone: a.gone,
                    timeout_ms: a.timeout_ms,
                })
                .await?
                .render_capped(&self.store)
            }
            "tab_open" => {
                let a: TabOpenArgs = parse(args)?;
                let (page, outcome) = self
                    .browser
                    .open_with(a.url.as_deref().unwrap_or(""), a.diff)
                    .await?;
                format!("tab: {}\n{}", page.id(), outcome.render_capped(&self.store))
            }
            "tab_close" => {
                let a: TabCloseArgs = parse(args)?;
                self.browser.close(&a.id).await?;
                format!("ok: closed {}", a.id)
            }
            "tab_list" => {
                let tabs = self.browser.tabs().await?;
                if tabs.is_empty() {
                    "(no tabs)".to_string()
                } else {
                    tabs.iter()
                        .map(|t| {
                            format!(
                                "{} {} {:?} {}",
                                if t.active { "*" } else { "-" },
                                t.id,
                                t.title,
                                t.url
                            )
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            }
            "grep" => {
                let a: GrepArgs = parse(args)?;
                let page = self.browser.page(a.tab.as_deref()).await?;
                let over = GrepOver::parse(a.over.as_deref().unwrap_or("snapshot"))?;
                let found = page.grep(&a.pattern, over, a.limit).await?;
                self.store.cap(&found.render(), READ_INLINE)
            }
            "read" => {
                let a: ReadContentArgs = parse(args)?;
                let page = self.browser.page(a.tab.as_deref()).await?;
                let format = ReadFormat::parse(a.format.as_deref().unwrap_or("text"))?;
                let text = page
                    .read_content(format, a.selector.as_deref(), a.max_chars)
                    .await?;
                if text.is_empty() {
                    "(empty)".to_string()
                } else {
                    self.store.cap(&text, READ_INLINE)
                }
            }
            "evaluate" => {
                let a: EvaluateArgs = parse(args)?;
                let page = self.browser.page(a.tab.as_deref()).await?;
                let value = page.eval(&a.js).await?;
                self.store.cap(&value.to_string(), READ_INLINE)
            }
            "check" => {
                let a: CheckArgs = parse(args)?;
                let page = self.page_for(&a.common).await?;
                page.check(&a.reference, a.checked)
                    .await?
                    .render_capped(&self.store)
            }
            "drag" => {
                let a: DragArgs = parse(args)?;
                let page = self.page_for(&a.common).await?;
                page.drag(&a.from, &a.to).await?.render_capped(&self.store)
            }
            "upload" => {
                let a: UploadArgs = parse(args)?;
                let page = self.page_for(&a.common).await?;
                page.upload(&a.reference, &a.paths)
                    .await?
                    .render_capped(&self.store)
            }
            "pdf" => {
                let a: PdfArgs = parse(args)?;
                let page = self.browser.page(a.tab.as_deref()).await?;
                let path = page
                    .pdf(a.path.as_deref().map(std::path::Path::new))
                    .await?;
                format!("ok: saved PDF to {}", path.display())
            }
            "screenshot" => {
                let a: ScreenshotArgs = parse(args)?;
                let page = self.browser.page(a.tab.as_deref()).await?;
                let png = page.screenshot(a.full_page).await?;
                let text = format!("screenshot: png, {} bytes", png.len());
                image = Some(png);
                text
            }
            "run" => {
                let a: RunArgs = parse(args)?;
                let mut opts = RunOptions {
                    diff: a.diff,
                    ..RunOptions::default()
                };
                if let Some(ms) = a.timeout_ms {
                    opts.budget = Duration::from_millis(ms.min(MAX_RUN_MS));
                }
                sandbox::run(&self.browser, &a.script, opts)
                    .await?
                    .render_capped(&self.store)
            }
            "read_output" => {
                let a: ReadArgs = parse(args)?;
                let s =
                    self.store
                        .read(&a.id, a.offset, a.limit.unwrap_or(crate::output::MAX_READ))?;
                let mut text = format!(
                    "[{} bytes {}-{} of {}]\n{}",
                    a.id, s.start, s.end, s.total, s.text
                );
                if s.end < s.total {
                    text.push_str(&format!("\n[more: read_output offset={}]", s.end));
                }
                return Ok(Self::respond(text, None));
            }
            other => {
                return Err(Error::InvalidArgument(format!("unknown tool {other:?}")));
            }
        };
        Ok(self.respond_stored(body, image))
    }

    /// The page of the `tab` argument (the active tab when absent) with the
    /// requested diff mode.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] for an unknown tab.
    async fn page_for(&self, common: &Common) -> Result<Page> {
        Ok(self
            .browser
            .page(common.tab.as_deref())
            .await?
            .with_diff(common.diff))
    }

    /// Stores oversized text (replacing it by id and preview) and adds the
    /// token footer.
    fn respond_stored(&self, body: String, image: Option<Vec<u8>>) -> ToolResponse {
        if body.len() <= INLINE_LIMIT {
            return Self::respond(body, image);
        }
        let total = body.len();
        let tokens = estimate_tokens(&body);
        let preview = OutputStore::preview(&body).to_string();
        let id = self.store.put(body);
        let text = format!(
            "output stored as {id} ({total} bytes, ~{tokens} tokens); preview:\n{preview}\n...\nread it with read_output {{\"id\":\"{id}\",\"offset\":{}}}",
            preview.len()
        );
        Self::respond(text, image)
    }

    /// Adds the token footer and builds the response.
    fn respond(body: String, image: Option<Vec<u8>>) -> ToolResponse {
        let (text, tokens) = with_footer(&body);
        ToolResponse {
            text,
            tokens,
            image,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The footer makes the token count match the final text.
    #[test]
    fn footer_is_consistent() {
        for len in [0usize, 1, 7, 100, 2999, 3000, 29_999] {
            let body = "x".repeat(len);
            let (text, n) = with_footer(&body);
            assert_eq!(n, estimate_tokens(&text), "len {len}");
            assert!(text.ends_with(&format!("[~{n} tokens]")));
        }
    }

    /// Definitions cover every documented tool with object schemas.
    #[test]
    fn definitions_complete() {
        let names: Vec<String> = ToolSet::definitions().into_iter().map(|d| d.name).collect();
        for expected in [
            "snapshot",
            "navigate",
            "click",
            "type",
            "fill",
            "select",
            "press",
            "scroll",
            "hover",
            "wait_for",
            "tab_open",
            "tab_close",
            "tab_list",
            "screenshot",
            "run",
            "read_output",
        ] {
            assert!(names.iter().any(|n| n == expected), "missing {expected}");
        }
        for d in ToolSet::definitions() {
            assert_eq!(d.input_schema["type"], "object");
        }
    }
}
