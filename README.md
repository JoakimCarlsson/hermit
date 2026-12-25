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
- `make bench`: benchmark through MCP with the real helper: a login and a multi-step order form as one `run` call, step by step, with `fill_form` and as a saved recipe, tool-definition size per profile and the largest definitions, one call of each newer tool (`console`, `network`, `back`, `emulate`, downloads), the `record` tool off and on, live pages, cold start, and the same steps through playwright-mcp and chrome-devtools-mcp (started with `npx`) for comparison (`make bench-login` is an alias).
- `make cef`: fetch the pinned CEF runtime, built with the H.264 and AAC codecs in [hermit-cef](https://github.com/JoakimCarlsson/hermit-cef) (a no-op when present); see [Media and codecs](docs/cef-runtime.md#media-and-codecs).
- `make bundle`: on macOS, wrap the built helper into `hermit.app` (`make build` does it for debug builds; `PROFILE=release` for release builds).

hermit runs on Linux, macOS and Windows; platform notes are in [docs/cef-runtime.md](docs/cef-runtime.md#macos-and-windows).

## Benchmark
`make bench` (median of 3 runs, headless helper, debug build; tokens are bytes / 3):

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

comparison with other browser MCP servers (same steps, tokens = bytes / 3 for all)
login step by step
server                        calls   wall_ms   in_tokens   out_tokens  total_tokens
hermit (B)                        4       451          45          299           344
hermit (A, one run call)          1       505         161           78           239
playwright-mcp 0.0.88             6       622          71          472           543
chrome-devtools-mcp 1.17.0        6       843          81          302           383

order task step by step (text fields, select, checkbox, radio, upload, receipt in a second tab)
server                        calls   wall_ms   in_tokens   out_tokens  total_tokens
hermit (A)                        1      1071         355          112           467
hermit (B)                       10      1056         141          825           966
hermit (C)                        8       644         182          594           776
hermit (R)                        1      1050           9          107           116
playwright-mcp 0.0.88            13      2251         186         1813          1999
chrome-devtools-mcp 1.17.0       12      1676         176          629           805

newer hermit tools that the other servers have an equivalent of (same page, same state)
tool                    server                        calls   wall_ms   in_tokens   out_tokens  total_tokens
console, all levels     hermit                            1         2           3          253           256
                        playwright-mcp 0.0.88             1         4          14          160           174
                        chrome-devtools-mcp 1.17.0        1         2          11          117           128
network, list           hermit                            1         1           3          127           130
                        playwright-mcp 0.0.88             1         2          14           84            98
                        chrome-devtools-mcp 1.17.0        1         1          11           87            98
back                    hermit                            1       129           2          329           331
                        playwright-mcp 0.0.88             1        31           8          101           109
                        chrome-devtools-mcp 1.17.0        1       118          13           44            57
reload                  hermit                            1       135           3           57            60
                        chrome-devtools-mcp 1.17.0        1       121          14           32            46

tool definitions
server                        bytes    tokens
hermit --tools full           21769      7257
hermit --tools run             2923       975
playwright-mcp 0.0.88         21867      7289
chrome-devtools-mcp 1.17.0    38302     12768

live pages: navigate, then a full snapshot (tokens of the response, wall ms)
page                    server                        nav_tok  nav_ms  snap_tok snap_ms
news.ycombinator.com    hermit                           3419    1245      3376      35
                        playwright-mcp 0.0.88              80     929     14823      27
                        chrome-devtools-mcp 1.17.0         41     956      8000      39
en.wikipedia.org Rust   hermit                           5123    1735      5075     514
                        playwright-mcp 0.0.88             108     699    167984     295
                        chrome-devtools-mcp 1.17.0         69     639    156453     477
```

Run 2026-12-21; live pages change and the machine was busy, so wall times vary. `hermit --tools full` now lists 38 tools, about as many tokens as playwright-mcp's listing (7257 against 7289), and `--tools run` is 975 tokens. Where a server has no equivalent tool (`reload` in playwright-mcp) the row is left out; the order task's upload runs with the file in the scratch directory, which all three servers may read.

Details in [docs/mcp.md](docs/mcp.md#benchmark).

## Docs
See [docs/README.md](docs/README.md):
[cef-runtime](docs/cef-runtime.md), [wire-protocol](docs/wire-protocol.md), [privacy](docs/privacy.md), [agent](docs/agent.md), [mcp](docs/mcp.md).
