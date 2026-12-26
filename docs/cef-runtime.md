# CEF runtime

`hermit-engine` embeds an unmodified Chromium through the Chromium Embedded
Framework (CEF), using the [`cef`](https://crates.io/crates/cef) crate
(cef-rs). Nothing in this repository is a Chromium fork or patch.

## Pinned version

| Item | Value |
| --- | --- |
| crates | `cef` and `cef-dll-sys`, `=158.1.1` (full version `158.1.1+158.0.7`) |
| CEF build | `158.0.7` (`cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_<platform>_minimal`), with the H.264 and AAC codecs, from [`JoakimCarlsson/hermit-cef`](https://github.com/JoakimCarlsson/hermit-cef) |
| Chromium | 158.0.8127.108 |

The pin lives in the root `Cargo.toml` under `[workspace.dependencies]`. The
`=` requirement fixes the crate, and the crate fixes the CEF version.
`scripts/fetch-cef.sh` pins the release and the SHA-256 of each platform's
archive, and fails when its version is not the one in `Cargo.lock`.
(Cargo ignores the `+158.0.7` build metadata in a requirement, so the pin is
written without it; only one crate release has the version `158.1.1`.)

## Where it is stored

The runtime is never in git or in the repository tree. It lives in the user
cache:

```
~/.cache/hermit/hermit-cef/<cef-version>/cef_linux_x86_64/
    libcef.so  icudtl.dat  resources.pak  chrome_100_percent.pak
    chrome_200_percent.pak  v8_context_snapshot.bin  locales/  ...
```

(about 560 MB). The root is `$CEF_PATH`; the `Makefile` exports
`CEF_PATH=$(HOME)/.cache/hermit/hermit-cef` unless you set it.

## How it is fetched

`scripts/fetch-cef.sh` downloads the archive, checks its SHA-256 and unpacks it
in the layout of the cef-rs build script (`cef-dll-sys/build.rs`). That script
then finds the runtime in `$CEF_PATH`, downloads nothing, and compiles CEF's
C++ wrapper (`libcef_dll_wrapper`) with CMake and Ninja.

```sh
make cef     # scripts/fetch-cef.sh, then cargo build -p cef-dll-sys
```

`make cef` is a no-op when the runtime is present and fetches it when it is
missing. `make build`, `make test` and `make lint` depend on it, so they work
on a clean machine (needs network, `curl`, `cmake`, `ninja` and a C++ compiler
such as clang for the first build). Without `make`:

```sh
export CEF_PATH=$HOME/.cache/hermit/hermit-cef CARGO_TARGET_DIR=build
bash scripts/fetch-cef.sh
cargo build -p hermit-engine
```

Run the script before cargo: with nothing in `$CEF_PATH`, or without the
variable, cef-dll-sys downloads the official build, which plays no H.264. The
script refuses to replace another build it finds in `$CEF_PATH`; the test
`runtime_decodes_h264_and_aac` fails on the official one. A project that
depends on `hermit-engine` has to run the script itself to get the codecs.

The cef-rs build also copies the runtime files next to the built binaries in
`build/<profile>/` (a convenience copy, also inside the git-ignored `build/`).

## How the helper finds it at run time

`build/debug/hermit` runs directly, without `LD_LIBRARY_PATH`:

1. **Linking.** `crates/hermit-engine/build.rs` reads the CEF directory that
   cef-dll-sys publishes (`DEP_CEF_DLL_WRAPPER_CEF_DIR`) and bakes two runpath
   entries into the executables: the absolute CEF directory in
   `~/.cache/hermit/hermit-cef/...` and `$ORIGIN` (for the convenience copy). The
   dynamic loader therefore finds `libcef.so` wherever the binary is moved, as
   long as the cache directory stays put.
2. **Resources.** At start-up the helper reads `/proc/self/maps` to learn where
   the loaded `libcef.so` really is and passes that directory as
   `resources_dir_path` and `<dir>/locales` as `locales_dir_path`, so
   `resources.pak`, `icudtl.dat` and the locale paks are found there and not
   guessed from the executable's location.
3. **Subprocesses.** CEF starts renderer, GPU and utility processes by
   running the same `hermit` executable with `--type=...`; they get the same
   runpath.

If the cache directory is moved after a build, either rebuild or set
`LD_LIBRARY_PATH` to the CEF directory when launching the helper.

## Updating the pin

1. Edit the two `=` requirements (`cef`, `cef-dll-sys`) in the root
   `Cargo.toml`.
2. Publish that CEF version from
   [`hermit-cef`](https://github.com/JoakimCarlsson/hermit-cef), which takes
   about a day to build. Then `cargo update -p cef -p cef-dll-sys`, set the
   release and its checksums in `scripts/fetch-cef.sh`, and run `make cef` to
   fetch it (the directory name follows the new CEF version).
3. Fix any API changes (all CEF code is under `crates/hermit-engine/src/host/`),
   run `make lint test`, and update the table above.
4. Old runtimes under `~/.cache/hermit/hermit-cef/` can be deleted.

## macOS and Windows

The same pin builds on macOS (arm64) and Windows (x86_64); `make cef` fetches
the runtime for the host platform into `$CEF_PATH/<cef-version>/cef_<os>_<arch>/`.

* **Windows.** cef-dll-sys copies `libcef.dll` and the resources next to the
  built binaries, where the helper finds them; the build needs CMake and MSVC.
  The helper is `hermit.exe`; Ctrl-C and console close start the same graceful
  shutdown as SIGTERM on Unix.
* **macOS.** CEF has to run from an app bundle: `hermit.app/Contents/MacOS/hermit`
  loads `Chromium Embedded Framework.framework` from `Contents/Frameworks/` at
  start-up, and CEF starts its subprocesses from the `hermit Helper*.app`
  bundles next to it. `scripts/bundle-macos.sh` builds that layout and ad-hoc
  signs it; `make build` runs it on macOS, and `make bundle PROFILE=release`
  bundles a release build. The launcher and `hermit-mcp` look for
  `hermit.app` next to themselves. The build needs Xcode's command line tools,
  CMake and Ninja.

The release workflow (`.github/workflows/release.yml`) ships one archive per
platform with the helper, `hermit-mcp` and the CEF runtime laid out this way.

## Helper behaviour worth knowing

* The sandbox is off (`no_sandbox`): the setuid `chrome-sandbox` helper cannot
  be installed from a user cache.
* CDP listens on `127.0.0.1` only, on the port given by `--cdp-port` (0 picks
  a free one). The helper does not pass `--remote-allow-origins`, so web pages
  cannot connect to it; clients that send no `Origin` header (CDP libraries,
  `curl`) work.
* The profile directory is both CEF's `root_cache_path` and `cache_path`, so
  cookies, local storage and logins persist across runs. It is never the
  browser's default profile, which newer Chromium refuses for remote
  debugging. Two helpers cannot share one profile: the second fails to
  initialise and exits with status 1.
* Chromium logs go to `<profile>/hermit-cef.log` (warnings and above) and the
  helper's own messages and Chromium's console output go to stderr. Stdout
  carries only the wire protocol: the helper moves the real stdin/stdout to
  private close-on-exec descriptors at start-up and points fds 0 and 1 at
  `/dev/null` and stderr, so no child process can write to or read from the
  protocol streams.
* Chromium puts a few scratch files and its singleton socket below `$TMPDIR`
  (`/tmp` by default). Socket paths are limited to about 100 bytes, so a
  custom `TMPDIR` must be short.
* Window mode uses X11 (`--ozone-platform=x11`, XWayland on a Wayland session)
  when `DISPLAY` is set. Headless and offscreen mode always select Ozone's
  headless platform: on X11 every browser context opens a desktop window, and
  Chromium crashes opening the second one while the X server has no monitor (a
  sleeping screen). Their clipboard is therefore private to the helper on Linux:
  copy and paste does not reach the desktop. With `DISPLAY` they keep the GPU;
  without it they use software GL (`--use-angle=swiftshader
  --enable-unsafe-swiftshader`; ANGLE would otherwise try to open an X display
  and the GPU process would exit over and over, with no WebGL). The embedding
  API's `Config::windowless` still uses X11 when `DISPLAY` is set, so embedded
  pages share the desktop clipboard.
  Window mode needs X11, so there `hermit-agent` refuses to open a second
  context window while no monitor is on and reports why. Another CDP client that
  calls `Target.createTarget` itself in that state still crashes the helper.
* Context menus: in headless and offscreen mode CEF has no window to show its
  default menu in, so the client's context menu handler empties the menu
  model. The page still receives its own `contextmenu` event. Window mode keeps
  the native menu.
* Popups are not opened as desktop windows in headless and offscreen mode: a
  `window.open` / `target=_blank` popup becomes a new windowless tab (see
  "Tabs in headless and offscreen mode" below).
* Vendor background services are off by default: component updates, network
  time, optimization guide, Safe Browsing, spellcheck dictionary downloads and
  similar traffic to Google endpoints. The helper adds Chromium switches and
  disabled features, sets preferences on the global request context after the
  context is initialised, and sets `GOOGLE_API_KEY`, `GOOGLE_DEFAULT_CLIENT_ID`
  and `GOOGLE_DEFAULT_CLIENT_SECRET` to `no` in its own environment. An idle
  helper on `about:blank` contacts no host. `--allow-vendor-services` restores
  stock behaviour and `--net-log FILE` records Chromium's network log. See
  [privacy.md](privacy.md) for every item, what it breaks and how to measure.
* Ad and tracker blocker (on by default, `--no-adblock` turns it off): the
  client has a `RequestHandler` whose `get_resource_request_handler` returns a
  `ResourceRequestHandler`; its `on_before_resource_load` (Chromium's IO
  thread) cancels the requests Brave's `adblock` engine blocks, a `LoadHandler`
  (`on_load_start`, UI thread) injects the cosmetic rules of every frame, and a
  render process handler (`on_process_message_received`, renderer) reports the
  class names and ids a frame uses. Popups get the same client, so windowless
  popup tabs are covered. The filter lists are downloaded with a CEF
  `UrlRequest`. The subprocess app now carries a render process handler, so
  `execute_process` is given an app in renderer processes too. See
  [adblock.md](adblock.md) for the design, what is and is not covered, and the
  measurements, and [privacy.md](privacy.md) for the network contact.

## Tabs in headless and offscreen mode

Only the helper's first tab is created by the helper itself, as a windowless
(off-screen rendered) browser. CDP's `Target.createTarget` is different: CEF's
Chrome runtime answers it with an ordinary top-level browser window (tab strip,
address bar, about 2500x1300 on the owner's screen). On X11 that window would
appear on the desktop; with Ozone's headless platform, which headless and
offscreen mode always use, it is not shown.

What works: a popup of a windowless browser goes through the client's
`on_before_popup`, where the helper supplies a windowless `WindowInfo`, its own
client and the windowless browser settings. The new browser is a normal page
target (listed by `Target.getTargets`, attachable, screencast-able, closable
with `Target.closeTarget`) with the same view size as the first tab. So:

* `window.open` and `target=_blank` open a new windowless tab, in the page's
  own browser group unless `noopener`. They no longer load in the main frame.
* `hermit-agent` opens its tabs with `window.open('about:blank', '_blank',
  'noopener')` run (with a user gesture) in an existing tab, then finds the new
  page target. It does this only when `SystemInfo.getInfo` shows the helper's
  marker switch `--hermit-windowless-tabs` in the browser command line (passed
  in headless and offscreen mode only); against any other browser, or when no
  new target appears within 5 s, it falls back to `Target.createTarget`.
* The helper tracks every windowless browser. The first one stays the one that
  stdin messages (`navigate`, input) and offscreen frames refer to; when it
  closes the oldest remaining one takes over, and the helper exits when the
  last one is closed. `resize` applies to every tab.
* Window mode is unchanged: real windows, popups as windows.

The integration test `crates/hermit-mcp/tests/windowless.rs` starts the real
helper with `DISPLAY` set, opens tabs through `hermit-agent`, screenshots and
closes them, and checks with `xprop` that the helper owns no more top-level X
windows than before (it prints a note and skips that check without a display
or `xprop`).

## Browser UI that needs a window

Chromium's own dialogs (the FedCM account chooser, web-modal dialogs, print
preview) are views bubbles that need a native window. A windowless browser
(headless and offscreen mode) has none, so such a dialog either dereferences a
null view and kills the helper, or waits for a window that never comes. Three
real cases were found, all reproduced and fixed:

* **FedCM** (`navigator.credentials.get({identity})`, the "Sign in with
  Google" prompt). With the profile signed in to the identity provider, Chromium
  calls `IdentityDialogController::TrySetAccountView` with no view and the
  helper dies with SIGSEGV on the UI thread. Reproduced with a local fixture
  (`crates/hermit-engine/tests/dialogs.rs`: a relying party on `localhost` and
  an identity provider on `127.0.0.1` serving `/.well-known/web-identity`, the
  config, an accounts endpoint and a `Set-Login: logged-in` page; `localhost`
  is a secure context). Fix: `FedCm` is in `WINDOWLESS_DISABLED_FEATURES`
  (`privacy.rs`), passed in headless and offscreen mode only. `FedCm` is the
  `BASE_FEATURE` that gates the Blink runtime feature behind
  `navigator.credentials.get({identity})`; with it off `IdentityCredential` is
  not defined, the `identity` option is not recognised and the promise rejects
  at once with `NotSupportedError: FedCM is not supported.`, so sites fall back
  to their own sign-in button. Window mode keeps FedCM.
* **Digital Credentials** (`navigator.credentials.get({digital})`). Chromium
  shows a safety interstitial as a web-modal dialog first and crashes with
  SIGTRAP in `views::DialogDelegate::GetDialogWidgetInitParams`. Fix:
  `WebIdentityDigitalCredentials` and `WebIdentityDigitalCredentialsCreation`
  in the same list; the request then rejects with `NotSupportedError`.
* **`window.print()`** did not crash but blocked the page's renderer for good
  (the page stopped answering CDP) while Chromium waited for a print preview
  window. Fix: in windowless modes the client has a print handler whose
  `on_print_dialog` cancels the dialog; `window.print()` returns at once.
  `Page.printToPDF` is not affected.

A helper can still die for reasons outside hermit (a Chromium bug, the
out-of-memory killer). `Helper::try_wait` tells a host how the process ended, so
it can start a new one; Oryn does (see its `oryn-browser` crate). Because a kill
loses what Chromium had not written yet, the helper flushes the cookie store
every three seconds (`host/storage.rs`) instead of leaving it to Chromium's
30-second batches; local storage is committed about five seconds after a write
and is not flushed on demand.

Other dialog-needing features were probed one by one with a tiny page each (the
`probe_table` test in `tests/dialogs.rs`, run with
`cargo test -p hermit-engine --test dialogs probe_table -- --ignored --nocapture`,
`PROBE_MODE=headless|offscreen`, `PROBE_ONLY=name,name`). The result is the same
in headless and offscreen mode. "Pending" means the promise never settles,
because the prompt that would answer it has no window: not a crash, but the
feature cannot be used.

| Probe | Helper | What the page sees |
| --- | --- | --- |
| FedCM, signed in to the IdP | crashed, now fixed | `NotSupportedError: FedCM is not supported.` |
| Digital Credentials | crashed, now fixed | `NotSupportedError` |
| `window.print()` | page hung, now fixed | returns |
| WebAuthn `create`, `get`, conditional `get` | alive | pending |
| `showOpenFilePicker`, `showSaveFilePicker`, `showDirectoryPicker` | alive | pending |
| `<input type=file>` click, color, date and `<select>` clicks, `showPicker()` | alive | no popup is drawn; nothing is thrown |
| Notification permission, geolocation, clipboard `read`, MIDI sysex, `getScreenDetails`, `queryLocalFonts`, `IdleDetector`, WebOTP | alive | pending |
| camera, microphone | alive | `NotFoundError` (no device) |
| screen capture (`getDisplayMedia`) | alive | `NotAllowedError` |
| Payment Request | alive | `AbortError` |
| `navigator.share`, Web Bluetooth | alive | API not present |
| WebUSB, Web Serial | alive | `NotFoundError: No device selected` |
| WebHID | alive | resolves with no devices |
| EyeDropper, Remote Playback, Presentation API | alive | `AbortError`, `NotAllowedError`, `NotFoundError` |
| password credential `get`, `requestStorageAccess`, `registerProtocolHandler` | alive | resolves (`null`, `undefined`, no error) |
| `window.open`, popup features | alive | a new windowless tab |
| fullscreen (page, video), Document Picture-in-Picture | alive | resolves; no window appears |
| Picture-in-Picture of a video | alive | `NotSupportedError` |
| pointer lock | alive | `UnknownError` |
| `alert`, `confirm`, `prompt` | alive | return at once (`confirm` false, `prompt` null) |
| `beforeunload` handler | alive | navigation proceeds without a prompt |
| HTTP basic auth (401 with `WWW-Authenticate`) | alive | navigation ends on `chrome-error://chromewebdata/`; credentials cannot be given |
| download link | alive | page stays; the download is handled by `hermit-agent` |
| `mailto:` and unknown scheme navigation | alive | `chrome-error://chromewebdata/` |
| `window.close()` on the only tab | helper exits with status 0 | by design, see "Tabs in headless and offscreen mode" |

Not probed: HTTPS client-certificate requests and certificate-error
interstitials (they need a TLS fixture), and `Target.createTarget` windows (see
the next section).


## Media and codecs

Video that does not play in the helper has had two causes.

1. **The official CEF build has no proprietary codecs.** The CEF project's
   prebuilt distribution (`cef-builds.spotifycdn.com`, built without
   `proprietary_codecs`/`ffmpeg_branding=Chrome`, see CEF issue 3559), which
   the `cef` crate downloads by itself, cannot decode H.264 or AAC, and plays
   no HLS. hermit uses a codec-enabled build instead. Measured on Linux x64
   with test media made by `ffmpeg`:

   | Format | `canPlayType` / `MediaSource.isTypeSupported` | Official build | Codec build |
   | --- | --- | --- | --- |
   | MP4 H.264 + AAC (`avc1.42E01E, mp4a.40.2`) | `""` / false | `NotSupportedError`, `DEMUXER_ERROR_NO_SUPPORTED_STREAMS` | plays |
   | AAC audio (`.m4a`) | `""` / false | `NotSupportedError` | plays |
   | MSE with `avc1.42E01E` (fragmented MP4) | false | `addSourceBuffer` throws `NotSupportedError` | plays |
   | HLS (`application/vnd.apple.mpegurl`, H.264/AAC TS) | `""` / false | `DEMUXER_ERROR_COULD_NOT_OPEN` | `"maybe"`, plays natively |
   | WebM VP9 + Opus | `probably` / true | plays | plays |
   | WebM VP8 + Vorbis | `probably` / true | plays | plays |
   | AV1, Opus, MP3 | `probably` / true | not played | not played |
   | HEVC | `""` / false | unsupported | unsupported (hardware only) |

   Sites that serve only H.264 or HLS cannot play in the official build,
   whatever the flags. (The report about pornhub.com was not reproduced against
   the site itself; it fits this cause.) There is no
   switch or separate `libffmpeg.so` to add the codecs: on Linux `libcef.so`
   links FFmpeg statically, and Electron's or Discord's `libffmpeg.so` files
   are for their own Chromium builds. `make cef` therefore installs a
   distribution of the same, unpatched CEF source (158.0.7, Chromium
   158.0.8127.108) compiled with `proprietary_codecs=true
   ffmpeg_branding="Chrome"`, on every platform, and the release archives ship
   it. It is built by GitHub Actions in
   [`JoakimCarlsson/hermit-cef`](https://github.com/JoakimCarlsson/hermit-cef),
   which publishes the `args.gn` next to each archive. Playback was tested on
   Linux x64 only.

   H.264, AAC and HEVC are patent-encumbered in many countries: whoever ships
   the runtime is responsible for the licences.

   On Linux, `HERMIT_CEF_DIR` runs the helper with another runtime of the same
   version, without a rebuild: the launcher (`hermit_engine::launcher`, hence
   `hermit-mcp` and Oryn) puts it first in the helper's `LD_LIBRARY_PATH`,
   which beats the runpath baked into the binary. Started by hand, set
   `LD_LIBRARY_PATH` yourself.
2. **Autoplay policy.** Chromium rejects an unmuted `play()` without a user
   gesture with `NotAllowedError`, and the helper has no user. The helper now
   passes `--autoplay-policy=no-user-gesture-required` (also with
   `--allow-vendor-services`).

Checked and not a cause: no audio device (Chromium falls back to a null sink
and `currentTime` advances; checked with `--mute-audio`), windowless frame
rate, and the privacy switches and features (none of them touches media). DRM
video through Widevine/EME is a separate matter that was not tested: the CEF
build ships no CDM. Headless and offscreen mode
also pass `--mute-audio`, so a helper on the owner's desktop never makes sound;
window mode keeps audio.

Measurement recipe: serve a directory of `ffmpeg -f lavfi -i testsrc` outputs
(`libx264 -profile:v baseline`, `libvpx-vp9`, HLS with `-f hls`), `Page.navigate`
to a page that calls `document.createElement('video').canPlayType(...)`,
`MediaSource.isTypeSupported(...)` and `play()` on each file, and read
`video.error`, `readyState` and `currentTime` after three seconds.

