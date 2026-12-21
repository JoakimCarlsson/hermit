# hermit

A Chromium-based browser stack in Rust for AI agents. It drives an unmodified CEF runtime over CDP.

## Ways to use it
- **Rust library**: depend on `hermit-engine` and `hermit-agent`.
- **MCP**: run `hermit-mcp` to expose the browser tools over MCP (stdio, or HTTP on `127.0.0.1` with `--http`). It starts the `hermit` helper itself, or attaches to any browser with `--cdp`; `--tools run` lists a single `run` tool instead of all 25. `--record DIR` writes each session's steps and screenshots to `DIR/<session-id>/` (off by default, secrets redacted) and `hermit-mcp replay DIR/<session-id>` turns them into a local `index.html` viewer ([privacy](docs/privacy.md#session-recordings)). Copy-paste configuration for common MCP clients is in [docs/mcp.md](docs/mcp.md).
- **Helper process**: run the `hermit` binary as a separate browser process. By default it contacts no host but the pages' own ([docs/privacy.md](docs/privacy.md)).

## Crates
- `hermit-engine`: engine host and the `hermit` helper binary embedding CEF.
- `hermit-agent`: CDP-only agent layer: snapshots, refs, diffs, settle, actions, run sandbox.
- `hermit-mcp`: MCP server over the agent tools.

## Make targets
- `make fmt`: format the workspace.
- `make lint`: check formatting and run clippy with warnings denied.
- `make test`: build the workspace (including the helper) and run all tests.
- `make build`: build the workspace into `build/`.
- `make bench`: benchmark through MCP with the real helper: a login as one `run` call and step by step, tool-definition size per profile, live pages, cold start, and the same tasks through playwright-mcp and chrome-devtools-mcp (started with `npx`) for comparison (`make bench-login` is an alias).
- `make cef`: fetch the pinned CEF runtime (a no-op when present).
- `make bundle`: on macOS, wrap the built helper into `hermit.app` (`make build` does it for debug builds; `PROFILE=release` for release builds).

hermit runs on Linux, macOS and Windows; platform notes are in [docs/cef-runtime.md](docs/cef-runtime.md#macos-and-windows).

## Benchmark
`make bench` (median of 3 runs, headless helper, debug build; tokens are bytes / 3):

```
login task (local fixture)
mode                          calls   wall_ms   in_tokens   out_tokens  total_tokens
A: one run call                   1       284         161           78           239
B: step by step                   4       434          45          290           335
C: step by step, diff none        6       450          77          320           397

tool definitions (tools/list result, tokens = bytes / 3)
profile                       bytes    tokens
--tools full                   6921      2307
--tools run                    1804       602

live pages (tokens of the response, wall ms)
page                       nav_tok  nav_ms  grep_tok grep_ms  read_tok read_ms
news.ycombinator.com          3589    1066        48      36      5058       6
en.wikipedia.org Rust         5103    1623       325     511      5054      32

helper cold start to first tool result (fresh profile): 137 ms

comparison with other browser MCP servers (same steps, tokens = bytes / 3 for all)
login step by step
server                        calls   wall_ms   in_tokens   out_tokens  total_tokens
hermit (B)                        4       434          45          290           335
hermit (A, one run call)          1       284         161           78           239
playwright-mcp 0.0.88             6       601          71          472           543
chrome-devtools-mcp 1.17.0        6       813          81          302           383

tool definitions
server                        bytes    tokens
hermit --tools full            6921      2307
hermit --tools run             1804       602
playwright-mcp 0.0.88         21867      7289
chrome-devtools-mcp 1.17.0    38302     12768

live pages: navigate, then a full snapshot (tokens of the response, wall ms)
page                    server                        nav_tok  nav_ms  snap_tok snap_ms
news.ycombinator.com    hermit                           3589    1066      3559      33
                        playwright-mcp 0.0.88              80     890     14835      25
                        chrome-devtools-mcp 1.17.0         41     950      8067      37
en.wikipedia.org Rust   hermit                           5103    1623      5075     537
                        playwright-mcp 0.0.88             108     642    167984     215
                        chrome-devtools-mcp 1.17.0         69     569    156453     437
```

Details in [docs/mcp.md](docs/mcp.md#benchmark).

## Docs
See [docs/README.md](docs/README.md):
[cef-runtime](docs/cef-runtime.md), [wire-protocol](docs/wire-protocol.md), [privacy](docs/privacy.md), [agent](docs/agent.md), [mcp](docs/mcp.md).
