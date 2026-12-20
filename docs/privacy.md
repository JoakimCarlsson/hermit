# Privacy defaults

The `hermit` helper embeds stock CEF (Chromium 158). Left alone, an idle
Chromium talks to its vendor within a fraction of a second of starting. hermit
turns that off by default, using only switches, features, preferences and
environment variables that unmodified CEF supports. Nothing is patched.

`--allow-vendor-services` (helper flag; `HelperOptions::allow_vendor_services`
in the launcher) turns every item below off again and gives stock behaviour.
Page traffic is never touched: a site can load anything it likes, including
Google sign-in, Fonts, reCAPTCHA and Maps. hermit blocks no host by name.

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

None. After the items above nothing vendor-related remains in the net-log, so
no request handler is installed. A CEF resource request handler would also see
only requests made for pages, not the browser-internal ones the list above
removes, so it could not have replaced them. `google.com`, `gstatic.com` and
`googleapis.com` are deliberately never blocked.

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
export CARGO_TARGET_DIR=build CEF_PATH=$HOME/.cache/hermit/cef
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
