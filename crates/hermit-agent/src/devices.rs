//! Device presets and the pure rules of emulation: what a request for a
//! device, a size or a user agent comes to, and the protocol parameters that
//! carry it out.

use serde_json::{Value, json};

/// The smallest and the largest a viewport side may be, in pixels.
pub(crate) const VIEWPORT_LIMITS: [i64; 2] = [100, 4000];

/// The largest device pixel ratio accepted.
const MOST_RATIO: f64 = 5.0;

/// The longest user agent accepted, in UTF-16 units.
const MOST_AGENT: usize = 500;

/// The user agent of an iPhone.
const IPHONE_AGENT: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";

/// The user agent of an iPad.
const IPAD_AGENT: &str = "Mozilla/5.0 (iPad; CPU OS 17_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.5 Mobile/15E148 Safari/604.1";

/// The user agent of a Pixel.
const PIXEL_AGENT: &str = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Mobile Safari/537.36";

/// The names that work for `device`, for messages.
const DEVICE_NAMES: &str = "iphone-se, iphone-15, ipad, pixel-8, desktop-1280, desktop-1440, desktop-1920, iphone, pixel, desktop";

/// A viewport that is emulated.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Emulated {
    /// The viewport width in CSS pixels.
    pub width: u32,
    /// The viewport height in CSS pixels.
    pub height: u32,
    /// Device pixels per CSS pixel; 0 follows the pane.
    pub device_scale_factor: f64,
    /// Whether the page is shown as on a phone.
    pub mobile: bool,
}

/// What is emulated on a page: the viewport and the user agent.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Emulation {
    /// The viewport, or nothing when it follows the pane.
    pub viewport: Option<Emulated>,
    /// The user agent, or nothing for the browser's own.
    pub user_agent: Option<String>,
}

/// Builds a viewport.
fn view(width: u32, height: u32, device_scale_factor: f64, mobile: bool) -> Emulated {
    Emulated {
        width,
        height,
        device_scale_factor,
        mobile,
    }
}

/// The device preset of a name, aliases and capitals included, with its user
/// agent; `None` for an unknown name.
pub(crate) fn preset(name: &str) -> Option<(Emulated, Option<&'static str>)> {
    let lower = name.to_lowercase();
    let canonical = match lower.as_str() {
        "iphone" => "iphone-15",
        "pixel" => "pixel-8",
        "desktop" => "desktop-1440",
        other => other,
    };
    match canonical {
        "iphone-se" => Some((view(375, 667, 2.0, true), Some(IPHONE_AGENT))),
        "iphone-15" => Some((view(393, 852, 3.0, true), Some(IPHONE_AGENT))),
        "ipad" => Some((view(820, 1180, 2.0, true), Some(IPAD_AGENT))),
        "pixel-8" => Some((view(412, 915, 2.625, true), Some(PIXEL_AGENT))),
        "desktop-1280" => Some((view(1280, 800, 1.0, false), None)),
        "desktop-1440" => Some((view(1440, 900, 1.0, false), None)),
        "desktop-1920" => Some((view(1920, 1080, 1.0, false), None)),
        _ => None,
    }
}

/// A whole number within the viewport limits from a JSON number, or nothing.
pub(crate) fn side(value: &Value) -> Option<u32> {
    let number = match value.as_i64() {
        Some(whole) => whole,
        None => {
            let float = value.as_f64()?;
            if float.fract() != 0.0 || !float.is_finite() || float.abs() > 1e15 {
                return None;
            }
            float as i64
        }
    };
    if (VIEWPORT_LIMITS[0]..=VIEWPORT_LIMITS[1]).contains(&number) {
        u32::try_from(number).ok()
    } else {
        None
    }
}

/// Works out what to emulate from what an agent asked for and what is
/// emulated now.
///
/// A `device` replaces everything, the user agent too; the other fields change
/// what is there. `pane` is the size the page has now, used when only a ratio
/// or `mobile` is given.
///
/// # Errors
/// Returns the message for the agent when a field is not valid.
pub(crate) fn resolve(
    args: &Value,
    current: &Emulation,
    pane: (u32, u32),
) -> Result<Emulation, String> {
    let mut viewport = current.viewport.clone();
    let mut user_agent = current.user_agent.clone();
    if let Some(device) = args.get("device") {
        let name = device.as_str().unwrap_or_default();
        let (found, agent) =
            preset(name).ok_or_else(|| format!("unknown device; use one of {DEVICE_NAMES}"))?;
        viewport = Some(found);
        user_agent = agent.map(str::to_string);
    }
    let touched = ["width", "height", "device_scale_factor", "mobile"]
        .iter()
        .any(|name| args.get(*name).is_some());
    if touched {
        let mut shown = viewport.unwrap_or_else(|| view(pane.0, pane.1, 0.0, false));
        let width = args.get("width").map_or(Some(shown.width), side);
        let height = args.get("height").map_or(Some(shown.height), side);
        let (Some(width), Some(height)) = (width, height) else {
            return Err(format!(
                "give width and height as whole numbers from {} to {}",
                VIEWPORT_LIMITS[0], VIEWPORT_LIMITS[1]
            ));
        };
        shown.width = width;
        shown.height = height;
        if let Some(ratio) = args.get("device_scale_factor") {
            match ratio.as_f64() {
                Some(ratio) if ratio > 0.0 && ratio <= MOST_RATIO => {
                    shown.device_scale_factor = ratio;
                }
                _ => {
                    return Err(format!(
                        "give device_scale_factor as a number above 0 and up to {MOST_RATIO}"
                    ));
                }
            }
        }
        if let Some(mobile) = args.get("mobile") {
            shown.mobile = mobile
                .as_bool()
                .ok_or_else(|| "give mobile as true or false".to_string())?;
        }
        viewport = Some(shown);
    }
    if let Some(agent) = args.get("user_agent") {
        match agent.as_str() {
            Some(text) if text.encode_utf16().count() <= MOST_AGENT => {
                user_agent = if text.is_empty() {
                    None
                } else {
                    Some(text.to_string())
                };
            }
            _ => return Err("give user_agent as text of at most 500 characters".to_string()),
        }
    }
    Ok(Emulation {
        viewport,
        user_agent,
    })
}

/// Says what is emulated, as one sentence.
pub(crate) fn describe(state: &Emulation) -> String {
    let view = match &state.viewport {
        Some(viewport) => {
            let ratio = if viewport.device_scale_factor == 0.0 {
                "of the pane".to_string()
            } else {
                viewport.device_scale_factor.to_string()
            };
            format!(
                "viewport {} by {}, pixel ratio {}, {}",
                viewport.width,
                viewport.height,
                ratio,
                if viewport.mobile {
                    "mobile"
                } else {
                    "not mobile"
                }
            )
        }
        None => "viewport follows the pane".to_string(),
    };
    let agent = match state.user_agent.as_deref() {
        Some(text) if !text.is_empty() => format!("\"{text}\""),
        _ => "is the browser's own".to_string(),
    };
    format!("{view}; user agent {agent}")
}

/// The parameters of `Emulation.setDeviceMetricsOverride` for a viewport.
pub(crate) fn metrics(viewport: &Emulated) -> Value {
    json!({
        "width": viewport.width,
        "height": viewport.height,
        "deviceScaleFactor": viewport.device_scale_factor,
        "mobile": viewport.mobile,
        "screenWidth": viewport.width,
        "screenHeight": viewport.height,
    })
}

/// The parameters of `Emulation.setTouchEmulationEnabled` for what is
/// emulated: touch only on a mobile viewport.
pub(crate) fn touch(state: &Emulation) -> Value {
    match &state.viewport {
        Some(viewport) if viewport.mobile => json!({ "enabled": true, "maxTouchPoints": 5 }),
        _ => json!({ "enabled": false }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device replaces the viewport and the user agent.
    #[test]
    fn device_replaces_all() {
        let state = resolve(
            &json!({"device": "iPhone"}),
            &Emulation::default(),
            (800, 600),
        )
        .unwrap();
        assert_eq!(state.viewport, Some(view(393, 852, 3.0, true)));
        assert_eq!(state.user_agent.as_deref(), Some(IPHONE_AGENT));
        assert!(resolve(&json!({"device": "nokia"}), &Emulation::default(), (1, 1)).is_err());
    }

    /// Sides must be whole numbers within limits; integral floats count.
    #[test]
    fn validates_sides() {
        let state = resolve(&json!({"width": 500.0}), &Emulation::default(), (800, 600)).unwrap();
        assert_eq!(
            state.viewport.map(|v| (v.width, v.height)),
            Some((500, 600))
        );
        let error = resolve(&json!({"width": 50}), &Emulation::default(), (800, 600)).unwrap_err();
        assert_eq!(
            error,
            "give width and height as whole numbers from 100 to 4000"
        );
        assert!(resolve(&json!({"height": 500.5}), &Emulation::default(), (800, 600)).is_err());
    }

    /// The sentence prints ratios without a trailing zero.
    #[test]
    fn describes() {
        let mut state = Emulation::default();
        assert_eq!(
            describe(&state),
            "viewport follows the pane; user agent is the browser's own"
        );
        state.viewport = Some(view(412, 915, 2.0, true));
        assert!(describe(&state).contains("pixel ratio 2, mobile"));
        state.viewport = Some(view(100, 100, 0.0, false));
        assert!(describe(&state).contains("pixel ratio of the pane, not mobile"));
    }

    /// Touch follows the mobile flag.
    #[test]
    fn touch_follows_mobile() {
        let mut state = Emulation::default();
        assert_eq!(touch(&state), json!({"enabled": false}));
        state.viewport = Some(view(393, 852, 3.0, true));
        assert_eq!(touch(&state)["maxTouchPoints"], 5);
    }
}
