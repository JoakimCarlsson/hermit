//! Privacy defaults of the helper: which Chromium switches, features and
//! environment variables keep vendor background services quiet.
//!
//! Everything here is plain data and pure functions, so the assembly of the
//! browser process command line can be tested without CEF. `docs/privacy.md`
//! explains every entry.

use crate::cli::CliOptions;

/// Switches without a value that stop background traffic to vendor services.
pub const PRIVACY_SWITCHES: &[&str] = &[
    "disable-background-networking",
    "disable-component-update",
    "disable-domain-reliability",
    "disable-breakpad",
    "disable-default-apps",
    "no-pings",
];

/// Switches that are not about the network and are always passed.
pub const BASE_SWITCHES: &[&str] = &["use-mock-keychain", "no-first-run"];

/// Lets pages start media without a user gesture.
///
/// The helper has no user to click: an agent's click or a remote viewer's
/// synthetic input would otherwise be the only way to start a video, and an
/// unmuted `play()` is rejected with `NotAllowedError` until then. It is not
/// about privacy, so it is passed with `--allow-vendor-services` too.
pub const AUTOPLAY_SWITCH: (&str, &str) = ("autoplay-policy", "no-user-gesture-required");

/// Marker switch of headless and offscreen runs.
///
/// Chromium ignores it. It shows in the browser command line that CDP's
/// `SystemInfo.getInfo` returns, which is how `hermit-agent` learns that tabs
/// must be opened with `window.open` (a windowless browser) instead of
/// `Target.createTarget` (a desktop window).
pub const WINDOWLESS_TABS_SWITCH: &str = "hermit-windowless-tabs";

/// Chromium's on-device model performance probe and the value that skips it.
///
/// Three minutes after start Chromium launches its on-device model service to
/// classify the GPU (`PerformanceClassifier::ScheduleEvaluation`), whatever the
/// state of the model features. In a headless run without a usable GPU the
/// service logs `Unable to get gpu adapter` and Dawn's Vulkan loader errors.
/// Passing a class (`8` is `kGpuBlocked`, the value Chrome for Testing uses)
/// marks the classification complete at start-up, so the service never starts.
/// The probe is local, so this holds with `--allow-vendor-services` too.
pub const PERFORMANCE_CLASS_SWITCH: (&str, &str) = ("optimization-guide-performance-class", "8");

/// Features that are disabled whatever the privacy setting is.
pub const BASE_DISABLED_FEATURES: &[&str] = &["MediaRouter", "Translate"];

/// Features disabled in headless and offscreen mode because their browser UI
/// needs a window.
///
/// `FedCm` is the browser-mediated "Sign in with Google" prompt
/// (`navigator.credentials.get({identity})`). Its account chooser is a views
/// bubble that a windowless browser cannot host: with a profile signed in to the
/// identity provider Chromium dereferences a null view in
/// `IdentityDialogController::TrySetAccountView` and the helper dies with
/// SIGSEGV. The Digital Credentials API (`WebIdentityDigitalCredentials`, and
/// its `Creation` twin) shows a web-modal views dialog first and crashes the
/// same way (SIGTRAP in `DialogDelegate::GetDialogWidgetInitParams`). Window
/// mode keeps the features. This is a crash guard, not a privacy measure, so it
/// applies with `--allow-vendor-services` too.
pub const WINDOWLESS_DISABLED_FEATURES: &[&str] = &[
    "FedCm",
    "WebIdentityDigitalCredentials",
    "WebIdentityDigitalCredentialsCreation",
];

/// Features disabled in addition to [`BASE_DISABLED_FEATURES`] by the privacy defaults.
///
/// Each name was found in the Chromium 158 build as the stringified name of a
/// `BASE_FEATURE` definition (see `docs/privacy.md`).
pub const PRIVACY_DISABLED_FEATURES: &[&str] = &[
    "AimEnabled",
    "NetworkTimeServiceQuerying",
    "OptimizationHints",
    "OptimizationTargetPrediction",
    "OptimizationGuideFetchingForSRP",
    "AutofillServerCommunication",
    "BrowsingTopics",
    "Fledge",
];

/// The value of a preference hermit sets on the global request context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrefValue {
    /// A boolean preference.
    Bool(bool),
    /// An integer or enum preference.
    Int(i32),
    /// A string preference.
    Str(&'static str),
    /// A list preference set to the empty list.
    EmptyList,
}

/// Preferences set on the global request context unless vendor services are allowed.
pub const PRIVACY_PREFERENCES: &[(&str, PrefValue)] = &[
    ("safebrowsing.enabled", PrefValue::Bool(false)),
    ("safebrowsing.enhanced", PrefValue::Bool(false)),
    ("net.network_prediction_options", PrefValue::Int(2)),
    (
        "webrtc.ip_handling_policy",
        PrefValue::Str("default_public_interface_only"),
    ),
    ("privacy_sandbox.m1.topics_enabled", PrefValue::Bool(false)),
    ("privacy_sandbox.m1.fledge_enabled", PrefValue::Bool(false)),
    (
        "privacy_sandbox.m1.ad_measurement_enabled",
        PrefValue::Bool(false),
    ),
    ("search.suggest_enabled", PrefValue::Bool(false)),
    ("browser.enable_spellchecking", PrefValue::Bool(false)),
    ("spellcheck.dictionaries", PrefValue::EmptyList),
    ("translate.enabled", PrefValue::Bool(false)),
];

/// Environment variables set to `no` so Chromium finds no Google API credentials.
pub const GOOGLE_API_ENV: &[&str] = &[
    "GOOGLE_API_KEY",
    "GOOGLE_DEFAULT_CLIENT_ID",
    "GOOGLE_DEFAULT_CLIENT_SECRET",
];

/// A Chromium switch: its name and optional value.
pub type Switch = (&'static str, Option<String>);

/// Joins feature names into the value of `--disable-features`.
///
/// `private` adds [`PRIVACY_DISABLED_FEATURES`] and `windowless` adds
/// [`WINDOWLESS_DISABLED_FEATURES`] to [`BASE_DISABLED_FEATURES`].
#[must_use]
pub fn disable_features_value(private: bool, windowless: bool) -> String {
    let mut names: Vec<&str> = BASE_DISABLED_FEATURES.to_vec();
    if windowless {
        names.extend_from_slice(WINDOWLESS_DISABLED_FEATURES);
    }
    if private {
        names.extend_from_slice(PRIVACY_DISABLED_FEATURES);
    }
    names.join(",")
}

/// Returns the Chromium switches for the browser process.
///
/// `has_display` tells whether an X server is reachable. Only window mode uses
/// X11; headless and offscreen mode always use Ozone's headless platform: on X11
/// every browser context gets a desktop window, and Chromium crashes opening the
/// second one while the X server has no monitor, as when the screen is asleep.
/// Without an X server the GPU process is pointed at SwiftShader, as ANGLE would
/// otherwise try to open an X display and the GPU process would exit
/// repeatedly. The privacy switches are left out when
/// `options.allow_vendor_services` is set.
#[must_use]
pub fn browser_switches(options: &CliOptions, has_display: bool) -> Vec<Switch> {
    let mut switches: Vec<Switch> = vec![
        ("password-store", Some("basic".into())),
        (
            PERFORMANCE_CLASS_SWITCH.0,
            Some(PERFORMANCE_CLASS_SWITCH.1.into()),
        ),
    ];
    switches.extend(BASE_SWITCHES.iter().map(|name| (*name, None)));
    switches.push((AUTOPLAY_SWITCH.0, Some(AUTOPLAY_SWITCH.1.to_string())));
    if options.mode != crate::cli::Mode::Window {
        switches.push(("mute-audio", None));
        switches.push((WINDOWLESS_TABS_SWITCH, None));
    }
    if !options.allow_vendor_services {
        switches.extend(PRIVACY_SWITCHES.iter().map(|name| (*name, None)));
    }
    switches.push((
        "disable-features",
        Some(disable_features_value(
            !options.allow_vendor_services,
            options.mode != crate::cli::Mode::Window,
        )),
    ));
    if let Some(path) = &options.net_log {
        switches.push(("log-net-log", Some(path.to_string_lossy().into_owned())));
    }
    if options.mode != crate::cli::Mode::Window {
        switches.push(("ozone-platform", Some("headless".into())));
        if !has_display {
            switches.push(("use-angle", Some("swiftshader".into())));
            switches.push(("enable-unsafe-swiftshader", None));
        }
    } else if has_display {
        switches.push(("ozone-platform", Some("x11".into())));
    }
    switches
}

/// Returns the environment variables the helper sets before CEF starts, or
/// nothing when vendor services are allowed.
#[must_use]
pub fn environment(options: &CliOptions) -> Vec<(&'static str, &'static str)> {
    if options.allow_vendor_services {
        return Vec::new();
    }
    GOOGLE_API_ENV.iter().map(|name| (*name, "no")).collect()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::cli::Mode;

    /// Looks up the value of a switch, `Some(None)` for a valueless one.
    fn find<'a>(switches: &'a [Switch], name: &str) -> Option<&'a Option<String>> {
        switches
            .iter()
            .find(|(switch, _)| *switch == name)
            .map(|(_, value)| value)
    }

    /// The defaults carry every privacy switch.
    #[test]
    fn defaults_include_privacy_switches() {
        let switches = browser_switches(&CliOptions::default(), false);
        for name in PRIVACY_SWITCHES {
            assert_eq!(find(&switches, name), Some(&None), "{name}");
        }
    }

    /// Allowing vendor services drops the privacy switches and extra features.
    #[test]
    fn allow_vendor_services_removes_them() {
        let options = CliOptions {
            allow_vendor_services: true,
            ..CliOptions::default()
        };
        let switches = browser_switches(&options, false);
        for name in PRIVACY_SWITCHES {
            assert_eq!(find(&switches, name), None, "{name}");
        }
        assert_eq!(
            find(&switches, "disable-features"),
            Some(&Some(format!(
                "MediaRouter,Translate,{}",
                WINDOWLESS_DISABLED_FEATURES.join(",")
            )))
        );
        let window = CliOptions {
            allow_vendor_services: true,
            mode: Mode::Window,
            ..CliOptions::default()
        };
        assert_eq!(
            find(&browser_switches(&window, false), "disable-features"),
            Some(&Some("MediaRouter,Translate".to_string()))
        );
        assert!(environment(&options).is_empty());
    }

    /// There is exactly one `--disable-features`, merging the base and privacy lists.
    #[test]
    fn disable_features_is_merged_once() {
        let switches = browser_switches(&CliOptions::default(), false);
        let count = switches
            .iter()
            .filter(|(name, _)| *name == "disable-features")
            .count();
        assert_eq!(count, 1);
        let value = find(&switches, "disable-features")
            .cloned()
            .flatten()
            .unwrap();
        let names: Vec<&str> = value.split(',').collect();
        for feature in BASE_DISABLED_FEATURES
            .iter()
            .chain(PRIVACY_DISABLED_FEATURES)
            .chain(WINDOWLESS_DISABLED_FEATURES)
        {
            assert!(names.contains(feature), "{feature}");
        }
    }

    /// The net-log path becomes `log-net-log`.
    #[test]
    fn net_log_maps_to_log_net_log() {
        let options = CliOptions {
            net_log: Some(PathBuf::from("/n/log.json")),
            ..CliOptions::default()
        };
        let switches = browser_switches(&options, false);
        assert_eq!(
            find(&switches, "log-net-log"),
            Some(&Some("/n/log.json".to_string()))
        );
        assert_eq!(
            find(
                &browser_switches(&CliOptions::default(), false),
                "log-net-log"
            ),
            None
        );
    }

    /// The performance class override is passed with and without vendor services.
    #[test]
    fn performance_class_override_is_always_passed() {
        for allow_vendor_services in [false, true] {
            let options = CliOptions {
                allow_vendor_services,
                ..CliOptions::default()
            };
            let switches = browser_switches(&options, false);
            assert_eq!(
                find(&switches, PERFORMANCE_CLASS_SWITCH.0),
                Some(&Some(PERFORMANCE_CLASS_SWITCH.1.to_string()))
            );
        }
    }

    /// The Ozone platform and the software GL backend follow the display and the mode.
    #[test]
    fn ozone_platform_follows_display_and_mode() {
        let headless = browser_switches(&CliOptions::default(), false);
        assert_eq!(
            find(&headless, "ozone-platform"),
            Some(&Some("headless".to_string()))
        );
        assert_eq!(
            find(&headless, "use-angle"),
            Some(&Some("swiftshader".to_string()))
        );
        assert_eq!(find(&headless, "enable-unsafe-swiftshader"), Some(&None));
        let displayed = browser_switches(&CliOptions::default(), true);
        assert_eq!(
            find(&displayed, "ozone-platform"),
            Some(&Some("headless".to_string()))
        );
        assert_eq!(find(&displayed, "use-angle"), None);
        let offscreen = CliOptions {
            mode: Mode::Offscreen,
            ..CliOptions::default()
        };
        let offscreen_displayed = browser_switches(&offscreen, true);
        assert_eq!(
            find(&offscreen_displayed, "ozone-platform"),
            Some(&Some("headless".to_string()))
        );
        assert_eq!(find(&offscreen_displayed, "use-angle"), None);
        let window = CliOptions {
            mode: Mode::Window,
            ..CliOptions::default()
        };
        assert_eq!(
            find(&browser_switches(&window, true), "ozone-platform"),
            Some(&Some("x11".to_string()))
        );
        let windowed = browser_switches(&window, false);
        assert_eq!(find(&windowed, "ozone-platform"), None);
        assert_eq!(find(&windowed, "use-angle"), None);
    }

    /// Autoplay is always allowed; audio is muted and tabs are marked windowless
    /// only outside window mode.
    #[test]
    fn media_and_windowless_switches_follow_the_mode() {
        for allow_vendor_services in [false, true] {
            let headless = CliOptions {
                allow_vendor_services,
                ..CliOptions::default()
            };
            let switches = browser_switches(&headless, true);
            assert_eq!(
                find(&switches, AUTOPLAY_SWITCH.0),
                Some(&Some(AUTOPLAY_SWITCH.1.to_string()))
            );
            assert_eq!(find(&switches, "mute-audio"), Some(&None));
            assert_eq!(find(&switches, WINDOWLESS_TABS_SWITCH), Some(&None));
        }
        let window = CliOptions {
            mode: Mode::Window,
            ..CliOptions::default()
        };
        let switches = browser_switches(&window, true);
        assert_eq!(find(&switches, "mute-audio"), None);
        assert_eq!(find(&switches, WINDOWLESS_TABS_SWITCH), None);
        assert!(find(&switches, AUTOPLAY_SWITCH.0).is_some());
    }

    /// The Google API variables are set to `no` by default.
    #[test]
    fn environment_blanks_google_credentials() {
        let vars = environment(&CliOptions::default());
        assert_eq!(vars.len(), GOOGLE_API_ENV.len());
        assert!(vars.iter().all(|(_, value)| *value == "no"));
    }
}
