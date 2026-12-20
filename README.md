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
- `make bench`: benchmark through MCP with the real helper: a login as one `run` call and step by step, tool-definition size per profile, live pages, cold start (`make bench-login` is an alias).
- `make cef`: fetch the pinned CEF runtime (a no-op when present).

## Benchmark
`make bench` (median of 3 runs, headless helper, debug build; tokens are bytes / 3):

```
login task (local fixture)
mode                          calls   wall_ms   in_tokens   out_tokens  total_tokens
A: one run call                   1       357         161           44           205
B: step by step                   4       481          45          351           396
C: step by step, diff none        6       489          77          117           194

tool definitions (tools/list result, tokens = bytes / 3)
profile                       bytes    tokens
--tools full                   6921      2307
--tools run                    1804       601

live pages (tokens of the response, wall ms)
page                       nav_tok  nav_ms  grep_tok grep_ms  read_tok read_ms
news.ycombinator.com          3600    1108        13      52      5039       5
en.wikipedia.org Rust         5090    1424       291     743      5020      34

helper cold start to first tool result (fresh profile): 137 ms
```

Details in [docs/mcp.md](docs/mcp.md#benchmark).

## Docs
See [docs/README.md](docs/README.md):
[cef-runtime](docs/cef-runtime.md), [wire-protocol](docs/wire-protocol.md), [privacy](docs/privacy.md), [agent](docs/agent.md), [mcp](docs/mcp.md).
