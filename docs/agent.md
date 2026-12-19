# hermit-agent

`hermit-agent` is the agent layer of hermit. It talks **only** to the Chrome
DevTools Protocol (CDP), so it behaves identically against any endpoint: the
hermit helper, a downloaded Chromium, or a Chrome started with
`--remote-debugging-port`. An endpoint is `http://127.0.0.1:PORT` (resolved
through `/json/version`), `host:port`, or a `ws://` browser URL.

Layers, from the bottom:

| Module | Role |
| --- | --- |
| `cdp` | one websocket, flat sessions, request/response correlation, events |
| `snapshot`, `refs`, `diff` | accessibility snapshot, stable refs, diffs |
| `settle`, `page`, `actions` | settling, dialogs, `Page` actions |
| `browser` | tabs |
| `sandbox` | the `run` JavaScript sandbox |
| `output` | store for oversized results |
| `tools` | transport-neutral tool layer (`ToolSet`) for MCP or any other transport |

## Snapshot format

`Accessibility.getFullAXTree` is called for the main frame and every child
frame; child frames are attached under their `<iframe>` node. Each kept node is
one line, two spaces of indent per depth level:

```
- document "Login" [ref=e1]
  - main [ref=e2]
    - heading "Sign in" [ref=e3] [level=1]
    - textbox "Username" [ref=e6] [value="alice"]
    - button "Log in" [ref=e8]
```

`- role "name" [ref=eN]`, then optional attributes as `[key=value]`, then, in
interactive mode for links, ` -> target`.

* Roles are the browser's AX roles lower-cased; `StaticText` is shown as
  `text` and `RootWebArea` as `document`.
* Names are whitespace-collapsed, quotes escaped, and cut at 200 characters
  (`…`). A node without a name has no quoted part.
* Attributes: `level` (headings), `checked`, `expanded`, `pressed` (any value),
  `disabled`, `selected`, `required`, `readonly`, `invalid` (only when set),
  and `value` (controls that have one, quoted).
* **Full mode** (`interactive: false`) keeps every node except ignored ones, `none`,
  `presentation`, `generic` without a name, list markers and line breaks. Label
  text that merely repeats the labelled control, and static text equal to its
  parent's name, are dropped.
* **Interactive mode** (`interactive: true`, the default in the tools) keeps only controls (`button`,
  `link`, `textbox`, `searchbox`, `checkbox`, `radio`, `combobox`, `listbox`,
  `option`, `slider`, `switch`, `tab`, `menuitem*`, `spinbutton`, `treeitem`),
  headings, and live regions (`alert`, `alertdialog`, `status`, whose text is
  shown as their name). Static text and layout nodes are dropped; their
  children are re-parented to the nearest kept ancestor.
* Links in interactive mode end with ` -> target`: a **path** (with query and
  fragment) when the link is same-origin with the page, the full URL otherwise.
* `max_depth` keeps lines up to that depth (0 is the top level, counted in
  rendered lines).

Snapshots are **interactive by default** wherever an agent sees them: the
`snapshot` tool (`interactive: false` gives the full tree), the snapshots and
diffs inside action responses (a page remembers the options of its last
snapshot and starts interactive; an explicit full snapshot switches that tab to
full until the next explicit one), and `page.snapshot()` in the sandbox. The
library call `Page::snapshot` takes explicit `SnapshotOptions`, whose `Default`
is the full tree. Layout tables (`layouttable*`), separator text such as `|`,
and unnamed wrappers never appear in either mode; in interactive mode the only
non-actionable lines are headings and live regions, and live regions carry no
ref. Measured on https://news.ycombinator.com: the `navigate` response was a
full non-interactive snapshot of 627 lines (~9.1k tokens, with `layouttable`,
`layouttablerow` and `"|"` text lines); it is now 203 lines (~4.3k tokens, almost
all of it link URLs). The full tree is 611 lines (~7.6k tokens) after layout
tables were flattened. Wikipedia's Rust article: 7861 lines (~120k tokens)
full, 1737 lines (~50k) interactive.

## Refs

`eN` identifies a DOM node. The ref table is keyed on
`(loader id of the node's document, frame id, backend DOM node id)`:

* The same node keeps its ref across snapshots, also when other parts of the
  page change.
* When the main frame navigates (new loader id) the table is cleared and
  numbering restarts at `e1`. Old refs then fail with `bad ref` (unknown) or
  `stale ref`.
* **Stale recovery**: every ref remembers role, name and *ordinal* (its
  position among non-ignored nodes with the same role and name, in tree
  order). When an action finds the node gone (replaced by a script, detached),
  the page is re-read and the node with the same role, name and ordinal takes
  over the ref number. If no such node exists the action fails with
  `stale ref`.
* `page.find({role, name, exact, nth})` returns a ref without a prior
  snapshot. Without `exact` the name matches case-insensitively as a
  substring; `role` accepts raw or displayed roles.

## Diffs

Every action response contains the change of the page, measured against the
latest snapshot (taken with the same options as that snapshot):

1. **URL changed** (including the fragment): the full new snapshot, under
   `snapshot:`.
2. **Layout signature changed**: unified-diff-like hunks under `diff:`, with
   three lines of context and `@@ -a,b +c,d @@` headers; `+`, `-` and space
   prefixes.
3. **Otherwise** `no change`, with one exception: the line of the control the
   action itself addressed (`click`, `fill`, `type`, `select`, `press` with a
   ref) is reported if its text changed, e.g. a new `[value="..."]` or
   `[checked=true]`.

The **layout signature** is the sequence of `(ref, role, frame, depth)` of all
rendered lines. Names, text and values are *not* part of it, so a clock that
rewrites its text every 50 ms yields `no change`. Two details keep that
honest: lines of role `text` count with ref `0` (scripts that set
`textContent` replace the text node, which would otherwise look like a
structural change), and live regions (`alert`, `alertdialog`, `status`) include
their whole line, because a changed announcement is meaningful.

Without an earlier snapshot the response carries the full snapshot.

## Settle

After an action the page counts as ready once **100 ms** pass without a DOM
mutation. A `MutationObserver` (installed in every document through
`Page.addScriptToEvaluateOnNewDocument`) records the last mutation time; the
wait ends exactly 100 ms after the later of the last mutation and the end of
the action (an in-page timer chain, no polling from outside), so it never takes
less than ~100 ms and never overshoots to a poll boundary. The wait is capped
at **600 ms** after an action and **1.5 s** after a navigation. When the main
frame is loading (for example a form submit navigated), the wait is extended to
the navigation cap. `navigate` additionally waits (up to 15 s) for the load
event before settling. A response reports how long settling took through
`Outcome::settle_ms` and whether the cap ended it. `wait_for` polls every 20 ms
and does not settle when its condition already holds. Inside `run` the settle
wait is deferred (see below).

## Dialogs

JavaScript dialogs never block an action. The page's event task answers every
`Page.javascriptDialogOpening` immediately and records it; the next response
lists it as `dialog: alert "message" -> accepted`. Default policy (`Auto`):
`alert` and `beforeunload` are accepted, `confirm` and `prompt` are dismissed.
`Page::set_dialog_policy` switches to `AcceptAll` (prompts get their default
text) or `DismissAll` (`beforeunload` is still accepted so navigation is never
trapped). Dialogs are reported once.

## Actions

On `Page` (all return an `Outcome` with message, URL, dialogs and diff):
`navigate`, `click`, `hover`, `type_text`, `fill`, `select`, `press`, `scroll`,
`wait_for`; plus `snapshot`, `find`, `eval`, `text`, `url`, `screenshot`.
On `Browser`: `tabs`, `open`, `close`, `select`, `page`, `active`.

* `click`/`hover` scroll the element into view and use the centre of its box
  model with real `Input.dispatchMouseEvent` events.
* `type_text` focuses the element (caret at the end) and sends one
  `Input.dispatchKeyEvent` down/up pair per character; `\n` is Enter, `\t` Tab.
* `fill` sets the value through the native setter and fires `input` and
  `change`.
* `select` picks a `<select>` option by value or label (the ref may be the
  select or one of its options).
* `press` takes `Enter`, `Tab`, `Escape`, `Backspace`, `Delete`, arrows,
  `Home`/`End`/`PageUp`/`PageDown`, `F1`-`F12`, `Space`, single characters, and
  chords like `Control+a` or `Ctrl+Shift+Tab` (extra modifiers can be given
  separately: `Alt`, `Control`, `Meta`, `Shift`).
* `scroll` scrolls an element into view or the page `up|down|left|right|top|bottom`
  by `amount` pixels (default 80 % of the viewport).
* `wait_for` polls every 50 ms for visible text, a CSS selector or a ref
  (`gone: true` waits for absence); default timeout 5 s, maximum 60 s.
* Screenshots (`Page.captureScreenshot`, PNG) are taken only when asked.

## The `run` sandbox

`run(&browser, script, RunOptions)` executes the script as the body of an
`async` function in QuickJS (rquickjs). In scope:

```
page.navigate(url)                       page.click(ref)       page.hover(ref)
page.type(ref|null, text)                page.fill(ref, text)  page.select(ref, valueOrLabel)
page.press(key, {modifiers, ref} | [modifiers])
page.scroll({ref, direction, amount})    page.waitFor({text|selector|ref, gone, timeout})
page.snapshot({interactive, maxDepth})   -> string
page.find({role, name, exact, nth})      -> ref string
page.url()  page.text()  page.evaluate(js)   -> JSON value
browser.tabs()  browser.open(url)  browser.close(id)  browser.select(id)  browser.page(id)
log(...)                                 console.log is an alias
```

`page` always means the browser's active tab; `browser.open` makes the new tab
active; `browser.page(id)` gives the same methods bound to one tab. Action
methods resolve to `{message}` only, never a diff or a snapshot; failures
throw ordinary exceptions (`try/catch` works). Inside a script, actions skip
the snapshot/diff work and **defer their settle wait**: the wait (100 ms after
the later of the last DOM mutation and the end of the action, same caps) is
paid once, before the next read (`find`, `snapshot`, `text`, `url`,
`evaluate`) or when the script ends. A successful `waitFor` counts as a
synchronisation point and clears the owed wait; a `waitFor` that is already
true does not settle at all. Changes made through `evaluate` are not waited
for. `page.snapshot()` is interactive unless called with `{interactive:
false}`.

Limits: one **wall-clock budget** covers the whole script (default 30 s,
`RunOptions::budget`, `timeout_ms` in the tool): an interrupt handler stops
busy loops and a timeout stops never-resolving awaits; the runtime heap is
limited to **64 MiB**. The script returns JSON (`return value`).

The response has the script's return value (`result: ...`), the `log` lines,
and **one** diff of the active page versus before the script (a full snapshot if
the active tab changed). Errors, budget and memory failures appear as
`error: ...` in the same response, still with logs and diff.

Example login:

```js
await page.navigate("https://app.example/login");
const user = await page.find({ role: "textbox", name: "Username" });
const pass = await page.find({ role: "textbox", name: "Password" });
await page.fill(user, "alice");
await page.fill(pass, "secret");
await page.click(await page.find({ role: "button", name: "Log in" }));
await page.waitFor({ text: "Welcome" });
log("logged in");
return { url: await page.url(), welcome: await page.find({ role: "heading", name: "Welcome" }) };
```

## Output store

Any tool result longer than **30 000 UTF-8 bytes** is stored in memory
(optionally also under a directory given in `ToolOptions::output_dir`, for
example `~/.cache/hermit/outputs`) and replaced by a response naming its id
(`out-1`, `out-2`, ...), size and a 600-byte preview. `read_output {id, offset,
limit}` returns a slice (byte offsets, moved to character boundaries; at most
20 000 bytes per call) and says where to continue.

## Token estimate

Every `ToolResponse` text ends with a footer line `[~N tokens]`. `N` is the
UTF-8 byte length of the whole text, footer included, divided by 3 and rounded
up; `ToolResponse::tokens` carries the same number.

## Tools

`ToolSet::connect(endpoint)`, `ToolSet::definitions()`,
`ToolSet::call(name, args)`. Every page tool accepts an optional `tab` (tab id).

| Tool | Arguments |
| --- | --- |
| `snapshot` | `interactive?` (default true), `max_depth?` |
| `navigate` | `url` |
| `click`, `hover` | `ref` |
| `type` | `text`, `ref?` |
| `fill` | `ref`, `text` |
| `select` | `ref`, `value` |
| `press` | `key`, `modifiers?[]`, `ref?` |
| `scroll` | `ref?`, `direction?`, `amount?` |
| `wait_for` | `text?` / `selector?` / `ref?` (exactly one), `gone?`, `timeout_ms?` |
| `tab_open` | `url?` |
| `tab_close` | `id` |
| `tab_list` | none |
| `screenshot` | `full_page?` (the response carries PNG bytes) |
| `run` | `script`, `timeout_ms?` |
| `read_output` | `id`, `offset?`, `limit?` |

## Tests

`cargo test -p hermit-agent` serves `tests/fixtures/*.html` from a local
server and drives a real browser. With `HERMIT_TEST_CDP=http://127.0.0.1:PORT`
the tests attach to that browser; otherwise they launch `/usr/bin/chromium`
(`HERMIT_TEST_BROWSER` overrides) headless with a profile under
`~/.cache/scratch/hermit`, share it between tests of a binary, and kill it and
delete the profile when the last test finishes.
