# hermit-mcp

`hermit-mcp` serves the [`hermit-agent`](agent.md) tools over the Model
Context Protocol. It holds no browser logic: it parses arguments, speaks
JSON-RPC, and delegates `tools/list` to `ToolSet::definitions()` and
`tools/call` to `ToolSet::call()`.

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
hermit-mcp [--http [PORT]] [--cdp ENDPOINT | --mode headless|window --profile DIR --helper PATH]
```

| Flag | Meaning |
| --- | --- |
| *(none)* | stdio transport: one JSON-RPC message per line on stdin/stdout. Logs go to stderr only. |
| `--http [PORT]` | Streamable-HTTP style endpoint `POST http://127.0.0.1:PORT/mcp`. Default port 8808; port 0 picks a free one. The chosen address is printed to stderr as `hermit-mcp: listening on http://127.0.0.1:PORT/mcp`. |
| `--cdp ENDPOINT` | Attach to an existing browser: `http://127.0.0.1:PORT` or a `ws://` URL. Starts nothing and never stops that browser. |
| `--mode headless\|window` | Presentation of the helper (default `headless`). Ignored with `--cdp`. |
| `--profile DIR` | Profile directory of the helper (default `~/.cache/hermit/profiles/default`). Ignored with `--cdp`. |
| `--helper PATH` | The `hermit` helper binary. Default: `$HERMIT_HELPER`, next to the executable, then `PATH`. Ignored with `--cdp`. |

### Browser lifecycle

Without `--cdp` the server starts the `hermit` helper through
`hermit_engine::launcher::Helper::spawn` (the crate depends on `hermit-engine`
with `default-features = false`, so `hermit-mcp` does not link libcef) and
connects to the CDP endpoint the helper reports.

The helper is started **lazily, on the first `tools/call`**. `initialize`,
`ping` and `tools/list` need no browser and answer immediately; a client that
only lists tools never pays for a browser. If starting or connecting fails, the
call returns an `isError` result and the next call tries again.

The helper is shut down (and killed if it does not exit in time) when stdin
reaches end of file, when SIGINT or SIGTERM arrives, or when the HTTP server
stops. With `--cdp` nothing is started and nothing is stopped.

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
body for notifications. There are no sessions and no server-sent events, so
`GET /mcp` answers `405`. Only `Content-Length` bodies are accepted (up to 16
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

Tool results: the response text is one `text` content block (ending in the
`[~N tokens]` footer); `screenshot` adds an `image` block (`image/png`,
base64). Failures of the tool itself (bad ref, timeout, browser unreachable)
are results with `isError: true`, not JSON-RPC errors.

## Tools

Exactly the tools of `hermit-agent`; see [agent.md](agent.md) for their
behaviour. Every page tool also takes an optional `tab`.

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
| `wait_for` | `text?` / `selector?` / `ref?`, `gone?`, `timeout_ms?` |
| `tab_open` | `url?` |
| `tab_close` | `id` |
| `tab_list` | none |
| `screenshot` | `full_page?` |
| `run` | `script`, `timeout_ms?` (a whole task in one call) |
| `read_output` | `id`, `offset?`, `limit?` |

## Client configuration

stdio (Claude Desktop / Claude Code style `mcpServers`):

```json
{
  "mcpServers": {
    "hermit": {
      "command": "/path/to/hermit/build/debug/hermit-mcp",
      "args": ["--helper", "/path/to/hermit/build/debug/hermit"]
    }
  }
}
```

Attach to a Chrome you started with `--remote-debugging-port=9222`:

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

HTTP: start `hermit-mcp --http 8808`, then point the client at the URL:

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

## Benchmark: batching a login

`make bench-login` builds the workspace and runs
`crates/hermit-mcp/examples/login_bench.rs`. For each of 3 runs it starts a
local fixture server (`tests/fixtures/login.html`: username, password, submit;
a successful login replaces the form with `Welcome, alice`) and a fresh
`hermit-mcp` with the real headless helper, then does the same task twice from
a blank page:

* **A**: one `run` call whose script navigates, fills both fields, clicks
  submit, waits for the welcome heading and returns its text.
* **B**: one call per action, as an agent without batching would: `navigate`
  (whose response already contains the full snapshot, so no separate
  `snapshot` is needed), `fill`, `fill`, `click`.

A `tab_list` call first starts the lazily launched helper, so start-up time is
not measured. Both modes are verified, outside the measurement, by a snapshot
showing `Welcome, alice`. Tokens use the tool layer's estimate, bytes / 3
rounded up: *in* is the tool name plus serialized arguments of each call,
*out* the response texts. The table is printed and written to
`~/.cache/scratch/hermit/login-bench.txt`; values are the median of the 3 runs.

Result on the development machine (debug build):

```
mode                      calls   wall_ms   in_tokens   out_tokens  total_tokens
A: one run call               1       270         161           44           205
B: step by step               4       463          45          342           387
```

Batching saves calls, about 47 % of the tokens (the step-by-step responses
repeat page structure; the script travels once) and about 42 % of the wall
time: inside a script actions skip the snapshot/diff work and the settle wait
(100 ms of page quiet) is paid once per read instead of after every action
(see [agent.md](agent.md)). Before that change the script took ~716 ms against
~457 ms for the four separate calls. The two modes are each timed on a loaded
development machine, so absolute values vary between runs.

## Tests

`cargo test -p hermit-mcp` runs unit tests (JSON-RPC handling, argument
parsing, HTTP parsing and guards, stdio framing, base64) and integration
tests that spawn the real binary:

* `tests/stdio.rs`: `initialize`, `tools/list` and a single `run` call that
  completes the login and returns `Welcome, alice`, once attached with
  `--cdp` to a headless `/usr/bin/chromium` started by the test
  (`HERMIT_TEST_BROWSER` overrides), once with the real hermit helper
  (`build/debug/hermit`, or `$HERMIT_HELPER`; `make test` builds it first);
  plus a screenshot, a tool error, and a browser that cannot be reached.
* `tests/http.rs`: `initialize` and `tools/list` over `POST /mcp`, the
  loopback guards and routing.

Profiles live under `~/.cache/scratch/hermit` and are removed afterwards.
