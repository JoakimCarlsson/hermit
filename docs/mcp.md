# hermit-mcp

`hermit-mcp` serves the [`hermit-agent`](agent.md) tools over the Model
Context Protocol. It holds no browser logic: it parses arguments, speaks
JSON-RPC, and delegates `tools/list` to `ToolSet::definitions_for(profile)` and
`tools/call` to `ToolSet::call()`. New agent tools and options therefore show
up here without changes.

## Why hand-written JSON-RPC and not `rmcp`

The server needs five methods (`initialize`, `notifications/initialized`,
`ping`, `tools/list`, `tools/call`) and a transport each for stdio and HTTP.
That is a few hundred lines over `serde_json` and `tokio`, which the workspace
already depends on. The tool schemas already come from `ToolSet`, so the SDK's
schema and macro machinery would go unused, while its dependency tree (and a
second HTTP stack for the HTTP transport) would be a large addition to a
binary that is meant to stay small. If hermit later needs resources, prompts,
sampling or server-sent events, switching to `rmcp` is a contained change in
`rpc.rs`.

## Running

```
hermit-mcp [--http [PORT]] [--tools full|run] [--download-dir DIR] [--record DIR]
           [--cdp ENDPOINT | --mode headless|window --profile DIR --helper PATH
            --allow-vendor-services --net-log FILE --no-adblock --adblock-list FILE]
```

| Flag | Meaning |
| --- | --- |
| *(none)* | stdio transport: one JSON-RPC message per line on stdin/stdout. Logs go to stderr only. |
| `--http [PORT]` | Streamable-HTTP style endpoint `POST http://127.0.0.1:PORT/mcp`. Default port 8808; port 0 picks a free one. The chosen address is printed to stderr as `hermit-mcp: listening on http://127.0.0.1:PORT/mcp`. |
| `--tools full\|run` | The tool profile `tools/list` answers with (default `full`). `full` lists every tool; `run` lists only `run` and `read_output`, with a complete reference of the sandbox in the `run` description, a single-tool surface for clients that pay for every listed definition. Every tool stays callable under either profile. See [Tool profiles](#tool-profiles). |
| `--download-dir DIR` | Where downloads and PDFs are saved (default `~/.cache/hermit/downloads`). Applies to the helper and to `--cdp`. |
| `--record DIR` | Record every session into `DIR/<session-id>/` (default: off). See [Watch and replay](#watch-and-replay). |
| `--cdp ENDPOINT` | Attach to an existing browser: `http://127.0.0.1:PORT` or a `ws://` URL. Starts nothing and never stops that browser. |
| `--mode headless\|window` | Presentation of the helper (default `headless`). Ignored with `--cdp`. |
| `--profile DIR` | Profile directory of the helper (default `~/.cache/hermit/profiles/default`). Ignored with `--cdp`. |
| `--helper PATH` | The `hermit` helper binary. Default: `$HERMIT_HELPER`, next to the executable, then `PATH`. Ignored with `--cdp`. |
| `--allow-vendor-services` | Keep Chromium's vendor background services enabled; by default the helper contacts no host but the pages' own. See [privacy.md](privacy.md). Ignored with `--cdp`. |
| `--net-log FILE` | Write Chromium's network log (JSON) to `FILE`, to check what a session contacts. Ignored with `--cdp`. |
| `--no-adblock` | Turn the helper's built-in ad and tracker blocker off. It is on by default: it cancels requests that EasyList, EasyPrivacy and uBlock Origin's lists block, hides leftover ad containers and downloads those lists in the background; see [adblock.md](adblock.md) and, for the one network contact it adds, [privacy.md](privacy.md). Ignored with `--cdp`. |
| `--adblock-list FILE` | Use this filter list file (Adblock Plus / uBlock Origin syntax) instead of the downloaded lists; repeatable. Nothing is downloaded then. Ignored with `--cdp`. |

### Browser lifecycle

Without `--cdp` the server starts the `hermit` helper through
`hermit_engine::launcher::Helper::spawn` (the crate depends on `hermit-engine`
with `default-features = false`, so `hermit-mcp` does not link libcef) and
connects to the CDP endpoint the helper reports.

The helper is started **lazily, on the first `tools/call`**. `initialize`,
`ping` and `tools/list` need no browser and answer immediately; a client that
only lists tools never pays for a browser. If starting or connecting fails, the
call returns an `isError` result and the next call tries again.

On exit (stdin reaches end of file, SIGINT or SIGTERM arrives, or the HTTP
server stops) the server first **closes the tabs it opened**: those made by
`tab_open`, by `browser.open` in a `run` script, the blank tab made when a
browser had none, and the popups those tabs opened. Then it shuts the helper
down (and kills it if it does not exit in time). Other tabs are never closed:
with `--cdp` the tabs that were already open in your browser, tabs adopted with
`tab_adopt` and the popups of adopted tabs stay as they were, and the browser
keeps running.

### Sessions and tabs

Every session owns its tabs. Several agents can work in one browser at once, as
HTTP sessions of one server or as several `hermit-mcp --cdp` processes
attached to the same browser, without seeing or touching each other's tabs or
the tabs of the user:

* A session owns the tabs it opens (`tab_open`, `browser.open`, the blank tab
  made when a tool needs one). It starts with none: the tabs that already exist
  in an attached browser belong to nobody.
* `tab_list` shows the session's own tabs. `tab_list` with `all: true` also
  shows every other tab, marked `~`.
* A tool given a `tab` the session does not own, and `tab_close` of one,
  fail with an error naming `tab_adopt`.
* A tab that a page of the session opens itself (a popup, a `target=_blank`
  link) belongs to the session too. The answer of the call says
  `popup opened: tab <id>, from tab <id>`, and the popup becomes the active tab
  when its opener was. When it closes, its opener is active again and the next
  answer says `popup closed: ...`. While a `run` script works, popups stay in
  the background; `page.waitForPopup()` gives the script the popup's page.
* `tab_adopt` (`browser.adopt(id)` in `run`) takes over an existing tab, for
  instance the logged-in tab of your own browser, and makes it active. An
  adopted tab is never closed by hermit. Tabs it had opened before are not
  taken over with it.
* When a session ends, the tabs it opened are closed. For stdio that is the end
  of the process. Over HTTP, `initialize` without an `Mcp-Session-Id` header
  returns a new id in that header; send it with every later request to work in
  that session's own browser connection and tabs, and `DELETE /mcp` with the
  header to end it (its tabs close; an unknown id answers `404`). Requests
  without the header share one default session, as stdio does; sessions that
  are never deleted close their tabs when the server stops.

### Watch and replay

`--record DIR` turns on session recording, off by default. Every session (the
stdio process, or each HTTP session id; the shared default HTTP session counts
as one) writes to its own `DIR/<session-id>/`:

* `steps.jsonl`: one JSON line per tool call, with `seq`, `ts` (UTC),
  `tool`, `args`, `ms`, `ok`, `result` (the first 4096 bytes of the result or
  error text), `url` and `title` of the acting tab after the call, and
  `screenshot`.
* `NNNN.png`: the acting tab after every call that acts on a page, `tab_open`
  and `handoff` included, and the image of a `screenshot` call; `tab_list`,
  `tab_close`, `tab_adopt`, `pdf` and `read_output` take none.

Recording is done once, in `ToolSet::call`, for every tool; the library option
is `ToolOptions::record_dir` (the session directory itself). A recording
failure is logged on stderr and never fails the call. Secrets are redacted,
see [privacy.md](privacy.md#session-recordings).

`hermit-mcp replay DIR/<session-id>` writes `index.html` next to the steps and
prints its path. The page is self-contained (inline CSS and JS, the steps
embedded as data, screenshots by relative path, no network) and works from
`file://`: a step list with timings, the arguments, result and screenshot of
the selected step, and `j`/`k`, the arrow keys, `Home` and `End` to move. To
watch a session live, run `replay` again and refresh the page.

### Transports

**stdio.** Newline-delimited JSON-RPC; messages must not contain raw newlines
(JSON never does). `tools/call` requests (and batches) execute strictly one
at a time in arrival order, and their replies are written in that order, so a
client may pipeline `navigate` and the actions that depend on its refs.
`initialize`, `ping` and `tools/list` are answered at once, even while a tool
runs. The process exits when stdin closes, after the replies in flight have
been written.

**HTTP.** Tool calls are serialized behind one lock, first come, first served,
whichever connection they arrive on. Otherwise stateless: every `POST /mcp`
carries one JSON-RPC message (or a
batch) and receives one `application/json` reply, or `202 Accepted` with no
body for notifications. An `initialize` without an `Mcp-Session-Id` header
opens a session, and its reply carries the id in that header; see
[Sessions and tabs](#sessions-and-tabs). There are no server-sent events, so
`GET /mcp` answers `405` (`Allow: POST, DELETE`). Only `Content-Length` bodies are accepted (up to 16
MiB). The listener binds `127.0.0.1` only, and, to block DNS-rebinding
attacks from web pages, a request is refused with `403` unless its `Host`
header names `localhost`, `127.0.0.1` or `[::1]` and any `Origin` header is an
http(s) origin of such a host. There is no authentication: anything on the
machine that can reach the port can drive the browser.

### Protocol

Protocol revisions `2025-06-18`, `2025-03-26` and `2024-11-05` are accepted;
`initialize` echoes the client's revision when supported and answers
`2025-06-18` otherwise. The only capability is `tools` (`listChanged: false`).
Unknown methods return `-32601`, malformed JSON `-32700`, bad shapes `-32600`,
and an unknown tool or malformed `tools/call` parameters `-32602`.

Tool results: the response text is one `text` content block (page-derived text
fenced by `[UNTRUSTED ...]` markers, see agent.md, and ending in the
`[~N tokens]` footer); `screenshot` adds an `image` block (`image/png`,
base64). Failures of the tool itself (bad ref, timeout, browser unreachable)
are results with `isError: true`, not JSON-RPC errors.

## Tools

Exactly the tools of `hermit-agent`; see [agent.md](agent.md) for their
behaviour. Every page tool also takes an optional `tab`, and every action tool
takes `diff` (`full`, `summary` or `none`).

| Tool | Arguments |
| --- | --- |
| `snapshot` | `interactive?` (default true), `max_depth?` |
| `grep` | `pattern`, `over?` (`snapshot` or `text`), `limit?` |
| `read` | `format?` (`text`, `markdown`, `links`), `selector?`, `max_chars?` |
| `evaluate` | `js` (or `expression`) |
| `navigate` | `url` |
| `click` | `ref` / `selector`, or `x` and `y`; `human?` |
| `hover` | `ref` / `selector`, or `x` and `y` |
| `type` | `text`, `ref?` / `selector?`, `submit?`, `delay_ms?` |
| `fill` | `ref` / `selector`, `text` |
| `select` | `ref` / `selector`, `value` |
| `check` | `ref` / `selector`, `checked?` |
| `press` | `key`, `modifiers?[]`, `ref?` / `selector?` |
| `scroll` | `ref?` / `selector?`, `direction?`, `amount?` |
| `drag` | `from`, `to` |
| `upload` | `ref` / `selector`, `paths[]` |
| `wait_for` | `text?` / `selector?` / `ref?`, `gone?`, `timeout_ms?` |
| `handoff` | `reason`, `text?` / `selector?` / `ref?`, `gone?`, `timeout_ms?` (ask a person; see [agent.md](agent.md#human-hand-off)) |
| `tab_open` | `url?` |
| `tab_close` | `id` |
| `tab_list` | `all?` |
| `tab_adopt` | `id` |
| `screenshot` | `full_page?`, `ref?` / `selector?` |
| `pdf` | `path?` |
| `run` | `script`, `recipe?`, `save?`, `list?`, `base_url?`, `human?`, `limit?`, `record?`, `format?`, `timeout_ms?` (a whole task in one call) |
| `read_output` | `id`, `offset?`, `limit?` |
| `console` | `level?`, `since?`, `clear?` |
| `network` | `filter?`, `type?`, `request?`, `wait_for?`, `timeout_ms?`, `clear?` |
| `resize` | `width?`, `height?`, `reset?` |
| `emulate` | `device?`, `width?`, `height?`, `device_scale_factor?`, `mobile?`, `user_agent?`, `reset?` |
| `back`, `forward`, `reload` | none |
| `cdp` | `method`, `params?` |
| `highlight` | `ref?` / `selector?`, `label?`, `duration_ms?` |
| `bounding_box` | `ref?` / `selector?` |
| `fill_form` | `fields[]` |
| `handle_dialog` | `accept`, `prompt_text?` |
| `record` | `action?`, `folder?` |

### Tool profiles

`--tools full` (the default) lists all 38 tools; `--tools run` lists
`run` and `read_output` only. The sizes of the two `tools/list` results are in
the [benchmark](#benchmark). A model that works through `run` scripts needs
nothing else: every tool is also a method of `page` in the sandbox, and the
`run` description documents all of them. Calling a tool that the profile did
not list still works.

## Client configuration

Replace `/path/to/hermit/build/debug` with the directory holding the
`hermit-mcp` and `hermit` binaries (`make build`, or an installed copy). The
helper is found next to the `hermit-mcp` executable, so `--helper` is only
needed when they are apart. Add `--tools run` to any `args` list below for the
single-tool surface, and `--mode window` to watch the browser.

**Claude Code**

```
claude mcp add hermit -- /path/to/hermit/build/debug/hermit-mcp
```

or a project `.mcp.json`:

```json
{
  "mcpServers": {
    "hermit": {
      "command": "/path/to/hermit/build/debug/hermit-mcp",
      "args": []
    }
  }
}
```

**Claude Desktop** (`claude_desktop_config.json`)

```json
{
  "mcpServers": {
    "hermit": {
      "command": "/path/to/hermit/build/debug/hermit-mcp",
      "args": ["--tools", "run"]
    }
  }
}
```

**Cursor** (`~/.cursor/mcp.json` or `.cursor/mcp.json`)

```json
{
  "mcpServers": {
    "hermit": {
      "command": "/path/to/hermit/build/debug/hermit-mcp",
      "args": []
    }
  }
}
```

**VS Code** (`.vscode/mcp.json`)

```json
{
  "servers": {
    "hermit": {
      "type": "stdio",
      "command": "/path/to/hermit/build/debug/hermit-mcp",
      "args": []
    }
  }
}
```

**Codex CLI** (`~/.codex/config.toml`)

```toml
[mcp_servers.hermit]
command = "/path/to/hermit/build/debug/hermit-mcp"
args = []
```

**Gemini CLI** (`~/.gemini/settings.json`)

```json
{
  "mcpServers": {
    "hermit": {
      "command": "/path/to/hermit/build/debug/hermit-mcp",
      "args": []
    }
  }
}
```

**Attach to a browser you started** with `--remote-debugging-port=9222`; the
server opens its own tabs and closes only those on exit:

```json
{
  "mcpServers": {
    "hermit": {
      "command": "/path/to/hermit/build/debug/hermit-mcp",
      "args": ["--cdp", "http://127.0.0.1:9222"]
    }
  }
}
```

**HTTP**: start `hermit-mcp --http 8808`, then point a client that supports
Streamable HTTP at the URL, for example
`claude mcp add --transport http hermit http://127.0.0.1:8808/mcp`, or in a
config file:

```json
{
  "mcpServers": {
    "hermit": { "type": "http", "url": "http://127.0.0.1:8808/mcp" }
  }
}
```

Quick check by hand:

```
curl -s http://127.0.0.1:8808/mcp -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
```

## Benchmark

`make bench` builds the workspace and runs
`crates/hermit-mcp/examples/login_bench.rs` (`make bench-login` is an alias).
For each of 3 runs it starts a local fixture server and a fresh `hermit-mcp`
with the real headless helper and a fresh profile, then measures through MCP
over stdio. Tokens use the tool layer's estimate, bytes / 3 rounded up. Every
value is the median of the 3 runs; the table is printed and written to
`~/.cache/scratch/hermit/bench.txt`.

* **Login task** (`tests/fixtures/login.html`: username, password, submit; a
  successful login replaces the form with `Welcome, alice`), from a blank page:
  **A** one `run` call whose script navigates, fills both fields, clicks submit,
  waits for the welcome heading and returns its text; **B** one call per action
  (`navigate`, `fill`, `fill`, `click`) with the default diffs; **C** one call
  per action with `diff: "none"`, which needs a `snapshot` for the refs and a
  `grep` to confirm the result; **R** the saved recipe of A, run by name.
  *in* tokens are the tool name plus serialized arguments of each call, *out*
  the response texts; every mode is verified outside the measurement.
* **Order task** (`order.html`: text fields, a select, a checkbox, a radio
  group and a file upload; submitting opens `receipt.html` in a second tab):
  **A** one `run` call, **B** one call per action, **C** `fill_form` for the
  fields with `diff: "none"`, **R** a saved recipe. The end state (the receipt
  text) is asserted outside the measured window. The upload file is a copy of
  `note.txt` in the scratch directory, the one place all three servers under
  comparison may read.
* **Tool definitions**: the size of the whole `tools/list` result under
  `--tools full` and `--tools run`, split into the original 16 tools and the
  newer 22, and the eight largest definitions of `--tools full` with their
  share.
* **Newer tools**: one call each of `console`, `network` (list, a status
  filter, one request), `back`, `reload`, `forward`, `emulate` and a click on a
  download link, on local fixtures.
* **Session recording**: login B with the `record` tool off and on, and the
  cost of `record` start and stop. The recorded steps are asserted outside the
  measurement.
* **Live pages**: `navigate`, `grep` of one link (`login` on Hacker News,
  `Cargo` on the Wikipedia article) and `read` as markdown, response tokens
  and wall milliseconds, from a blank page. Responses are capped inline (see
  [agent.md](agent.md#inline-caps)), which is why `navigate` and `read` stop
  near 5 000 tokens. When the two sites cannot be reached the section is
  replaced by a note and the rest still runs.
* **Cold start**: from spawning `hermit-mcp` with a fresh profile to the first
  tool result (`tab_list`), including `initialize` and starting the helper.
* **Comparison**: the login steps, the order task, the newer tools that have
  an equivalent, the definitions and the live pages through playwright-mcp and
  chrome-devtools-mcp (started with `npx`), with the same token estimate.

Every optional section runs under a guard: when one fails it prints a note
and the rest still runs, and a baseline that cannot start is printed as
`skipped` with the reason.

Result on the development machine, 2026-12-21 (debug build, busy machine, live
pages of that day):

```
login task (local fixture)
mode                          calls   wall_ms   in_tokens   out_tokens  total_tokens
A: one run call                   1       505         161           78           239
B: step by step                   4       451          45          299           344
C: step by step, diff none        6       454          77          329           406
R: saved recipe                   1       454           9           89            98

order task (local fixture: text fields, select, checkbox, radio, upload, receipt in a second tab)
mode                          calls   wall_ms   in_tokens   out_tokens  total_tokens
A: one run call                   1      1071         355          112           467
B: step by step                  10      1056         141          825           966
C: fill_form, diff none           8       644         182          594           776
R: saved recipe                   1      1050           9          107           116

tool definitions (tools/list result, tokens = bytes / 3)
profile                       tools  bytes    tokens
--tools full                     38  21769      7257
--tools run                       2   2923       975
  the original tools of it       16   5708      1903
  the newer tools of it          22  16012      5338

largest tool definitions of --tools full (each tool's own JSON)
tool                          bytes    tokens   share
network                        2514       838   11.6%
cdp                            1685       562    7.8%
emulate                        1659       553    7.6%
console                        1300       434    6.0%
record                         1141       381    5.3%
fill_form                       961       321    4.4%
run                             905       302    4.2%
highlight                       761       254    3.5%

newer tools, one call each (local fixtures; tokens of the answer, wall ms)
tool                          calls   wall_ms   in_tokens   out_tokens  total_tokens
console, all levels               1         2           3          253           256
console, level error              1         1           8          149           157
network, list                     1         1           3          127           130
network, filter 4xx               1         0           8           69            77
network, one request              1         0           7          328           335
back                              1       129           2          329           331
reload                            1       135           3           57            60
forward                           1       125           3           96            99
emulate, device iphone-se         1        10          10          197           207
emulate, reset                    1         2           7           34            41
click on a download link          1       210           8           72            80

session recording (login B with the record tool off and on)
case                          calls   wall_ms   in_tokens   out_tokens  total_tokens
login B, recording off            4       452          45          299           344
login B, recording on             4       806          45          299           344
record start + stop               2         2          42          789           831

live pages (tokens of the response, wall ms)
page                       nav_tok  nav_ms  grep_tok grep_ms  read_tok read_ms
news.ycombinator.com          3419    1245        48      39      5055       6
en.wikipedia.org Rust         5123    1735       325     579      5054      34

helper cold start to first tool result (fresh profile): 151 ms
```

The comparison tables of the same run are in the [README](../README.md#benchmark).
A release build run the same day gave identical token columns; its wall
milliseconds were lower where hermit works (order B 1000, login recording on
765, Wikipedia `navigate` 1072, helper cold start 141 ms).

Reading the table: batching saves calls and tokens. The login as one `run`
call costs 239 tokens against 344 step by step, and the 10-step order form
467 against 966; a saved recipe replays either for about 100 tokens because
only its name travels. `fill_form` cuts the order task from 10 calls to 8 and
966 tokens to 776. The definitions grew: `--tools full` went from 2307 to 7257
tokens (38 tools instead of 25), because the newer tools carry rich schemas,
and `network`, `cdp` and `emulate` alone are 27% of it; `--tools run` is 975
tokens, about an eighth of the full listing. Recording does not change tokens
and added about 350 ms to the four login calls here (screenshot per step).
Live-page times are dominated by the page itself (navigation waits for the
load event, then settles). The machine was loaded and the pages change, so
absolute values vary between runs.

## Tests

`cargo test -p hermit-mcp` runs unit tests (JSON-RPC handling, argument
parsing, HTTP parsing and guards, stdio framing, base64) and integration
tests that spawn the real binary:

* `tests/stdio.rs`: `initialize`, `tools/list` and a single `run` call that
  completes the login and returns `Welcome, alice`, once attached with
  `--cdp` to a headless `/usr/bin/chromium` started by the test
  (`HERMIT_TEST_BROWSER` overrides), once with the real hermit helper
  (`build/debug/hermit`, or `$HERMIT_HELPER`; `make test` builds it first);
  plus a screenshot, a tool error, a browser that cannot be reached, pipelined
  calls and the `--tools` listings.
* `tests/sweep.rs`: a correctness sweep of every one of the 38 tools through
  MCP with the real helper on `tests/fixtures/sweep.html`, `tools.html` and
  `tools2.html`: actions by ref, selector and coordinates, `fill_form`,
  `back`/`forward`/`reload` history, `console`, `network`, `resize`, `emulate`,
  `cdp`, `highlight`, `bounding_box`, `handle_dialog`, `record`, `handoff`,
  `wait_for`, `grep`, `read`, `evaluate`, `screenshot`, `pdf`, downloads, tabs,
  `run` (options, recipes, every sandbox page, network and context function),
  `read_output`, the three diff modes, inline caps with their overflow ids,
  error paths, and a slow page held open by a gate that is still loading.
* Recording and replay are tested in `hermit-agent` (`tests/record.rs`): the
  files of a short session, password redaction, recording off, a failing
  recording directory and the replay page.
* `tests/hygiene.rs`: tabs opened through a server are closed when it exits,
  and tabs it did not open survive.
* `tests/http.rs` (`http_sessions_own_separate_tabs`): two HTTP sessions do not
  see or touch each other's tabs or the browser's own, adopting works, and
  `DELETE /mcp` closes only the tabs the session opened.
* `tests/http.rs`: `initialize` and `tools/list` over `POST /mcp`, the
  loopback guards and routing.

Profiles live under `~/.cache/scratch/hermit` and are removed afterwards.
