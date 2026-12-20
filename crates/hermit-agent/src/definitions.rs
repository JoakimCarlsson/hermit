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
const TAB: Prop = ("tab", "string", "");

/// Response detail of action tools.
const DIFF: Prop = ("diff", "enum:full|summary|none", "");

/// Element ref such as `e5`.
const REF: Prop = ("ref", "string", "");

/// What `run` does and every call of its sandbox, for the [`Profile::Run`] listing.
const RUN_REFERENCE: &str = "Run an async JS function body in a sandbox; `return` JSON. Batch many steps in one call; the response is the result, logs and one final page diff.\n\
Actions (resolve to {message}): page.navigate(url) click(ref | {x,y}) hover(ref) type(ref|null, text) fill(ref, text) select(ref, value) check(ref, on=true) press(key, {modifiers, ref}) scroll({ref, direction, amount}) drag(fromRef, toRef) upload(ref, paths) waitFor({text|selector|ref, gone, timeout}) sleep(ms) (max 10 s; also page.wait, setTimeout).\n\
fill verifies its result (also contenteditable); type's \\n is a line break, never a submit (skipped in single-line inputs): press('Enter') sends.\n\
Reads: page.snapshot({interactive=true, maxDepth}) -> lines `- role \"name\" [ref=eN]` (clickable = div/span with a click handler); find({role, name, exact, nth}) -> ref; grep(string|RegExp (no i flag = case-sensitive; no lookaround), {over:'snapshot'|'text', limit}) -> lines; read({format:'text'|'markdown'|'links', selector, max_chars}); url(); text(); evaluate(js); pdf(path?); downloads().\n\
browser.tabs(all?) adopt(id) open(url) close(id) select(id) page(id); log(...). open reuses a tab at url; close tabs when done. Errors throw. Results over 30 KB are stored: read_output.";

/// Builds a JSON Schema object from properties; `required` lists the
/// mandatory ones.
fn schema(props: &[Prop], required: &[&str]) -> Value {
    let mut p = serde_json::Map::new();
    for (name, ty, desc) in props {
        let mut spec = if *ty == "string[]" {
            json!({"type": "array", "items": {"type": "string"}})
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
                ("timeout_ms", "integer", "idle ms, default 30000"),
                DIFF,
            ],
            &["script"],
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
        Profile::Full => full(),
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
            "Run JS in the page; JSON result.",
            schema(&[("js", "string", ""), TAB], &["js"]),
        ),
        def(
            "navigate",
            "Open a URL; returns the snapshot.",
            schema(&[("url", "string", ""), TAB, DIFF], &["url"]),
        ),
        def(
            "click",
            "Click a ref, or x,y.",
            schema(
                &[REF, ("x", "number", ""), ("y", "number", ""), TAB, DIFF],
                &[],
            ),
        ),
        def("hover", "Hover a ref.", schema(&[REF, TAB, DIFF], &["ref"])),
        def(
            "type",
            "Type into a ref, or the focused element.",
            schema(&[REF, ("text", "string", ""), TAB, DIFF], &["text"]),
        ),
        def(
            "fill",
            "Set an input's value.",
            schema(&[REF, ("text", "string", ""), TAB, DIFF], &["ref", "text"]),
        ),
        def(
            "select",
            "Choose a <select> option by value or label.",
            schema(
                &[REF, ("value", "string", ""), TAB, DIFF],
                &["ref", "value"],
            ),
        ),
        def(
            "check",
            "Check or uncheck a checkbox, radio or switch.",
            schema(
                &[REF, ("checked", "boolean", "default true"), TAB, DIFF],
                &["ref"],
            ),
        ),
        def(
            "press",
            "Press a key or chord, e.g. Enter, Control+a.",
            schema(
                &[
                    ("key", "string", ""),
                    ("modifiers", "string[]", ""),
                    REF,
                    TAB,
                    DIFF,
                ],
                &["key"],
            ),
        ),
        def(
            "scroll",
            "Scroll a ref into view, or the page.",
            schema(
                &[
                    REF,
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
            "Drag one ref onto another.",
            schema(
                &[
                    ("from", "string", "ref"),
                    ("to", "string", "ref"),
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
                &[REF, ("paths", "string[]", ""), TAB, DIFF],
                &["ref", "paths"],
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
            "PNG screenshot.",
            schema(&[("full_page", "boolean", ""), TAB], &[]),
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
