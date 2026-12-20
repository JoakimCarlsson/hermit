# Wire protocol

The `hermit` helper (`crates/hermit-engine`) talks to its host program over its
standard streams. Any program in any language can embed it: start `hermit`
with piped stdin and stdout, read the `ready` message, and use CDP over the
announced port for everything a browser agent needs. Painted frames and raw
input exist for hosts that draw the page themselves (`--mode offscreen`).

Nothing but protocol messages is ever written to stdout. Logs go to stderr and
to `<profile>/hermit-cef.log`. Rust hosts can use `hermit_engine::launcher` and
`hermit_engine::protocol` (no CEF needed); the encoder and decoder are in
`crates/hermit-engine/src/protocol.rs`.

## Command line

```
hermit [--mode headless|window|offscreen] [--cdp-port N] [--profile DIR]
       [--url URL] [--width N] [--height N] [--net-log FILE]
       [--allow-vendor-services] [--no-adblock] [--adblock-list FILE]...
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--mode` | `headless` | `headless`: windowless, frames discarded. `window`: native top-level window. `offscreen`: windowless, frames and input over the protocol. |
| `--cdp-port` | `0` | CDP port on `127.0.0.1`; `0` picks a free one. |
| `--profile` | `~/.cache/hermit/profiles/default` | Profile directory; cookies and logins persist in it. |
| `--url` | `about:blank` | Initial page. |
| `--width`, `--height` | `1280`, `800` | Page view size in pixels (window size in window mode). |
| `--net-log` | off | Write Chromium's network log (JSON, complete after shutdown) to `FILE`; used to measure which hosts the browser contacts. |
| `--allow-vendor-services` | off | Keep Chromium's vendor background services (component updates, network time, optimization guide, ...). Without it they are disabled; see [privacy.md](privacy.md). Takes no value. |
| `--no-adblock` | off (blocker on) | Turn the built-in ad and tracker blocker off. Takes no value. See [adblock.md](adblock.md). |
| `--adblock-list` | the downloaded lists | Use this filter list file instead of the downloaded EasyList, EasyPrivacy and uBlock Origin lists; repeatable; nothing is downloaded. |

`--flag=value` is accepted too (except for `--allow-vendor-services`, which takes no value). `-h`/`--help` prints usage to stdout and exits
(before the protocol starts). Exit status: 0 after a clean shutdown, 1 for a
runtime failure (for example the profile is in use), 2 for a command line
error.

## Framing

Every message, in both directions:

```
u32 LE payload length | u8 message type | payload
```

The length counts the payload only (not the length field and not the type
byte). Readers reject lengths above 256 MiB. All integers are little-endian.
A stream that ends between messages is a clean end; inside a message it is an
error.

Control payloads are compact UTF-8 JSON objects. Fields marked *optional* may
be omitted by the sender and take the stated default. Unknown JSON fields are
ignored by the reference decoder.

## Helper to host

| Type | Name | Payload |
| --- | --- | --- |
| `0x01` | `ready` | JSON |
| `0x02` | `frame` | binary, offscreen mode only |
| `0x03` | `cursor` | JSON |
| `0x04` | `title` | JSON |
| `0x05` | `url` | JSON |
| `0x06` | `closed` | JSON |
| `0x07` | `blocked` | JSON, only with the blocker on |

**`ready`** is the first message, sent once CDP answers and the browser exists
(the helper's writer holds back every other message, such as an early `url`,
until `ready` has gone out; a helper that shuts down first sends what it held
and then `closed`):

```json
{"protocol":1,"mode":"headless","pid":1234,"cdp_port":39105,
 "cdp_endpoint":"http://127.0.0.1:39105",
 "ws_url":"ws://127.0.0.1:39105/devtools/browser/<id>","width":1280,"height":800}
```

`ws_url` is the browser-level CDP websocket (`webSocketDebuggerUrl` of
`/json/version`). Page targets are listed at `<cdp_endpoint>/json/list`.

**`frame`** carries a fixed 32-byte header followed by the pixels:

| Offset | Type | Field |
| --- | --- | --- |
| 0 | u32 | width in pixels |
| 4 | u32 | height in pixels |
| 8 | u32 | dirty rectangle x |
| 12 | u32 | dirty rectangle y |
| 16 | u32 | dirty rectangle width |
| 20 | u32 | dirty rectangle height |
| 24 | u32 | stride, bytes per row |
| 28 | u32 | pixel format: `0` = BGRA, 8 bits per channel, premultiplied alpha |
| 32 | bytes | `height * stride` bytes of pixels |

Every frame holds the whole view; the dirty rectangle says what changed since
the previous frame. If the host reads slower than the browser paints, the
helper drops intermediate frames and merges their dirty rectangles, so a host
always sees the newest picture and never makes the helper block. Width and
height follow the last `resize` (multiplied by the device scale factor).

**`cursor`**: `{"cursor":"pointer"}`, a CSS cursor name (`default`, `pointer`,
`text`, `crosshair`, `wait`, `grab`, `e-resize`, ...). Sent in headless and
offscreen mode when the page changes the cursor.

**`title`**: `{"title":"Example Domain"}`. May repeat the same title.

**`url`**: `{"url":"https://example.com/"}`, the address of the main frame.

**`blocked`**: `{"tabs":[{"tab":3,"url":"https://example.com/","blocked":12}]}`, the requests the blocker cancelled in every tab it has seen a page request for. `tab` is Chromium's browser id (stable while the tab lives, not a CDP target id), `url` the address of the tab's top-level document the count belongs to (match it with the CDP target's `url`, ignoring the fragment), `blocked` the number of *distinct* blocked addresses since that document was requested (the page and its preload scanner often ask twice). Sent when any count changed, at most twice a second, and again after a navigation resets one. Never sent with `--no-adblock`.

**`closed`**: `{"reason":"shutdown"}`, the last message. Reasons: `shutdown`
(host message), `stdin-eof`, `signal` (SIGINT, SIGTERM or SIGHUP), `window`
(the user closed the window), `error`. The helper exits right after it.

## Host to helper

| Type | Name | Payload |
| --- | --- | --- |
| `0x81` | `resize` | JSON |
| `0x82` | `mouse_move` | JSON |
| `0x83` | `mouse_button` | JSON |
| `0x84` | `mouse_wheel` | JSON |
| `0x85` | `key` | JSON |
| `0x86` | `focus` | JSON |
| `0x87` | `navigate` | JSON |
| `0x88` | `shutdown` | empty |
| `0x89` | `adblock_allowlist` | JSON |

All modes accept `navigate` and `shutdown`. The input messages are meant for
offscreen mode; do not send input to the helper in window mode (the native
window gets real input from the desktop).

* **`resize`**: `{"width":1280,"height":800,"device_scale_factor":1.0}`.
  `device_scale_factor` is *optional*, default `1.0`.
* **`mouse_move`**: `{"x":10,"y":20,"modifiers":0,"leave":false}`. `modifiers`
  and `leave` are *optional* (default `0`, `false`). Coordinates are view
  pixels from the top-left corner.
* **`mouse_button`**: `{"x":10,"y":20,"button":"left","down":true,"click_count":1,"modifiers":0}`.
  `button` is `left`, `middle` or `right`; `down` is `true` for press and
  `false` for release; `click_count` (default `1`) and `modifiers` (default
  `0`) are *optional*.
* **`mouse_wheel`**: `{"x":10,"y":20,"delta_x":0,"delta_y":-120,"modifiers":0}`.
  Deltas are in pixels; `modifiers` is *optional*.
* **`key`**: `{"kind":"down","windows_key_code":65,"native_key_code":38,"modifiers":0,"text":"a"}`.
  `kind` is `down`, `up`, `char` or `raw_down`. `windows_key_code` is the
  Windows virtual key code, `native_key_code` the platform scancode, `text` the
  character the key produces (its first UTF-16 unit is sent). All but `kind`
  are *optional* (`0`, `0`, `0`, empty). For typing text send `raw_down`
  (or `down`), then `char` with `text`, then `up`.
* **`focus`**: `{"focused":true}`.
* **`navigate`**: `{"url":"https://example.org/"}`.
* **`shutdown`**: no payload (length 0). Closes the browser and exits.
* **`adblock_allowlist`**: `{"sites":["example.com","news.example.org"]}`, the *complete* list of sites on which the blocker does nothing, replacing the previous one (an empty list clears it). Entries are hosts (a URL or `*.host` is reduced to its host, case ignored); an entry covers the host and every subdomain, so `example.com` covers `www.example.com`. A page on an allowed site gets neither network blocking nor cosmetic filtering, from the next request on; reload to undo what was already hidden. The helper keeps the list in memory only: the embedder owns it and sends it again to every helper it starts. Ignored with `--no-adblock`. `Helper::set_adblock_allowlist` sends it from Rust.

Modifier bits (the `modifiers` field):

| Bit | Value |
| --- | --- |
| shift | `1` |
| control | `2` |
| alt | `4` |
| meta | `8` |

## Lifecycle

* The host starts `hermit`, waits for `ready` (the helper needs a second or
  two), and may then use CDP at `cdp_endpoint`/`ws_url` and send messages.
* Shutdown happens on a `shutdown` message, on end of the helper's stdin,
  on SIGTERM, SIGINT or SIGHUP, or when the window is closed. The helper sends
  `closed`, closes the browser, lets all Chromium subprocesses exit and
  returns status 0. A watchdog exits the process after 10 seconds if Chromium
  does not finish closing.
* If the host dies, its pipes close, the helper sees end of stdin and shuts
  down, so no helper or Chromium process is left behind.
* Stdout write failures (the host closed its read end) do not stop the helper;
  end of stdin or a signal does.

## Rust API

```rust
use hermit_engine::launcher::{Helper, HelperOptions, Mode};
use hermit_engine::protocol::{HelperMessage, HostMessage, Resize};

let mut helper = Helper::spawn(HelperOptions { mode: Mode::Offscreen, ..Default::default() })?;
println!("CDP at {} ({})", helper.cdp_endpoint(), helper.ws_url());
helper.send(&HostMessage::Resize(Resize { width: 800, height: 600, device_scale_factor: 1.0 }))?;
while let Some(message) = helper.recv()? {
    if let HelperMessage::Frame(frame) = message { /* draw it */ }
}
helper.shutdown()?;
```

`Helper::spawn` finds the binary through `HelperOptions::helper_path`, the
`HERMIT_HELPER` environment variable, the directory of the current executable
(and its parent when that is a cargo `deps` or `examples` directory), then
`PATH`. Dropping a `Helper` shuts the child down. Depend on the crate with
`default-features = false` to get `protocol` and `launcher` without linking
libcef.

`HelperOptions::adblock` (default `true`) and `HelperOptions::adblock_lists`
mirror `--no-adblock` and `--adblock-list`; `Helper::set_adblock_allowlist(&mut
self, &[String])` sends the `adblock_allowlist` message. A host that reads
`HelperMessage::Blocked` gets the per-tab blocked counts (see
[adblock.md](adblock.md)).

A runnable example that starts the helper, loads a page, evaluates JavaScript
and takes a CDP screenshot is `crates/hermit-engine/examples/shot.rs`:

```sh
cargo run -p hermit-engine --example shot -- --mode headless \
    --url https://example.com --out shot.png
```
