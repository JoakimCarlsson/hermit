# hermit

A Chromium-based browser stack in Rust for AI agents. It drives an unmodified CEF runtime over CDP.

## Ways to use it
- **Rust library**: depend on `hermit-engine` and `hermit-agent`.
- **MCP**: run `hermit-mcp` to expose the browser tools over MCP (stdio, or HTTP on `127.0.0.1` with `--http`). It starts the `hermit` helper itself, or attaches to any browser with `--cdp`. See [docs/mcp.md](docs/mcp.md).
- **Helper process**: run the `hermit` binary as a separate browser process.

## Crates
- `hermit-engine`: engine host and the `hermit` helper binary embedding CEF.
- `hermit-agent`: CDP-only agent layer: snapshots, refs, diffs, settle, actions, run sandbox.
- `hermit-mcp`: MCP server over the agent tools.

## Make targets
- `make fmt`: format the workspace.
- `make lint`: check formatting and run clippy with warnings denied.
- `make test`: build the workspace (including the helper) and run all tests.
- `make build`: build the workspace into `build/`.
- `make bench-login`: benchmark a login done with one batched `run` call against step-by-step calls.
- `make cef`: fetch the pinned CEF runtime (a no-op when present).

## Benchmark
`make bench-login` (login form, median of 3 runs, headless helper, debug build; tokens are bytes / 3):

```
mode                      calls   wall_ms   in_tokens   out_tokens  total_tokens
A: one run call               1       270         161           44           205
B: step by step               4       463          45          342           387
```

Details in [docs/mcp.md](docs/mcp.md).

## Docs
See [docs/README.md](docs/README.md):
[cef-runtime](docs/cef-runtime.md), [wire-protocol](docs/wire-protocol.md), [agent](docs/agent.md), [mcp](docs/mcp.md).
