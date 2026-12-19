# CEF runtime

`hermit-engine` embeds an unmodified Chromium through the Chromium Embedded
Framework (CEF), using the [`cef`](https://crates.io/crates/cef) crate
(cef-rs). Nothing in this repository is a Chromium fork or patch.

## Pinned version

| Item | Value |
| --- | --- |
| crates | `cef` and `cef-dll-sys`, `=158.1.1` (full version `158.1.1+158.0.7`) |
| CEF build | `158.0.7` (`cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal`) |
| Chromium | 158.0.8127.108 |

The pin lives in the root `Cargo.toml` under `[workspace.dependencies]`. The
`=` requirement fixes the crate, and the crate fixes the CEF build: the
`cef-dll-sys` build script downloads exactly the CEF build the crate version
declares, and `archive.json` in the extracted directory is checked against it.
(Cargo ignores the `+158.0.7` build metadata in a requirement, so the pin is
written without it; only one crate release has the version `158.1.1`.)

## Where it is stored

The runtime is never in git or in the repository tree. It lives in the user
cache:

```
~/.cache/hermit/cef/<cef-version>/cef_linux_x86_64/
    libcef.so  icudtl.dat  resources.pak  chrome_100_percent.pak
    chrome_200_percent.pak  v8_context_snapshot.bin  locales/  ...
~/.cache/hermit/cef/<cef-version>/cef_binary_..._minimal.tar.bz2   (download)
```

(about 1.6 GB extracted plus the 325 MB archive, which may be deleted). The
root is `$CEF_PATH`; the `Makefile` exports `CEF_PATH=$(HOME)/.cache/hermit/cef`
unless you set it.

## How it is fetched

The cef-rs build script (`cef-dll-sys/build.rs`, using `download-cef`) does the
download, verifies it and extracts it, then compiles CEF's C++ wrapper
(`libcef_dll_wrapper`) with CMake and Ninja. hermit adds no download code.

```sh
make cef     # cargo build -p cef-dll-sys, with CEF_PATH exported
```

`make cef` is a no-op when the runtime is present and fetches it when it is
missing. `make build`, `make test` and `make lint` depend on it, so they work
on a clean machine (needs network, `cmake`, `ninja` and a C++ compiler such as
clang for the first build). Without `make`:

```sh
export CEF_PATH=$HOME/.cache/hermit/cef CARGO_TARGET_DIR=build
cargo build -p hermit-engine
```

Without `CEF_PATH` the build script would download into cargo's `OUT_DIR`
inside `build/`; always use the Makefile or export the variable.

The cef-rs build also copies the runtime files next to the built binaries in
`build/<profile>/` (a convenience copy, also inside the git-ignored `build/`).

## How the helper finds it at run time

`build/debug/hermit` runs directly, without `LD_LIBRARY_PATH`:

1. **Linking.** `crates/hermit-engine/build.rs` reads the CEF directory that
   cef-dll-sys publishes (`DEP_CEF_DLL_WRAPPER_CEF_DIR`) and bakes two runpath
   entries into the executables: the absolute CEF directory in
   `~/.cache/hermit/cef/...` and `$ORIGIN` (for the convenience copy). The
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
2. `cargo update -p cef -p cef-dll-sys`, then `make cef` to fetch the new CEF
   build (the directory name follows the new CEF version).
3. Fix any API changes (all CEF code is under `crates/hermit-engine/src/host/`),
   run `make lint test`, and update the table above.
4. Old runtimes under `~/.cache/hermit/cef/` can be deleted.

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
  when `DISPLAY` is set. Headless and offscreen mode use windowless rendering;
  without `DISPLAY` they select Ozone's headless platform and software GL
  (`--use-angle=swiftshader --enable-unsafe-swiftshader`; ANGLE would otherwise
  try to open an X display and the GPU process would exit over and over, with
  no WebGL).
* Context menus: in headless and offscreen mode CEF has no window to show its
  default menu in, so the client's context menu handler empties the menu
  model. The page still receives its own `contextmenu` event. Window mode keeps
  the native menu.
* Popups are not opened as windows in headless and offscreen mode: a
  `window.open` / `target=_blank` navigation is loaded in the main frame.
* Vendor background services are off by default: component updates, network
  time, optimization guide, Safe Browsing, spellcheck dictionary downloads and
  similar traffic to Google endpoints. The helper adds Chromium switches and
  disabled features, sets preferences on the global request context after the
  context is initialised, and sets `GOOGLE_API_KEY`, `GOOGLE_DEFAULT_CLIENT_ID`
  and `GOOGLE_DEFAULT_CLIENT_SECRET` to `no` in its own environment. An idle
  helper on `about:blank` contacts no host. `--allow-vendor-services` restores
  stock behaviour and `--net-log FILE` records Chromium's network log. See
  [privacy.md](privacy.md) for every item, what it breaks and how to measure.
