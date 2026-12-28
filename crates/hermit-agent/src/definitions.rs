//! Tool definitions for tool-listing transports, in two profiles: every
//! tool, or only `run` and `read_output` with a complete reference of the
//! sandbox in the `run` description.

use serde_json::{Value, json};

use crate::tools::ToolDef;

/// Which tools a listing contains.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Profile {
    /// Every tool, one definition each.
    #[default]
    Full,
    /// Only `run` and `read_output`; the `run` description documents the whole
    /// sandbox API, so an agent needs nothing else.
    Run,
}

/// A schema property: name, type and description. A type `string[]` is an
/// array of strings, `enum:a|b` a string of those values; an empty
/// description is left out.
type Prop = (&'static str, &'static str, &'static str);

/// Tab id, default the active tab.
const TAB: Prop = ("tab", "id", "");

/// Response detail of action tools.
const DIFF: Prop = ("diff", "enum:full|summary|none", "");

/// Element ref such as `e5`, `5` or the integer 5.
const REF: Prop = ("ref", "ref", "");

/// CSS selector of the first matching element.
const SELECTOR: Prop = ("selector", "string", "");

/// What `run` does and every call of its sandbox, for the [`Profile::Run`] listing.
const RUN_REFERENCE: &str = "Run an async JS function body in a sandbox; `return` JSON. Batch many steps in one call; the response is the result, logs and one final page diff.\n\
Actions (resolve to {message}): page.navigate(url) click(ref | {x,y}) hover(ref) type(ref|null, text) fill(ref, text) select(ref, value) check(ref, on=true) press(key, {modifiers, ref}) scroll({ref, direction, amount}) drag(fromRef, toRef) upload(ref, paths) waitFor({text|selector|ref, gone, timeout}) sleep(ms) (max 10 s; also page.wait, setTimeout).\n\
fill verifies its result (also contenteditable); type's \\n is a line break, never a submit (skipped in single-line inputs): press('Enter') sends.\n\
Reads: page.snapshot({interactive=true, maxDepth}) -> lines `- role \"name\" [ref=eN]` (clickable = div/span with a click handler); find({role, name, exact, nth}) -> ref; grep(string|RegExp (no i flag = case-sensitive; no lookaround), {over:'snapshot'|'text', limit}) -> lines; read({format:'text'|'markdown'|'links', selector, max_chars}); url(); text(); evaluate(js); pdf(path?); downloads().\n\
browser.tabs(all?) adopt(id) open(url) close(id) select(id) page(id); log(...). open reuses a tab at url; close tabs when done. page.waitForPopup({timeout}) -> popup page; page itself stays until the script ends. Errors throw. Results over 30 KB are stored: read_output.\n\
Also: goto(url) (against base_url) -> text; click(t, {human}); type(t, text, {delay, submit}); a string target is a ref (e5, 5) or a CSS selector; text(sel?) title() screenshot({fullPage, selector}) -> base64; evaluate(fn|js, arg); waitFor(what, {timeout}); waitForResponse(pattern, {timeout, type}); requests(p?) count(p?).\n\
check(name, ok, detail); parallel(items, fn, limit?); ctx = browser.newContext({device, viewport, locale, timezone, userAgent, headless}) (fresh profile), ctx.newPage(), ctx.close().\n\
Using these, or recipe/save/base_url/human/limit/record, answers JSON {ok, value, error, checks, passed, failed, logs, steps, ms, recipe, recording}; recipe runs a saved script, list lists them.";

/// Builds a JSON Schema object from properties; `required` lists the
/// mandatory ones.
fn schema(props: &[Prop], required: &[&str]) -> Value {
    let mut p = serde_json::Map::new();
    for (name, ty, desc) in props {
        let mut spec = if *ty == "string[]" {
            json!({"type": "array", "items": {"type": "string"}})
        } else if *ty == "ref" || *ty == "id" {
            json!({"type": ["integer", "string"]})
        } else if *ty == "end" {
            json!({"type": ["object", "string"], "properties": {
                "ref": {"type": ["integer", "string"]},
                "selector": {"type": "string"},
                "x": {"type": "number"},
                "y": {"type": "number"},
            }})
        } else if let Some(values) = ty.strip_prefix("enum:") {
            json!({"type": "string", "enum": values.split('|').collect::<Vec<_>>()})
        } else {
            json!({"type": ty})
        };
        if !desc.is_empty() {
            spec["description"] = json!(desc);
        }
        p.insert((*name).to_string(), spec);
    }
    let mut s = json!({"type": "object", "properties": p});
    if !required.is_empty() {
        s["required"] = json!(required);
    }
    s
}

/// Builds a tool definition.
fn def(name: &str, description: &str, input_schema: Value) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: description.into(),
        input_schema,
    }
}

/// The `run` definition with `description`.
fn run_def(description: &str) -> ToolDef {
    def(
        "run",
        description,
        schema(
            &[
                ("script", "string", "async function body"),
                ("recipe", "string", "saved script to run"),
                ("save", "string", "name to save under"),
                ("list", "boolean", "list saved"),
                ("base_url", "string", "for goto"),
                ("human", "boolean", ""),
                ("limit", "integer", "context pages, max 8"),
                ("record", "boolean", ""),
                ("format", "enum:text|json", ""),
                ("timeout_ms", "integer", "idle ms, default 30000"),
                TAB,
                DIFF,
            ],
            &[],
        ),
    )
}

/// The `read_output` definition.
fn read_output_def() -> ToolDef {
    def(
        "read_output",
        "Read a slice of a stored output.",
        schema(
            &[
                ("id", "string", ""),
                ("offset", "integer", "byte offset"),
                ("limit", "integer", "max bytes"),
            ],
            &["id"],
        ),
    )
}

/// The definitions of a profile.
pub(crate) fn definitions(profile: Profile) -> Vec<ToolDef> {
    match profile {
        Profile::Run => vec![run_def(RUN_REFERENCE), read_output_def()],
        Profile::Full => {
            let mut all = full();
            all.extend(crate::ext::definitions());
            all
        }
    }
}

/// Every tool, each with the shortest description that says what it does.
fn full() -> Vec<ToolDef> {
    vec![
        def(
            "snapshot",
            "Page snapshot: `- role \"name\" [ref=eN]` lines; interactive by default.",
            schema(
                &[
                    ("interactive", "boolean", "false: full tree"),
                    ("max_depth", "integer", ""),
                    TAB,
                ],
                &[],
            ),
        ),
        def(
            "grep",
            "Regex over snapshot lines (full tree, refs kept) or page text.",
            schema(
                &[
                    ("pattern", "string", ""),
                    ("over", "enum:snapshot|text", ""),
                    ("limit", "integer", "default 100"),
                    TAB,
                ],
                &["pattern"],
            ),
        ),
        def(
            "read",
            "Page content as text, markdown or links.",
            schema(
                &[
                    ("format", "enum:text|markdown|links", ""),
                    ("selector", "string", "CSS"),
                    ("max_chars", "integer", ""),
                    TAB,
                ],
                &[],
            ),
        ),
        def(
            "evaluate",
            "Run JS in the page (`expression` also accepted); JSON result.",
            schema(
                &[
                    ("js", "string", ""),
                    ("expression", "string", "alias of js"),
                    TAB,
                ],
                &[],
            ),
        ),
        def(
            "navigate",
            "Open a URL; returns the snapshot, final address, title and HTTP status.",
            schema(&[("url", "string", ""), TAB, DIFF], &["url"]),
        ),
        def(
            "click",
            "Click a ref or selector, or x,y. human: glide pointer, smooth scroll, linger.",
            schema(
                &[
                    REF,
                    SELECTOR,
                    ("x", "number", ""),
                    ("y", "number", ""),
                    ("human", "boolean", ""),
                    TAB,
                    DIFF,
                ],
                &[],
            ),
        ),
        def(
            "hover",
            "Hover a ref or selector, or x,y.",
            schema(
                &[
                    REF,
                    SELECTOR,
                    ("x", "number", ""),
                    ("y", "number", ""),
                    TAB,
                    DIFF,
                ],
                &[],
            ),
        ),
        def(
            "type",
            "Type into a ref or selector, or the focused element; not into lists or boxes. submit: press Enter after. delay_ms: key by key with that pause.",
            schema(
                &[
                    REF,
                    SELECTOR,
                    ("text", "string", ""),
                    ("submit", "boolean", ""),
                    ("delay_ms", "integer", "0..1000"),
                    TAB,
                    DIFF,
                ],
                &["text"],
            ),
        ),
        def(
            "fill",
            "Set an input's value.",
            schema(
                &[REF, SELECTOR, ("text", "string", ""), TAB, DIFF],
                &["text"],
            ),
        ),
        def(
            "select",
            "Choose a <select> option by value or label.",
            schema(
                &[REF, SELECTOR, ("value", "string", ""), TAB, DIFF],
                &["value"],
            ),
        ),
        def(
            "check",
            "Check or uncheck a checkbox, radio or switch.",
            schema(
                &[
                    REF,
                    SELECTOR,
                    ("checked", "boolean", "default true"),
                    TAB,
                    DIFF,
                ],
                &[],
            ),
        ),
        def(
            "press",
            "Press a key or chord, e.g. Enter, Control+a; modifiers shift, control, alt, meta; focuses ref/selector first.",
            schema(
                &[
                    ("key", "string", ""),
                    ("modifiers", "string[]", ""),
                    REF,
                    SELECTOR,
                    TAB,
                    DIFF,
                ],
                &["key"],
            ),
        ),
        def(
            "scroll",
            "Bring a ref/selector into view, or scroll the page (or that element) by direction and amount.",
            schema(
                &[
                    REF,
                    SELECTOR,
                    ("direction", "enum:up|down|left|right|top|bottom", ""),
                    ("amount", "number", "pixels"),
                    TAB,
                    DIFF,
                ],
                &[],
            ),
        ),
        def(
            "drag",
            "Drag from one place to another; each end is a ref, or {ref|selector|x,y}.",
            schema(
                &[
                    ("from", "end", "ref, or {ref|selector|x,y}"),
                    ("to", "end", "ref, or {ref|selector|x,y}"),
                    TAB,
                    DIFF,
                ],
                &["from", "to"],
            ),
        ),
        def(
            "upload",
            "Put files into a file input.",
            schema(
                &[REF, SELECTOR, ("paths", "string[]", ""), TAB, DIFF],
                &["paths"],
            ),
        ),
        def(
            "wait_for",
            "Wait for text, a selector or a ref (or its absence).",
            schema(
                &[
                    ("text", "string", ""),
                    ("selector", "string", ""),
                    REF,
                    ("gone", "boolean", ""),
                    ("timeout_ms", "integer", "default 5000"),
                    TAB,
                    DIFF,
                ],
                &[],
            ),
        ),
        def(
            "handoff",
            "Hand the tab to a person (login, captcha, 2FA, payment): banner with Done; blocks until Done, the optional wait_for condition or timeout.",
            schema(
                &[
                    ("reason", "string", "shown to the person"),
                    ("text", "string", ""),
                    ("selector", "string", ""),
                    REF,
                    ("gone", "boolean", ""),
                    ("timeout_ms", "integer", "default 300000, max 600000"),
                    TAB,
                    DIFF,
                ],
                &["reason"],
            ),
        ),
        def(
            "tab_open",
            "Open a tab; it becomes active.",
            schema(&[("url", "string", ""), DIFF], &[]),
        ),
        def(
            "tab_close",
            "Close a tab.",
            schema(&[("id", "string", "")], &["id"]),
        ),
        def(
            "tab_list",
            "List your tabs; all=true adds others' (~).",
            schema(&[("all", "boolean", "")], &[]),
        ),
        def(
            "tab_adopt",
            "Take over an existing tab; it becomes active.",
            schema(&[("id", "string", "")], &["id"]),
        ),
        def(
            "screenshot",
            "PNG screenshot: viewport, `full_page` (cut at 16000 px) or one element by ref/selector (not both).",
            schema(&[("full_page", "boolean", ""), REF, SELECTOR, TAB], &[]),
        ),
        def(
            "pdf",
            "Save the page as a PDF; returns the path.",
            schema(&[("path", "string", "default: download dir"), TAB], &[]),
        ),
        run_def(
            "Run an async JS script batching many steps: page.{navigate,click,fill,type,press,scroll,waitFor,find,grep,read,snapshot,text,evaluate,\u{2026}}, browser.{tabs,adopt,open,close,select}, log(). Returns JSON.",
        ),
        read_output_def(),
    ]
}
