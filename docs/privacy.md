# Privacy defaults

The `hermit` helper embeds unpatched CEF (Chromium 158). Left alone, an idle
Chromium talks to its vendor within a fraction of a second of starting. hermit
turns that off by default, using only switches, features, preferences and
environment variables that unmodified CEF supports. Nothing is patched.

`--allow-vendor-services` (helper flag; `HelperOptions::allow_vendor_services`
in the launcher) turns every item below off again and gives stock behaviour.
The vendor-service items never touch page traffic: a site can load anything it
likes, including Google sign-in, Fonts, reCAPTCHA and Maps, and with
`--allow-vendor-services` and without the ad blocker hermit blocks no host by
name.

The built-in ad and tracker blocker is the exception to "contacts no host
but the pages' own": see [Filter list downloads](#filter-list-downloads-ad-and-tracker-blocker)
below. The measurements and tests on this page run with it off
(`--no-adblock`), which is what the `netlog_hosts` example and the integration
tests do.

## Measured result

Measured with `examples/netlog_hosts.rs`: headless, `about:blank`, fresh
profile, 45 s, Chromium net-log (`--net-log`).

| | Hosts contacted |
| --- | --- |
| Stock (`--allow-vendor-services`) | `clients2.google.com`, `clients2.googleusercontent.com`, `edgedl.me.gvt1.com`, `redirector.gvt1.com`, `rr1---sn-uxap5oxunx-5gol.gvt1.com` (a gvt1 CDN node chosen by the redirector), `update.googleapis.com`, `www.google.com` (7 hosts, 9 URL requests, all within the first 3 s) |
| Defaults | none (18 net-log events in 45 s, no URL request, no DNS lookup) |

What the stock requests were: component update checks (`update.googleapis.com`,
`clients2.google.com/service/update2/crx`, `edgedl.me.gvt1.com`,
`clients2.googleusercontent.com/crx/blobs`), the network time query
(`clients2.google.com/time/1/current`), the en-GB spellcheck dictionary
download (`redirector.gvt1.com/edgedl/chrome/dict`), the optimization guide
model fetch (`optimizationguide-pa.googleapis.com/v1:GetModels`, seen once the
update traffic was gone) and the AI Mode eligibility check
(`www.google.com/async/folae`).

Loading a real page adds only that page's own hosts: `https://example.com` for
25 s contacted `example.com` only, and the Wikipedia article used in the tests
contacted `en.wikipedia.org` and four `wikimedia.org` hosts.

## What is set

### Switches (always on unless `--allow-vendor-services`)

| Switch | Reason |
| --- | --- |
| `disable-background-networking` | Stops Chromium's background fetches (component updater, field trial and similar services). |
| `disable-component-update` | No component update checks or downloads (`update.googleapis.com`, gvt1 CDN, crx blobs). |
| `disable-domain-reliability` | No domain reliability beacons to Google. |
| `disable-breakpad` | No crash report upload. |
| `disable-default-apps` | No default app installation. |
| `no-pings` | No hyperlink auditing (`<a ping>`) requests. |

Always passed, whatever the privacy setting: `password-store=basic`,
`use-mock-keychain`, `no-first-run`, the Ozone platform,
`optimization-guide-performance-class=8` (skips the on-device model service
that Chromium starts three minutes after launch to probe the GPU; a local probe,
not a network service, so `--allow-vendor-services` does not bring it back) and
`log-net-log=FILE` when `--net-log FILE` is given (with the helper's default
capture mode, which redacts cookies and credentials).

### Disabled features (one merged `--disable-features`)

Always: `MediaRouter`, `Translate` (no Cast discovery, no translate service).
In headless and offscreen mode also, privacy defaults or not: `FedCm`,
`WebIdentityDigitalCredentials`, `WebIdentityDigitalCredentialsCreation`. That
is a crash guard, not privacy: their dialogs need a window and kill a windowless
helper (see "Browser UI that needs a window" in [cef-runtime.md](cef-runtime.md)).
With the privacy defaults, also:

| Feature | Reason |
| --- | --- |
| `NetworkTimeServiceQuerying` | No `clients2.google.com/time` query; measured. |
| `OptimizationHints`, `OptimizationTargetPrediction`, `OptimizationGuideFetchingForSRP` | No optimization guide hint or model downloads from `optimizationguide-pa.googleapis.com`; measured. |
| `AimEnabled` | No `www.google.com/async/folae` AI Mode eligibility request on startup; measured. |
| `AutofillServerCommunication` | Autofill never queries or uploads to the autofill server. |
| `BrowsingTopics`, `Fledge` | Privacy Sandbox ad APIs off. |

Every feature name was checked against the Chromium 158 build in
`libcef.so`: a `BASE_FEATURE(kName, ...)` definition leaves the string `kName`
in the binary, so `strings libcef.so | grep -x kNetworkTimeServiceQuerying`
confirms the feature exists. Names that were considered and are not in this
build were dropped (for example `DnsOverHttps`, `CaptivePortalInterstitial`,
`SafeBrowsingHashPrefix`, `SegmentationPlatform`). Switch names were checked
the same way (the literal appears in the binary); `disable-sync`,
`dns-prefetch-disable` and `disable-client-side-phishing-detection` are not
there and are not passed.

### Preferences on the global request context

Set once from `on_context_initialized`, before the first browser is created.
The helper checks `has_preference`, `can_set_preference` and the return value
of `set_preference` for each and prints
`hermit: privacy preferences not set: name: reason; ...` on stderr for the ones
that fail. No line means all were set.

| Preference | Value | Reason |
| --- | --- | --- |
| `safebrowsing.enabled`, `safebrowsing.enhanced` | `false` | Safe Browsing off (no list updates, no URL checks). |
| `net.network_prediction_options` | `2` (never) | No DNS prefetch, preconnect or prerender guesses. |
| `webrtc.ip_handling_policy` | `default_public_interface_only` | WebRTC does not reveal local interface addresses. |
| `privacy_sandbox.m1.topics_enabled`, `.fledge_enabled`, `.ad_measurement_enabled` | `false` | Privacy Sandbox settings off. |
| `search.suggest_enabled` | `false` | No search suggestion requests. |
| `browser.enable_spellchecking`, `spellcheck.dictionaries` | `false`, `[]` | No dictionary download (`redirector.gvt1.com/.../dict`); measured. |
| `translate.enabled` | `false` | Translate off. |

### Environment

Set to `no` in the helper's own environment before CEF starts (inherited by
the renderer, GPU and utility processes): `GOOGLE_API_KEY`,
`GOOGLE_DEFAULT_CLIENT_ID`, `GOOGLE_DEFAULT_CLIENT_SECRET`. Chromium then has
no Google API credentials to attach to requests (the optimization guide
request was seen carrying `key=no` before its feature was disabled).

### Blocked hosts

None of the vendor items blocks a host by name: after them nothing
vendor-related remains in the net-log, and `google.com`, `gstatic.com` and
`googleapis.com` are deliberately never blocked. The *page* traffic is a
different matter: the built-in ad and tracker blocker (on by default, see
[Filter list downloads](#filter-list-downloads-ad-and-tracker-blocker) and
[adblock.md](adblock.md)) installs a CEF resource request handler that cancels
page requests matching EasyList, EasyPrivacy and uBlock Origin's lists. That
handler sees only requests made for pages, not the browser-internal ones the
list above removes, so it could not have replaced them.

## Filter list downloads (ad and tracker blocker)

The one outbound contact the helper adds of its own accord. "Contacts no host
but the pages' own" holds with `--no-adblock` or `--adblock-list FILE`; with
the default blocker the helper also fetches its filter lists:

| Host | What | URL |
| --- | --- | --- |
| `easylist.to` | EasyList, EasyPrivacy | `/easylist/easylist.txt`, `/easylist/easyprivacy.txt` |
| `ublockorigin.github.io` | uBlock Origin's filters and unbreak lists (GitHub Pages) | `/uAssets/filters/filters.txt`, `/uAssets/filters/unbreak.txt` |

* **When**: in the background, after CEF started (start-up never waits for
  it), for each list that is missing from `~/.cache/hermit/adblock/` or older
  than 4 days; after that the helper looks again every 6 hours (every hour after
  a failure), so a helper that runs for weeks refetches each list about every
  4 to 4.25 days. A fresh machine therefore makes four requests on its first
  start, about 4.5 MB in total (`easylist.txt` 2.2 MB, `easyprivacy.txt`
  1.5 MB, the uBlock lists 0.74 MB), then four again after four days of cache
  age, and nothing in between. The first run is unfiltered until they arrive.
* **How**: Chromium's own `URLRequest` in the browser process, GET over
  HTTPS, no cookies, HTTP cache bypassed, Chromium's default request headers.
  It therefore goes through the helper's proxy
  configuration: an embedder that sets `http_proxy` / `https_proxy` (Oryn
  does, for its private-address guard) or passes `--proxy-server` sees these
  downloads go through its proxy like any page request, and they appear in the
  `--net-log`. There is no other HTTP client in the helper.
* **What is sent**: nothing but the GET (no identifier, no list of sites you
  visit). The lists are matched locally; no URL you load is ever sent anywhere.
* **Failure**: a failed, empty, HTML or oversized (over 64 MiB) answer keeps
  the old file and is retried after an hour; with no cached list the helper
  just stays unfiltered.
* **Off**: `--no-adblock` (`HelperOptions::adblock = false`, `hermit-mcp
  --no-adblock`) starts no download and no handler; `--adblock-list FILE`
  uses your own files and downloads nothing.
* **Measured** (`netlog_hosts --adblock`, empty cache, 45 s, `about:blank`):
  2 hosts and 4 URL requests, all in the first second: `easylist.to` (2:
  `easylist.txt`, `easyprivacy.txt`) and `ublockorigin.github.io` (2:
  `filters.txt`, `unbreak.txt`); 3 031 net-log events in 45 s, against 18 and
  no host with the blocker off. `netlog_hosts` runs with the blocker off
  unless given `--adblock`.


## What breaks

* No Safe Browsing: malware and phishing pages are not warned about.
* No component updates: no Widevine CDM (DRM video), no CRL sets or other
  component refreshes, so the Chromium build you ship is what you get until you
  update CEF.
* No network time service: certificate validity relies on the system clock
  alone; a badly wrong clock gives certificate errors that Chromium would
  otherwise have diagnosed.
* No captive portal detection: the helper sends no portal probe (none was
  seen even with `--allow-vendor-services`), so a login page of a hotel or
  airport network is not recognised; pages simply fail to load until you sign
  in through the portal.
* No spellchecking, no Translate, no search suggestions, no Autofill server
  predictions.
* WebRTC exposes only the default public interface; some peer-to-peer setups
  on multi-homed hosts may need `--allow-vendor-services`.
* Ad APIs (Topics, Protected Audience) report as unavailable to pages.

## Session recordings

`hermit-mcp --record DIR` is off by default. When on, each session writes the
tool calls it makes (arguments, the start of each result, the tab's URL and
title) and a screenshot of the acting tab after each call that acts on a page
to `DIR/<session-id>/`. Recordings stay on the local disk: nothing is
uploaded, and the replay page `hermit-mcp replay` writes loads nothing from
the network. They contain whatever the pages showed, so keep the directory as
private as the pages themselves.

Redacted before anything is written (stored as `[redacted]`):

* the `text` and `value` of `type` and `fill` into a password field
  (`type=password`, or `autocomplete` of `one-time-code`, `current-password`
  or `new-password`), and the same text where it is echoed in the result; when
  the field cannot be determined it is treated as a secret;
* the value of any argument named like `password`, `token` or `secret`, at any
  depth.

Not redacted: page content in screenshots and results, and secrets inside
`run` or `evaluate` scripts.

## What cannot be stopped without a fork

* **DNS over HTTPS**: its setting (`dns_over_https.mode`) lives in browser
  local state, not in the preferences a request context can reach (it is
  "not registered" there). Chromium's default is `automatic`, which only
  upgrades when the system resolver is one of a few well-known public
  providers, so it stays quiet unless your system DNS is one of them.
* **Chromium's built-in field trial configuration** is part of the binary and
  cannot be removed through CEF. No seed fetch was observed, so there is no
  traffic to stop.
* Anything that happens outside the browser process's network service (a
  system library, the GPU driver) is not in the net-log and not under hermit's
  control.
* The net-log covers the network service, which is where Chromium's HTTP, QUIC
  and DNS traffic goes. Raw sockets opened elsewhere (for example by WebRTC)
  are page-initiated and not covered.

## How to re-measure

```sh
make cef
export CARGO_TARGET_DIR=build CEF_PATH=$HOME/.cache/hermit/hermit-cef
cargo build -p hermit-engine --examples --bins
build/debug/examples/netlog_hosts                      # defaults, 45 s on about:blank
build/debug/examples/netlog_hosts --allow-vendor-services
build/debug/examples/netlog_hosts --url https://example.com --secs 20
build/debug/examples/netlog_hosts --keep-log my.json   # keep the raw net-log
```

The tool starts a helper on a fresh profile under `~/.cache/scratch/hermit`,
shuts it down so the log is complete, and prints each host with request and DNS
lookup counts, the log sources that asked for it (for example `URL_REQUEST`,
`QUIC_SESSION_POOL_DIRECT_JOB`) and an example URL. It exits with status 3 when
any host was contacted. The net-log does not record traffic annotation hashes
in this build, so the annotation column is usually empty; the example URL names
the service instead. By hand, `hermit --net-log FILE` writes the same JSON log,
which net-log viewers can open.

The integration test `idle_helper_contacts_no_vendor_host` in
`crates/hermit-engine/tests/helper.rs` runs the same check for 12 s (all vendor
requests start within the first 3 s) and fails if the net-log shows any host.

Startup time (`examples/startup_time.rs`, median of 5 on a warm profile, debug
build): about 115 ms to `ready` and 118 ms to the first CDP answer, the same
with and without `--allow-vendor-services` within noise.
