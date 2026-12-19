# Project rules

## Code
- Every function, method and type (public or private, including tests) gets a `///` doc comment, with `# Errors` / `# Panics` sections where they apply.
- No inline comments anywhere inside function bodies. Rename or extract a documented function instead.
- Check std and existing dependencies before adding a new dependency.
- Never copy code from other browser or agent projects.
- No Chromium forks or patches: hermit drives unmodified CEF over CDP.

## Files and builds
- Build output goes in `build/` (`CARGO_TARGET_DIR=build`).
- Scratch files go in `~/.cache/scratch/hermit`.
- Never write to `/tmp`, `/dev/shm` or `/run`; set `TMPDIR` to the scratch dir if a tool needs temp space.

## Git
- Do not commit, push or tag unless asked.
- No co-author or generated-by attributions anywhere.

## Crate layout
- `hermit-engine`: library plus the `hermit` helper binary embedding CEF.
- `hermit-agent`: speaks only CDP: snapshots, refs, diffs, settle, actions, run sandbox.
- `hermit-mcp`: serves the agent tools over MCP (stdio and HTTP).

## Make targets
`make fmt`, `make lint`, `make test`, `make build`.
