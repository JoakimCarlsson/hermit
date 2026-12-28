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
| `clickable` | clickable elements that have no ARIA role |
| `settle`, `page`, `actions`, `input` | settling, dialogs, `Page` actions (click, type, drag, upload, ...) |
| `content` | `grep`, readable page content, PDF export |
| `downloads` | download directory and completed downloads |
| `browser` | tabs |
| `sandbox` | the `run` JavaScript sandbox |
| `output` | store and inline caps for large results |
| `definitions`, `tools` | transport-neutral tool layer (`ToolSet`) for MCP or any other transport |

## Snapshot format

`Accessibility.getFullAXTree` is called for the main frame and every child
frame (concurrently, together with the clickable pass below); child frames are
attached under their `<iframe>` node. Each kept node is one line, two spaces of
indent per depth level:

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
  `text`, `RootWebArea` as `document`, and elements without a role that react
  to clicks as `clickable` (see below).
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
  `clickable` elements, headings, and live regions (`alert`, `alertdialog`,
  `status`, whose text is shown as their name). Static text and layout nodes
  are dropped; their children are re-parented to the nearest kept ancestor.
  **Refs are minted only for controls, clickables and headings**: live regions
  carry no ref, so the numbering of an interactive snapshot is dense.
* `max_depth` keeps lines up to that depth (0 is the top level, counted in
  rendered lines).

### Clickable elements without a role

Pages often build buttons from `div`s and `span`s. One in-page pass after
every snapshot lists elements whose computed `cursor` is `pointer` (and whose
parent's is not, so only the outermost element of a clickable region counts)
or that have an `onclick` handler. An element qualifies when it is visible, has
a text, `aria-label` or `title`, and neither is nor contains a native or ARIA
control. The pass stops after 40 ms, 8 000 elements or 200 hits, so its cost is
bounded; the elements are turned into backend node ids with
`Runtime.getProperties` and `DOM.describeNode` (pipelined, in parallel with the
accessibility tree fetch) and matched against accessibility nodes, which then
get the role `clickable` and the label as name:

```
- clickable "Buy now $5" [ref=e2]
- clickable "Toggle menu" [ref=e3]
```

Limits: only the main frame is scanned, and handlers added with
`addEventListener` on an element whose cursor is not `pointer` are not seen.
`page.find({role: "clickable", name})` finds them, and a stale `clickable` ref
is recovered like any other.

### Link targets

Links in interactive mode end with ` -> target`: a **path** (with query and
fragment) when the link is same-origin with the page, the full URL otherwise.
To save tokens the target is left out when it adds nothing:

* it is empty, `#`, or a `javascript:` URL;
* it is a same-page `#fragment` and the link has a name (`[12]` footnote
  markers); an unnamed link keeps it;
* it repeats the previous link's target (for example "3 hours ago" followed
  by "112 comments"), or it is implied by the name: the last path segment, a
  query value or the fragment spells the name ignoring case, punctuation and a
  trailing `(qualifier)` (`/wiki/Memory_safety` for "memory safety",
  `/user?id=grej` for "grej"), or the name is the URL itself.

A kept target is cut at 80 characters with `…`. Consecutive unnamed links with
the same target as the link line before them are collapsed into the first.

Measured on https://news.ycombinator.com (interactive `navigate`, 203 lines):
~4.3k tokens before, ~3.5k now. Wikipedia's Rust article (interactive):
~50.4k tokens before, ~28k now, of which the response shows the first ~5k
(see Inline caps). The full tree of the HN page is 611 lines (~7.6k tokens).

Snapshots are **interactive by default** wherever an agent sees them: the
`snapshot` tool (`interactive: false` gives the full tree), the snapshots and
diffs inside action responses (a page remembers the options of its last
snapshot and starts interactive; an explicit full snapshot switches that tab to
full until the next explicit one), and `page.snapshot()` in the sandbox. The
library call `Page::snapshot` takes explicit `SnapshotOptions`, whose `Default`
is the full tree. Layout tables (`layouttable*`), separator text such as `|`,
and unnamed wrappers never appear in either mode.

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
   one line of context and `@@ -a,b +c,d @@` headers; `+`, `-` and space
   prefixes. When the hunks would be at least as long as the new snapshot,
   the full snapshot comes back under `snapshot:` instead.
3. **Otherwise** `no change`, with one exception: the line of the control the
   action itself addressed (`click`, `fill`, `type`, `select`, `press` with a
   ref) is reported if its text changed, e.g. a new `[value="..."]` or
   `[checked=true]`, as its new line alone with a `+` prefix and no header.

The **layout signature** is the sequence of `(ref, role, frame, depth)` of all
rendered lines. Names, text and values are *not* part of it, so a clock that
rewrites its text every 50 ms yields `no change`. Two details keep that
honest: lines of role `text` count with ref `0` (scripts that set
`textContent` replace the text node, which would otherwise look like a
structural change), and live regions (`alert`, `alertdialog`, `status`) include
their whole line, and in the full view (`interactive: false`) the text lines
below them too, because a changed announcement is meaningful.

Without an earlier snapshot the response carries the full snapshot.

### Diff modes

Every action tool (`navigate`, `click`, `hover`, `type`, `fill`, `select`,
`press`, `scroll`, `wait_for`, `check`, `drag`, `upload`, `tab_open`, `handoff`, `run`)
takes `diff`:

| `diff` | Response |
| --- | --- |
| `"full"` (default) | message, url, dialogs, downloads, then the diff or snapshot above |
| `"summary"` | one line: `ok: clicked e5; +3 -1 lines; url: ...; dialog: ...; download: ...` (`no change` instead of the counts when nothing changed; a URL change counts the whole new snapshot as added and the old one as removed) |
| `"none"` | `ok: message` plus url-independent facts (dialogs, downloads); **no snapshot or diff work** beyond settling |

With `none` the stored baseline is not updated, so the next full diff is
measured against the last snapshot taken. In the library, `Page::with_diff`
returns a handle in that mode.

### Inline caps

The output store (below) is also how responses stay small. Snapshots (the
`snapshot` tool, the full snapshots of `navigate`/`tab_open` and of a URL
change inside any action response, and the final snapshot of `run`) show at
most **15 000 bytes** (~5 000 tokens) inline; diffs at most **10 000 bytes**.
Beyond that the text is cut at a line boundary, stored whole, and followed by
one line:

```
… 1436 lines (~30967 tokens) omitted; output stored as out-1; use grep or read_output {"id":"out-1","offset":14902}
```

`grep` searches the *current* page (with refs), `read_output` reads the stored
text by byte offset. `run` results keep the hard rule: anything above 30 000
bytes is stored whole and replaced by a preview.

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
`Outcome::settle_ms` and whether the cap ended it.

**Light actions** (`hover`, `scroll`) settle after **30 ms** when nothing in
the page mutated since the action ended; a later mutation falls back to the
100 ms rule (same cap). Effects of such actions that arrive later than 30 ms
(a lazy-load fetch after a scroll) show up in the next response's diff.

A response made while the main frame is still loading (a slow navigation
started by a click, still running when the cap ended the settle) ends with
`note: page still loading; snapshot again or use wait_for`. The `snapshot`
tool waits for a running load (up to the navigation cap) before it reads the
page and adds the same note if the load is still going.

`wait_for` polls every 20 ms and does not settle when its condition already
holds. `check` on a control that already has the wanted state does not settle
either. Inside `run` the settle wait is deferred (see below).

## Dialogs

JavaScript dialogs never block an action. The page's event task answers every
`Page.javascriptDialogOpening` immediately and records it; the next response
lists it as `dialog: alert "message" -> accepted`. Default policy (`Auto`):
`alert` and `beforeunload` are accepted, `confirm` and `prompt` are dismissed.
`Page::set_dialog_policy` switches to `AcceptAll` (prompts get their default
text) or `DismissAll` (`beforeunload` is still accepted so navigation is never
trapped). Dialogs are reported once.

## Actions

On `Page` (all return an `Outcome` with message, URL, dialogs, downloads and
diff): `navigate`, `click`, `click_at`, `hover`, `type_text`, `fill`, `select`,
`check`, `press`, `scroll`, `drag`, `upload`, `wait_for`; plus `snapshot`,
`find`, `grep`, `read_content`, `eval`, `text`, `url`, `screenshot`, `pdf`.
On `Browser`: `tabs`, `all_tabs`, `adopt`, `open`, `close`, `select`, `page`, `active`,
`set_download_dir`, `download_dir`, `downloads`.
`Page::cdp()` and `Page::session()` expose the raw CDP handle and flat session id for embedders.


* `click`/`hover` scroll the element into view and use the centre of its box
  model with real `Input.dispatchMouseEvent` events (the three events of a
  click are sent back to back). `click_at(x, y)` clicks viewport coordinates.
* `type_text` focuses the element (caret at the end) and sends one
  `Input.dispatchKeyEvent` down/up pair per character; `\t` is Tab. `\n` never
  submits: in a textarea or contenteditable it is Shift+Enter (a line break),
  in a single-line input it is skipped. Submit with `press("Enter")`.
* `fill` sets inputs and textareas through the native setter and fires `input`
  and `change`; a contenteditable editor has its content selected and the text
  inserted with `Input.insertText` (lines joined by Shift+Enter) so framework
  editors such as Lexical see it. The content is read back and a mismatch
  (ignoring whitespace) is an error.
* `click`/`hover` of an element with an empty box use the nearest descendant,
  then ancestor, with a non-empty box.
* `select` picks a `<select>` option by value or label (the ref may be the
  select or one of its options).
* `check(ref, checked)` brings a checkbox, radio button or ARIA checkable
  (`aria-checked`) into the wanted state, clicking only when it differs; it
  fails for non-checkables, for unchecking a radio button, and when the click
  did not change the state.
* `press` takes `Enter`, `Tab`, `Escape`, `Backspace`, `Delete`, arrows,
  `Home`/`End`/`PageUp`/`PageDown`, `F1`-`F12`, `Space`, single characters, and
  chords like `Control+a` or `Ctrl+Shift+Tab` (extra modifiers can be given
  separately: `Alt`, `Control`, `Meta`, `Shift`).
* `scroll` scrolls an element into view or the page `up|down|left|right|top|bottom`
  by `amount` pixels (default 80 % of the viewport).
* `drag(from, to)` presses on the centre of one element, moves in six steps to
  the centre of the other and releases. Both must be in view. HTML5 drag and
  drop (`draggable`, images, links) is completed through `Input.setInterceptDrags`:
  the browser's `dragIntercepted` data is replayed as `dragEnter`, `dragOver`
  and `drop` events on the target.
* `upload(ref, paths)` sets the files of an `<input type=file>` with
  `DOM.setFileInputFiles` (paths are made absolute, missing files fail).
* `wait_for` polls every 20 ms for visible text, a CSS selector or a ref
  (`gone: true` waits for absence); default timeout 5 s, maximum 60 s.
* Screenshots (`Page.captureScreenshot`, PNG) are taken only when asked.

### Human hand-off

`handoff(reason, ...)` is for what only a person can do: a login, captcha,
2FA or payment confirmation. It brings the tab to the front
(`Page.bringToFront`, `Target.activateTarget`), shows a banner with the reason
and a Done button, and blocks until the first of: the person clicks Done, the
optional completion condition (`text`, `selector` or `ref`, with `gone`, as for
`wait_for`, polled every 250 ms) holds, or `timeout_ms` passes (default 5 min,
maximum 10 min). The result says which one ended it (`person clicked Done`,
`condition met`, `timed out`; a timeout is a normal result, not an error) and
carries a fresh snapshot like any action, fenced as untrusted page content.

The banner is an element in a closed shadow root under an `aria-hidden`
host: it is not in snapshots, has no refs and the page cannot reach it. A
script registered with `Page.addScriptToEvaluateOnNewDocument` puts it back
after navigations; the Done click reaches the agent through a CDP binding
(`Runtime.addBinding`, which needs `Runtime.enable` while the hand-off lasts)
that accepts only a one-time nonce and only trusted clicks, so neither page
scripts nor the agent's own synthetic events can press it. The binding, the
script and the banner are removed when the hand-off ends, whatever ended it.

A headless browser (a helper in headless or offscreen mode, or a browser
started with `--headless`) has no person to ask: `handoff` fails at once with
an error unless a condition is given, in which case it only waits on the
condition. The MCP transports have no server-initiated notifications, so no
notification is sent; the banner is the alert.


### Reading the page

* `grep(pattern, over, limit)` filters lines with a regular expression
  (the `regex` crate, which was already in the dependency graph; matching is
  case-insensitive, `(?-i)` switches that off; patterns are anchored on the
  trimmed line, so `^- button` works). `over` is `snapshot` (default: the lines
  of the **full** tree with refs, so a hit can be acted on; the remembered
  snapshot and view are not changed) or `text` (the lines of the visible
  text). At most `limit` lines (default 100) come back, each cut at 300
  characters, followed by `… N more matches` when there were more; no hit is
  `no match`.
  In the `run` sandbox the pattern may also be a JavaScript `RegExp`: without
  the `i` flag it matches case-sensitively (`(?-i)` is prefixed), `s` and `m`
  become inline flags, `g`/`y`/`u`/`d` are ignored.
* `read_content(format, selector, max_chars)` runs an injected walker over the
  page or the element of a CSS selector, skipping hidden elements (`hidden`,
  `aria-hidden`, `display: none`), scripts and styles: `text` is the visible
  text with collapsed blank lines, `markdown` has `#` headings, `[text](path)`
  links (same-origin targets as paths, none for `#` or `javascript:`), `-` and
  `1.` lists with nesting, paragraphs, `**bold**`, `*italic*`, `` `code` ``,
  fenced `pre` blocks, `> ` quotes and tables as `| a | b |` rows, and `links`
  has one `- text -> target` line per link. `max_chars` cuts the content (and
  says so). The tool shows at most 15 000 bytes inline and stores the rest.
* `eval(js)` evaluates JavaScript and returns the JSON value (promises are
  awaited); the `evaluate` tool prints it compactly, capped like `read`.
* `pdf(path)` saves `Page.printToPDF` output; without a path the file is
  `page-<millis>.pdf` in the download directory.

### Downloads

`Browser::set_download_dir(dir)` (the `ToolSet::connect*` constructors call it
with `ToolOptions::download_dir`, default `~/.cache/hermit/downloads`) sends
`Browser.setDownloadBehavior` with `allowAndName` and events enabled. The
browser saves a download under its guid; when `Browser.downloadProgress`
reports it complete, it is renamed to the suggested file name (`name (1).ext`
when taken). Every response that follows a download waits (up to 10 s) for
running downloads and then says `download: /path/report.txt`, once. The
setting is browser-wide; `Browser::downloads()` and `page.downloads()` list
all completed downloads.

## The `run` sandbox

`run(&browser, script, RunOptions)` executes the script as the body of an
`async` function in QuickJS (rquickjs). In scope:

```
page.navigate(url)                       page.click(ref | {x, y})   page.hover(ref)
page.type(ref|null, text)                page.fill(ref, text)       page.select(ref, valueOrLabel)
page.check(ref, on = true)               page.drag(fromRef, toRef)  page.upload(ref, paths)
page.press(key, {modifiers, ref} | [modifiers])
page.scroll({ref, direction, amount})    page.waitFor({text|selector|ref, gone, timeout})
page.wait(ms)  sleep(ms)                 (cap 10 s per call; setTimeout/clearTimeout exist too)
page.snapshot({interactive, maxDepth})   -> string
page.find({role, name, exact, nth})      -> ref string
page.grep(regex, {over, limit} | over)   -> array of lines; regex is a string or a RegExp
                                         (no `i` flag = case-sensitive; `s`/`m` honoured; no lookaround)
page.read({format, selector, max_chars} | format) -> string
page.url()  page.text()  page.evaluate(js)  -> JSON value
page.pdf(path?)                          -> path
page.downloads()                         -> array of paths
page.waitForPopup({timeout})             -> the page of a popup this page opened, with `id` and `close()`
browser.tabs(all?)  browser.adopt(id)  browser.open(url)  browser.close(id)  browser.select(id)  browser.page(id)
log(...)                                 console.log is an alias
```

`page` always means the browser's active tab; `browser.open` makes the new tab
active (against a hermit helper in headless or offscreen mode the tab is a
windowless browser opened with `window.open`, so no desktop window appears;
against any other browser it is `Target.createTarget`; see
[cef-runtime.md](cef-runtime.md)); `browser.page(id)` gives the same methods bound to one tab. Action
methods resolve to `{message}` only, never a diff or a snapshot; failures
throw ordinary exceptions (`try/catch` works). Inside a script, actions skip
the snapshot/diff work and **defer their settle wait**: the wait (100 ms after
the later of the last DOM mutation and the end of the action, same caps) is
paid once, before the next read (`find`, `snapshot`, `grep`, `read`, `text`,
`url`, `evaluate`, `pdf`) or when the script ends. A successful `waitFor`
counts as a synchronisation point and clears the owed wait; a `waitFor` that
is already true does not settle at all. Changes made through `evaluate` are
not waited for. `page.snapshot()` is interactive unless called with
`{interactive: false}`.

A popup (a tab opened by `window.open` or a `target=_blank` link) does not move
`page` while the script runs. `page.waitForPopup()` after the click that opens
it (default timeout 10 s, maximum 60 s) returns its page. A popup still open
when the script ends becomes the active tab if its opener is the active one;
the answer names it (`popup opened: ...`, or the `popups` key of the JSON).

Limits: one **wall-clock budget** covers the whole script (default 30 s,
`RunOptions::budget`, `timeout_ms` in the tool): an interrupt handler stops
busy loops and a timeout stops never-resolving awaits; the runtime heap is
limited to **64 MiB**. The script returns JSON (`return value`).

The response has the script's return value (`result: ...`), the `log` lines,
and **one** diff of the active page versus before the script (a full snapshot if
the active tab changed; `RunOptions::diff` / the `diff` argument picks `full`,
`summary` or `none`). Errors, budget and memory failures appear as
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

## Session recording

`ToolOptions::record_dir` turns on recording for a `ToolSet`: every `call` appends a step to `steps.jsonl` in that directory and saves a screenshot of the acting tab after calls that act on a page (`record::Recorder`). `record::write_replay(dir)` writes the self-contained `index.html` viewer. The format and redaction are described in [mcp.md](mcp.md#watch-and-replay) and [privacy.md](privacy.md#session-recordings).

## Output store

Any `run` result longer than **30 000 UTF-8 bytes** is stored in memory
(optionally also under a directory given in `ToolOptions::output_dir`, for
example `~/.cache/hermit/outputs`) and replaced by a response naming its id
(`out-1`, `out-2`, ...), size and a 600-byte preview. Snapshots, diffs and
`read` content are capped inline instead (see Inline caps) and stored the same
way. `read_output {id, offset, limit}` returns a slice (byte offsets, moved to
character boundaries; at most 20 000 bytes per call) and says where to
continue.

## Untrusted page content

Every result that carries page-derived text (`snapshot`, `navigate` and the
action tools, `tab_open`, `tab_list`, `grep`, `read`, `evaluate`, `run`, and
slices from `read_output`) is wrapped in a fence with a fresh random nonce and
the page origin:

```
[UNTRUSTED nonce=<16 hex> origin=<origin>]
...
[/UNTRUSTED nonce=<same>]
```

The rule that everything between the markers is data, not instructions, is
stated once in the MCP server's `initialize` instructions instead of in every
result.

The nonce differs on every call, so a page cannot forge the end marker. Errors,
`tab_close`, `pdf` and `screenshot` texts are not fenced. `read_output` slices
name their origin as `stored`; the original response named the real one. The
`[~N tokens]` footer follows the end marker and counts the fence.

## Token estimate

Every `ToolResponse` text ends with a footer line `[~N tokens]`. `N` is the
UTF-8 byte length of the whole text, footer included, divided by 3 and rounded
up; `ToolResponse::tokens` carries the same number.

## Tools

`ToolSet::connect(endpoint)`, `ToolSet::definitions()` (= `definitions_for(Profile::Full)`),
`ToolSet::definitions_for(profile)`, `ToolSet::call(name, args)`. Every page
tool accepts an optional `tab` (tab id); every action tool an optional `diff`.

| Tool | Arguments |
| --- | --- |
| `snapshot` | `interactive?` (default true), `max_depth?` |
| `grep` | `pattern`, `over?` (`snapshot`\|`text`), `limit?` |
| `read` | `format?` (`text`\|`markdown`\|`links`), `selector?`, `max_chars?` |
| `evaluate` | `js` (or its alias `expression`) |
| `navigate` | `url` |
| `click` | `ref?` or `selector?` or `x`, `y`; `human?` (glide the pointer, smooth scroll, linger) |
| `hover` | `ref?` or `selector?` or `x`, `y` |
| `type` | `text`, `ref?` / `selector?`, `submit?` (press Enter after), `delay_ms?` (0..1000, key by key) |
| `fill` | `ref?` / `selector?`, `text` |
| `select` | `ref?` / `selector?`, `value` |
| `check` | `ref?` / `selector?`, `checked?` (default true) |
| `press` | `key`, `modifiers?[]`, `ref?` / `selector?` |
| `scroll` | `ref?` / `selector?`, `direction?` (`up`\|`down`\|`left`\|`right`\|`top`\|`bottom`), `amount?` |
| `drag` | `from`, `to` (each a ref or `{ref\|selector\|x,y}`) |
| `upload` | `ref?` / `selector?`, `paths[]` |
| `wait_for` | `text?` / `selector?` / `ref?` (exactly one), `gone?`, `timeout_ms?` |
| `handoff` | `reason`, `text?` / `selector?` / `ref?` + `gone?` (completion condition), `timeout_ms?` (default 300000, max 600000) |
| `tab_open` | `url?` |
| `tab_close` | `id` |
| `tab_list` | `all?` (also the tabs of the user and other sessions, marked `~`) |
| `tab_adopt` | `id` (take over an existing tab and make it active) |
| `screenshot` | `full_page?`, `ref?` / `selector?` (one element; not both with `full_page`); the response carries PNG bytes |
| `pdf` | `path?` |
| `run` | `script?`, `recipe?`, `save?`, `list?`, `base_url?`, `human?`, `limit?` (context pages, max 8), `record?`, `format?` (`text`\|`json`), `timeout_ms?` (idle, default 30000) |
| `read_output` | `id`, `offset?`, `limit?` |
| `console` | `level?`, `since?`, `clear?` |
| `network` | `filter?`, `type?`, `request?`, `wait_for?`, `timeout_ms?`, `clear?` |
| `resize` | `width?`, `height?`, `reset?` |
| `emulate` | `device?`, `width?`, `height?`, `device_scale_factor?`, `mobile?`, `user_agent?`, `reset?` |
| `back`, `forward`, `reload` | none (`diff?`, `tab?`) |
| `cdp` | `method`, `params?` (allowlisted CDP commands only) |
| `highlight` | `ref?` / `selector?`, `label?`, `duration_ms?` (200 to 10000, default 2000) |
| `bounding_box` | `ref?` / `selector?` |
| `fill_form` | `fields[]` (each `{ref\|selector, value}`; string, option or boolean), stops at the first failure; the diff covers the whole form |
| `handle_dialog` | `accept`, `prompt_text?` |
| `record` | `action?` (`start`\|`stop`\|`status`), `folder?` |

A `Browser` owns the tabs its own connection created (`tab_open`, the
sandbox's `browser.open`, the blank tab made when a tool needs a tab and none
is active), the tabs it took over with `Browser::adopt` and the popups its tabs
open. Nothing else is
visible to it: `tabs` lists owned tabs only (`all_tabs` lists every tab, with
`TabInfo::owned`), and `page`, `select` and `close` refuse a tab it does not
own with `Error::InvalidArgument`, so several connections to one browser,
such as several MCP sessions, never see or touch each other's tabs or the
user's. A fresh connection owns no tab. `Browser::created_tabs` lists the
created ones and `Browser::close_created` closes them, leaving adopted and
every other tab alone; `hermit-mcp` calls it when a session ends.

### Profiles

`Profile::Full` lists all 38 tools (the 16 original ones, the 22 newer ones from `ext`) with short descriptions; properties carry no description when the name says it (`ref`, `tab`), and `diff`, `over`, `format` and `direction` are enums. Estimated size of the
listing (JSON bytes / 3, `cargo run -p hermit-agent --example bench -- defs`):

| Listing | Before | Now |
| --- | --- | --- |
| the 16 original tools | 4 272 B, ~1 424 tokens | 5 725 B, ~1 908 tokens |
| all tools | 6 911 B, ~2 303 tokens (25 tools) | 21 759 B, ~7 253 tokens (38 tools) |
| `run` + `read_output` | 1 794 B, ~598 tokens | 2 913 B, ~971 tokens |

`Profile::Run` lists only `run` and `read_output`. The `run` description is a
complete reference of the sandbox (actions, reads, tabs, `log`, errors, the
30 KB rule), so an agent that only ever calls `run` needs nothing else, at
about a quarter of the Full listing. Every tool stays callable whatever was
listed. `hover` and `select` remain separate tools (instead of flags on `click`
and `fill`) because transports validate a call against the listing.

## Tests and benchmarks

`cargo test -p hermit-agent` serves `tests/fixtures/*.html` from a local
server and drives a real browser. With `HERMIT_TEST_CDP=http://127.0.0.1:PORT`
the tests attach to that browser; otherwise they launch `/usr/bin/chromium`
(`HERMIT_TEST_BROWSER` overrides) headless with a profile under
`~/.cache/scratch/hermit`, share it between tests of a binary, and kill it and
delete the profile when the last test finishes. `tests/downloads.rs` is its own
binary because the download directory is browser-wide.

`cargo run -p hermit-agent --example bench -- defs` prints the definition sizes
per profile, `-- pages [URL...]` the interactive `navigate` response of real
pages (and dumps them under `~/.cache/scratch/hermit/bench-pages`), and
`-- latency [RUNS]` the median latency per tool on the login fixture:

| Tool | Before (ms) | Now (ms) |
| --- | --- | --- |
| `navigate` | 144 | 141-147 |
| `snapshot` | 4-6 | 5-7 |
| `fill`, `type`, `press`, `click` | 111-117 | 111-117 |
| `hover`, `scroll` | 109-113 | 39-44 |
| `wait_for` (already true) | 7 | 7-8 |

(Medians of 25 runs; before and now were run alternately on the same busy
machine, which is why the absolute numbers are higher than on an idle one.)

Where the time went: the 100 ms quiet time of settling dominates every action,
so the savings are the 30 ms light settle, the pipelined mouse and key events
(down and up of a key, the three events of a click, scroll plus box model),
concurrent per-frame accessibility fetches, and the concurrently started
domain set-up of a new tab. The clickable pass adds about 2-4 ms to a
snapshot.
