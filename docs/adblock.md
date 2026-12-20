# Ad and tracker blocker

The helper blocks ads and trackers by default. Pages load faster, a remote
view of the page is cleaner, and an agent reads fewer tokens, because the
iframes, links and buttons of ad slots never reach the snapshot. It is built
on Brave's [`adblock`](https://crates.io/crates/adblock) crate 0.13 (the engine
of Brave's browser, MPL-2.0), which parses Adblock Plus and uBlock Origin filter
lists. Nothing is patched in Chromium: the blocker uses CEF's resource request
handler, load handler and process messages.

* `--no-adblock` (helper), `--no-adblock` (`hermit-mcp`) and
  `HelperOptions::adblock = false` (launcher) turn it off. **Default: on.** The
  one cost is a background download of the lists, described in
  [privacy.md](privacy.md); a host that cannot allow that passes `--no-adblock`
  or `--adblock-list FILE`.
* `--adblock-list FILE` (repeatable; `HelperOptions::adblock_lists`) uses your
  own list files instead of the downloaded ones. Nothing is downloaded then, the
  engine is compiled at start-up, and the file syntax is the usual Adblock Plus
  / uBlock Origin one. The integration tests use it.
* The `adblock_allowlist` host message sets the sites on which the blocker does
  nothing, live ([wire-protocol.md](wire-protocol.md)); the `blocked` helper
  message reports how many requests were blocked per tab.

## Design

### Where things live (CEF is multi-process)

| What | Process, thread | Why |
| --- | --- | --- |
| The filter engine (`adblock::Engine`, compiled lists) | browser process, one `Arc` swapped under an `RwLock` | All network decisions are made in the browser process. The engine is `Send + Sync` (the crate's `single-thread` feature is off). |
| Network check | browser process, Chromium's **IO thread**: `ResourceRequestHandler::on_before_resource_load` | The callback runs for every request before it is loaded and may cancel it. It is reached through the client's `RequestHandler::get_resource_request_handler`, so every browser has it, popups included (each popup gets a new client from `on_before_popup`). |
| Cosmetic injection (hide rules) | browser process, **UI thread**: `LoadHandler::on_load_start` for every frame | Runs when a frame commits a document, in the main frame and in every iframe, and executes a script in that frame (`Frame::execute_java_script`). |
| Generic class and id rules | browser asks, **renderer** answers: process messages `hermit.scan` / `hermit.scanned` | The DOM lives in the renderer, the engine in the browser. |
| List download and refresh | browser process, UI thread: CEF `UrlRequest` | Uses Chromium's network stack, so it follows the helper's proxy environment. |
| Engine load and compile | a plain background thread | Never on a CEF thread. |
| Counter reports | a plain thread, every 500 ms | Pushes a `blocked` message when a count changed. |

### Network blocking

`on_before_resource_load(browser, frame, request, callback)`:

1. A **main-frame document** is never blocked. It only records the page: the
   tab (Chromium browser id) now shows this address, and its counter restarts.
   A redirect of a main-frame request updates the address (`on_resource_redirect`),
   so the allowlist and the rules see the page the tab ends up on.
2. Any other request is checked against the engine with the request URL, the
   **tab's page address as the source** (so `$domain=` and `$third-party` are
   relative to the page, as in uBlock Origin) and the request type. The check is
   skipped for schemes other than `http`, `https`, `ws`, `wss`, for tabs without
   a recorded page, for allowed sites and while no engine is loaded.
3. A match without an exception (`@@`) cancels the request (`RV_CANCEL`); an
   `$important` match wins over exceptions, as the crate defines.

Request types (`adblock::kind::ResourceKind`, unit tested): sub-frame to
`subdocument`, stylesheet, script, image and font as named, object and plugin
to `object`, media, XHR and fetch to `xmlhttprequest`, ping and beacon to
`ping`, favicon to `image`, dedicated, shared and service worker scripts to
`script`, generic sub-resources and prefetches to `other`. Navigation preloads
count as the document type they preload. Top-level documents and CSP reports are
never checked.

A cancelled iframe is an empty box in the page (no error page is drawn), a
cancelled image is a missing image, a cancelled script never runs.

The counter of a tab counts *distinct* blocked addresses since its page was
requested: Chromium asks for a blocked script twice (preload scanner and
parser), which would otherwise show 2 for one ad.

### Cosmetic filtering

* **Host-specific and generic non-class/id rules** (`example.com##.banner`,
  `##div[data-ad]`): `LoadHandler::on_load_start` asks the engine for the
  frame's address (`url_cosmetic_resources`), turns every selector into its own
  `selector{display:none!important}` rule (so one selector the browser cannot
  parse drops only itself) and runs a script that adopts them as a constructable
  style sheet (`document.adoptedStyleSheets`): no `<head>` is needed, the page's
  CSP does not apply, and the page's `document.styleSheets` does not list it. It
  runs for the main frame and for every iframe, with the iframe's own address,
  so an ad iframe on a listed domain is hidden by its own rules and an
  innocent iframe by the rules of its own host. It works in the windowless tabs
  the helper opens for popups, because they have the same client.
* **Generic class and id rules** (`##.ad-slot`, `###sponsor`): the engine
  returns them only for names that occur in the page. When a frame has loaded
  (`on_load_end`) and again 2 s and 6 s later (late containers), the browser
  sends the frame's renderer a `hermit.scan` message; the renderer evaluates a
  small script *inside the frame's own context* (no global is added to the
  page) that collects every class and id, and answers with a `hermit.scanned`
  message; the browser asks `hidden_class_id_selectors` and adopts the selectors
  it has not adopted in that frame yet. `$generichide` and exceptions are
  honoured.
* Timing: the style sheet is injected after the document commits, from the UI
  thread, not at the first parsed byte. A fast page may paint one frame before
  it applies; the generic rules arrive a few milliseconds to a few seconds after
  load. The element is hidden with `display: none`, so a blocked container
  leaves no gap.

### Lists

Default lists (downloaded, never vendored; EasyList and EasyPrivacy are GPLv3 /
CC BY-SA, uBlock Origin's lists GPLv3):

| Id | URL |
| --- | --- |
| `easylist` | `https://easylist.to/easylist/easylist.txt` |
| `easyprivacy` | `https://easylist.to/easylist/easyprivacy.txt` |
| `ublock-filters` | `https://ublockorigin.github.io/uAssets/filters/filters.txt` |
| `ublock-unbreak` | `https://ublockorigin.github.io/uAssets/filters/unbreak.txt` |

The crate handles uBlock Origin's syntax well for network and cosmetic rules;
`unbreak.txt` is a list of exceptions that repair sites the other lists break.

Storage: `~/.cache/hermit/adblock/` (`$HERMIT_CACHE_DIR/adblock/`): the four
`<id>.txt` files, `engine.dat` (the compiled engine, `Engine::serialize`) and
`engine.fingerprint` (the crate version tag plus name, size and modification
time of every list file the engine was built from). Files are written to a
temporary name and renamed, so a reader or a crash never sees half a file.

Start-up and refresh:

1. At process start a background thread loads `engine.dat` when its fingerprint
   matches the list files (about 19 ms in a debug build), else compiles the
   cached list texts (and stores the result), else leaves the blocker without an
   engine, so a first run is unfiltered. `ready` waits for the *loading* of a
   cache or custom list (at most 5 s, normally far less than CEF needs to start),
   never for the network or for a compile of fresh downloads.
2. After CEF initialised, the UI thread checks the cache: every list that is
   missing or older than **4 days** is downloaded, one after another, with a
   Chromium `UrlRequest` (GET, no cookies, HTTP cache bypassed, 120 s timeout,
   2 to 64 MiB, UTF-8, not HTML). Each list is stored as soon as it passes; a
   failed or invalid download keeps the old file and is retried after one hour.
   When a round changed something, a background thread compiles all cached
   lists, stores `engine.dat` and swaps the engine in while requests keep
   flowing. Without a failure the next look is in 6 hours, so a helper that
   runs for days refreshes by itself.
3. The downloads use the helper's own network stack and thus its proxy
   configuration (`http_proxy`, `https_proxy`, `--proxy-server`), certificate
   store and net-log; no HTTP client or TLS library was added.

### Controls

* **Off switch**: `--no-adblock`, `HelperOptions::adblock`, `hermit-mcp
  --no-adblock`. Off means no handler work, no thread, no download, no `blocked`
  message.
* **Allowlist** (`adblock_allowlist` message): matched on the *tab's page host*,
  not on the request, so every request and every frame of a page on an allowed
  site is left alone. Hosts match by label suffix (`example.com` covers
  `news.example.com`, not `notexample.com`). Applied on the next request or
  frame start; it is kept in memory only, the embedder owns it. Unit tests:
  `adblock::allow`.
* **Counts**: the `blocked` message, per tab, at most twice a second.
* `HERMIT_ADBLOCK_STATS=1` makes the helper log every blocked request to stderr
  and print the median, 99th percentile and maximum of the engine check at exit.

## What is and is not covered

Covered: network requests of pages, frames, workers started from pages and
popups (resource request handler of the client); host, generic, and
class/id cosmetic hide rules in the main frame, iframes (including popups'
tabs); exception rules (`@@`), `$important`, `$third-party`, `$domain`,
`$script`/`$image`/... type options, `$generichide`; list-level exceptions.

Not applied, and why:

| Not applied | Why |
| --- | --- |
| Same-domain ads, e.g. YouTube's video ads (streamed from `googlevideo.com` like the video, decided by player JavaScript) | Needs scriptlets and response rewriting; a list can only cancel whole requests. Pre-roll ads on YouTube still play. |
| Scriptlets (`##+js(...)`) and `$redirect` / `$redirect-rule` replacements | They need uBlock Origin's resource library (`redirect-resources`, `scriptlets.js`), which is not vendored (licence) and not downloaded; a `$redirect` rule therefore blocks like a plain rule. |
| Procedural cosmetic filters (`:has-text()`, `:upward()`, `:style()` ...) | The crate returns them as JSON actions that need a page-side interpreter; ignored. |
| `$csp`, `$removeparam`, `$replace`, `$cookie`, `$header` | Need response/URL modification; `get_csp_directives` and `rewritten_url` exist in the crate but are not wired. |
| WebSockets | Chromium does not offer WebSocket handshakes to CEF's resource request handler. Checked with a local fixture: a listed `ws://` host is contacted. |
| Requests with no tab: service-worker-initiated fetches, anything made by the browser itself, other browsers' request contexts | `get_resource_request_handler` is called on the client, so only requests tied to a browser are seen (the request context handler would also see service-worker traffic, but the global context's handler cannot be set after creation). |
| Anti-adblock walls | A site that detects the missing ad script and hides its content is not defeated; use the allowlist for such a site. |
| Ads inside `about:blank` / `srcdoc` iframes written by script | Their own address has no rules; the parent's style sheet does not reach into them. |
| Rules the browser cannot parse as CSS | Dropped one by one, not applied. |

## Measurements

Release build of the helper, headless, this machine (20 cores, Linux), the live
internet on 2026-12-20, so the sites change between runs. Each mode starts its
own helper on a fresh profile; each page is loaded once unmeasured (HTTP and
DNS caches warm), then three measured times after `about:blank`. Medians of 3.
"navigate" is the wall time of hermit-agent's `navigate` tool (it returns when
the page has settled); requests and bytes are what the pages and their frames
reported over CDP (`Network.requestWillBeSent`, `loadingFinished`'s encoded
length, `loadingFailed`; cached responses count 0 bytes); tokens are the
estimate of the `[~N tokens]` footer of `navigate`'s interactive snapshot, which
the tool caps near 5 000 tokens, so "whole" adds what the cap line says it
omitted. Re-run: `cargo run --release -p hermit-mcp --example adblock_bench --
--runs 3 URL...` (`--dump DIR` keeps the snapshot text and a screenshot).

Pass A (blocker off first, 3 measured loads per page and mode):

| Page | Mode | Requests | Failed or cancelled | MB | navigate ms | Tokens whole snapshot |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| nypost.com | off | 159 | 7 | 2.95 | 1419 | 4031 |
| | on | 152 | 34 | 1.20 | 1777 | 5082 |
| theverge.com | off | 235 | 0 | 0.16 | 2747 | 11716 |
| | on | 187 | 12 | 0.12 | 1377 | 11716 |
| cnet.com | off | 142 | 0 | 0.05 | 1533 | 14572 |
| | on | 113 | 14 | 0.00 | 757 | 14572 |
| youtube.com | off | 42 | 0 | 0.49 | 2416 | 500 |
| | on | 36 | 1 | 0.48 | 1565 | 500 |
| reddit.com | off | 88 | 0 | 0.90 | 2947 | 10265 |
| | on | 94 | 7 | 0.63 | 1401 | 1675 |
| pornhub.com | off | 128 | 0 | 0.81 | 896 | 8052 |
| | on | 121 | 12 | 3.09 | 1180 | 8177 |

Pass B (blocker **on** first, 5 measured loads, four of the pages, to see whether
the order matters):

| Page | Mode | Requests | Failed or cancelled | MB | navigate ms | Tokens whole snapshot |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| nypost.com | off | 163 | 7 | 1.83 | 1291 | 4031 |
| | on | 152 | 33 | 1.77 | 1774 | 5082 |
| pornhub.com | off | 128 | 0 | 2.30 | 799 | 8044 |
| | on | 122 | 13 | 3.12 | 839 | 8060 |
| youtube.com | off | 42 | 6 | 0.48 | 1466 | 500 |
| | on | 36 | 1 | 0.48 | 1274 | 500 |
| reddit.com | off | 81 | 0 | 0.71 | 1261 | 2118 |
| | on | 81 | 7 | 0.59 | 1129 | 1633 |

Reading the numbers (honest, not flattering):

* **Requests and time.** Requests drop by 48 on the Verge (235 to 187, 20 %),
  29 on CNET (142 to 113, 20 %) and 6 to 11 on nypost.com, pornhub.com and
  YouTube; 12 to 27 more requests per page end cancelled (the CDP `failed`
  column, which also holds a few ordinary failures that the *off* rows show
  too). The page settles sooner with the blocker on the Verge (2.7 s to 1.4 s),
  CNET (1.5 s to 0.8 s), reddit.com (2.9 s to 1.4 s in pass A, 1.3 s to 1.1 s in
  pass B) and YouTube (2.4 s to 1.6 s, 1.5 s to 1.3 s). nypost.com is slower
  with the blocker in both passes (1.3 to 1.4 s to 1.8 s) and pornhub.com is
  equal or slower (0.9 to 1.2 s in pass A, 0.80 to 0.84 s in pass B). For
  nypost.com the snapshots explain it: with the ads gone the page goes on
  rendering its article list while `navigate` waits, so it settles later but
  with more content (the extra 1 000 tokens are article links the *off* snapshot
  does not have yet). Time to "settled" for an agent and time to load are not
  the same thing, and this is one machine, one network and four to five loads.
* **Bytes** are noisy with a warm cache (only network bytes count) and the
  sites' content changes between loads: nypost.com went from 2.95 to 1.20 MB in
  pass A and from 1.83 to 1.77 MB in pass B; pornhub.com *rose* from 0.8 and
  2.3 MB to 3.1 MB in both passes (the cause was not established). Do not read
  a byte saving out of these rows.
* **Tokens.** The interactive snapshot is capped near 5 000 tokens, "whole" adds
  what the cap line says was omitted. On the Verge (11 716), CNET (14 572),
  pornhub.com (8 050 to 8 180) and YouTube (500) the snapshots have the same
  size with and without the blocker, so no ad element was in them to begin
  with (for the Daily Mail front page the two snapshots were diffed and are
  identical): the ad containers on these pages are probably cross-origin
  iframes or sit where the snapshot does not list them. On reddit.com the
  snapshot shrank
  (10 265 to 1 675 tokens in pass A, 2 118 to 1 633 in pass B; the *off* page
  was a longer variant in pass A than in pass B). The saving in tokens on these
  front pages is therefore small, and it depends on whether ad containers are
  in the main document (cosmetic rules remove them) or in iframes (network
  blocking removes the frame and its links and buttons).
* A local fixture (`~/.cache/scratch/hermit/fx`, one page with a blocked iframe,
  an iframe of its own and an `.ad-slot` link): 91 tokens without, 72 with the
  blocker; the blocked iframe is an empty box in a screenshot.

### Per-request check latency

The engine check on the blocker's hot path (`Request::new` + `check_network_request`,
measured inside the callback with `HERMIT_ADBLOCK_STATS=1`, release build,
the pass A run above with all four lists): **2 347 checks, median 17 µs, 99th
percentile 287 µs, maximum 14.1 ms** (the maximum is probably the first use
of a rule with a regular expression, which the crate compiles lazily). The
timer wraps the request conversion and the engine check, not the tab lookup
and the cancel; the whole callback is of the same order, far below the time a
network request takes. A debug build measured median 11 µs and p99 199 µs on a
Daily Mail page (343 checks).

### Memory

Resident memory of the helper's browser process at idle on `about:blank`
(3 s after start, release build, compiled cache loaded): **191 and 190 MiB
without the blocker, 201 and 198 MiB with it, so the engine adds about
8 to 10 MiB** (the 6.8 MB compiled engine and what the crate allocates when
checking). The whole process tree (browser, GPU, renderer, utility) was
814 and 823 MiB off, 833 and 818 MiB on: within noise. After the last page the
numbers depend on which page was open (164 and 106 MiB off, 159 and 161 MiB on
for the browser process) and say nothing about the blocker.

### Start-up

`examples/startup_time` (release helper, 15 runs each, median of the time until
`ready`; the machine's noise is about ±30 ms between repeats of the same
configuration):

| Configuration | Time to `ready` |
| --- | ---: |
| `--no-adblock` | 143 ms, 181 ms (two series) |
| blocker, compiled cache present | 145 ms, 155 ms (two series) |
| blocker, no cache and the downloads fail (`https_proxy` at a closed port) | 189 ms |

With a cache the blocker adds no measurable start-up time (the 17 to 19 ms the
engine needs to load run on a background thread while CEF starts, and `ready`
waits for them only if they are not done by then). Without a cache the helper
starts unfiltered at once. On an empty cache, watching the cache directory in a
release build: all four downloads were on disk 461 ms after the process started
(CEF's own start-up included) and `engine.dat` 110 ms later, so compiling the
four lists takes about 0.1 s on a background thread, after which the engine is
swapped in. A first run is unfiltered for the first half second or so.

### Binary size and build time

| | Release `hermit` binary | Stripped | Clean build of `hermit` (`-p hermit-engine --bin hermit --release`, new target directory, 8 jobs) |
| --- | ---: | ---: | ---: |
| without the blocker (git HEAD) | 1.1 MB | 0.76 MB | 24 s wall, 69 s CPU |
| with the blocker | 5.5 MB | 4.2 MB | 33 s wall, 144 s CPU |

The `adblock` crate pulls in about 70 crates, mostly shared with the rest of
the workspace (`regex`, `serde`, `serde_json`, `memchr`, `aho-corasick`);
the new ones are `adblock`, `addr`/`psl` (public suffix list), `flatbuffers`,
`idna` with the ICU data crates, `seahash`, `rustc-hash`, `base64`,
`bitflags`. Built on its own it takes 19 s wall (78 s CPU) in release. `libcef.so`
(about 1.6 GB runtime) is unchanged. Oryn builds hermit with
`default-features = false`, which leaves the engine out of its binary.

## Tests

* Unit: request type mapping (`adblock::kind`), allowlist matching
  (`adblock::allow`), cosmetic script building, list cache layout and download
  validation (`adblock::lists`), the blocker (blocking, counting, allowlist,
  generic selectors, latency summary) and the engine cache round trip.
* Integration (`crates/hermit-engine/tests/adblock.rs`, real helper, local
  fixture server, `--adblock-list` with a tiny list, no internet): a third-party
  script, image and iframe that match a rule are never requested (the server
  sees no hit) while first-party resources and an `@@` exception load; a main
  document of a listed domain loads when navigated to directly; cosmetic rules
  hide elements (computed `display: none`) in the page and in an iframe, for a
  specific, a generic attribute, a generic class and a generic id rule; the
  allowlist message turns both off for a site live and back on; `--no-adblock`
  disables everything and no count is sent; the `blocked` count is reported
  (3 for 3 distinct addresses); a popup tab is filtered too.
* The other integration tests start the helper with the blocker off, so no
  test touches the internet.
