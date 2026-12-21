//! Device emulation and viewport size, for the `emulate` and `resize` tools.
//!
//! What is emulated is kept per page and sent again whenever the page's main
//! frame navigates, so it stays through navigation. An embedder whose pane was
//! resized asks for it to be sent again with [`ToolSet::reapply_emulation`].

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::answer::Caller;
use crate::cdp::lock;
use crate::controls::{page_of, tool};
use crate::devices::{self, Emulated, Emulation, VIEWPORT_LIMITS};
use crate::diff::DiffMode;
use crate::error::{Error, Result};
use crate::ext::Body;
use crate::page::Page;
use crate::tools::{ToolDef, ToolSet};

/// The script that reports what the page sees of the emulation.
const EMULATED_SCRIPT: &str = "({ width: window.innerWidth, height: window.innerHeight, ratio: window.devicePixelRatio, touch: navigator.maxTouchPoints, agent: navigator.userAgent })";

/// The script that reports the size the page has.
const SIZE_SCRIPT: &str = "({ width: window.innerWidth, height: window.innerHeight })";

/// What is remembered about one page: what is emulated.
#[derive(Default)]
pub(crate) struct State {
    /// What the tools made the page emulate.
    wanted: Mutex<Emulation>,
}

impl State {
    /// What is emulated now.
    fn get(&self) -> Emulation {
        lock(&self.wanted).clone()
    }

    /// Remembers what is emulated.
    fn set(&self, wanted: Emulation) {
        *lock(&self.wanted) = wanted;
    }
}

/// Starts listening to `page`, just attached: when its main frame navigates,
/// what is emulated is sent again.
pub(crate) async fn start(page: &Page) {
    let mut events = page.cdp().subscribe();
    let session = page.session().to_string();
    let weak = Arc::downgrade(&page.inner);
    tokio::spawn(async move {
        loop {
            let event = match events.recv().await {
                Ok(event) => event,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => break,
            };
            let main_frame = event.params["frame"].get("parentId").is_none();
            let navigated = event.method == "Page.frameNavigated" && main_frame;
            if !navigated || event.session_id.as_deref() != Some(session.as_str()) {
                continue;
            }
            let Some(inner) = weak.upgrade() else {
                break;
            };
            let page = Page {
                inner,
                quick: false,
                diff: DiffMode::Full,
            };
            let _ = send_again(&page).await;
        }
    });
}

/// Sends what is remembered as emulated to the page again, unless nothing is.
///
/// # Errors
/// Fails when the browser refuses a command.
async fn send_again(page: &Page) -> Result<()> {
    let wanted = page.ext().emulation.get();
    if wanted == Emulation::default() {
        return Ok(());
    }
    apply(page, wanted).await
}

/// Sends `wanted` to the page and remembers it.
///
/// # Errors
/// Fails when the browser refuses a command.
async fn apply(page: &Page, wanted: Emulation) -> Result<()> {
    match &wanted.viewport {
        Some(viewport) => {
            page.call(
                "Emulation.setDeviceMetricsOverride",
                devices::metrics(viewport),
            )
            .await?;
        }
        None => {
            page.call("Emulation.clearDeviceMetricsOverride", json!({}))
                .await?;
        }
    }
    page.call(
        "Emulation.setTouchEmulationEnabled",
        devices::touch(&wanted),
    )
    .await?;
    page.call(
        "Emulation.setUserAgentOverride",
        json!({ "userAgent": wanted.user_agent.clone().unwrap_or_default() }),
    )
    .await?;
    page.ext().emulation.set(wanted);
    Ok(())
}

impl ToolSet {
    /// The viewport size the tools made the page `page` emulate, in CSS
    /// pixels; nothing when the viewport follows the pane or the page is
    /// unknown.
    pub async fn emulated_viewport(&self, page: &str) -> Option<(u32, u32)> {
        let page = self.browser().page(Some(page)).await.ok()?;
        let wanted = page.ext().emulation.get();
        wanted
            .viewport
            .map(|viewport| (viewport.width, viewport.height))
    }

    /// Sends what is emulated on the page `page` to it again, to be called
    /// after the pane was resized, which the browser answers by dropping the
    /// size. Does nothing when nothing is emulated or the page is unknown.
    pub async fn reapply_emulation(&self, page: &str) {
        if let Ok(page) = self.browser().page(Some(page)).await {
            let _ = send_again(&page).await;
        }
    }
}

/// The tools of this family for the tool listing.
pub(crate) fn definitions() -> Vec<ToolDef> {
    let limits =
        json!({ "type": "integer", "minimum": VIEWPORT_LIMITS[0], "maximum": VIEWPORT_LIMITS[1] });
    vec![
        tool(
            "resize",
            "Set the size of the page's viewport, in CSS pixels, by emulation, such as to test a narrow layout. The size stays through navigation and through the pane being resized, and screenshots have that size. Give `reset` as true to follow the pane again. It sets a plain desktop viewport (pixel ratio of the pane, not mobile); see emulate for devices.",
            json!({
                "width": limits,
                "height": limits,
                "reset": { "type": "boolean" },
            }),
            &[],
        ),
        tool(
            "emulate",
            "Emulate a device for the page: give a `device` preset (`iphone-se`, `iphone-15`, `ipad`, `pixel-8`, `desktop-1280`, `desktop-1440`, `desktop-1920`; `iphone`, `pixel` and `desktop` are shortcuts), and/or `width` and `height` (100 to 4000 CSS pixels), `device_scale_factor` (up to 5), `mobile` (mobile layout, meta viewport honoured, touch events present) and `user_agent` (an empty string restores the browser's own). A `device` replaces all earlier emulation; other fields change just what they name. With no arguments it says what is emulated; `reset` true clears everything, the user agent too. The size and user agent stay through navigation, and the viewport stays through the pane being resized. Limits: the engine is still Chromium, so a Safari user agent changes only the header and `navigator.userAgent`, not rendering or client hints (`navigator.userAgentData`); touch is emulated as touch event support, and clicks are still sent as mouse events.",
            json!({
                "device": { "type": "string", "description": "A preset: iphone-se, iphone-15, ipad, pixel-8, desktop-1280, desktop-1440, desktop-1920, or iphone, pixel, desktop." },
                "width": limits,
                "height": limits,
                "device_scale_factor": { "type": "number", "exclusiveMinimum": 0, "maximum": 5 },
                "mobile": { "type": "boolean" },
                "user_agent": { "type": "string", "description": "The user agent string to send; empty restores the browser's own." },
                "reset": { "type": "boolean", "description": "Clear all emulation." },
            }),
            &[],
        ),
    ]
}

/// Runs `name` when it is a tool of this family; nothing otherwise.
pub(crate) async fn call(
    set: &ToolSet,
    _caller: &Caller,
    name: &str,
    args: &Value,
) -> Option<Result<Body>> {
    match name {
        "resize" => Some(resize(set, args).await),
        "emulate" => Some(emulate(set, args).await),
        _ => None,
    }
}

/// Whether `args` holds `name` as the boolean true.
fn flag(args: &Value, name: &str) -> bool {
    args.get(name) == Some(&Value::Bool(true))
}

/// A JSON value as text: a string as it is, anything else as JSON.
fn shown(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_string)
}

/// The size the page has now, kept within the viewport limits; 1280 by 800
/// when it cannot be read.
async fn pane_size(page: &Page) -> (u32, u32) {
    let side = |value: &Value, fallback: u32| {
        value.as_f64().map_or(fallback, |number| {
            number
                .round()
                .clamp(VIEWPORT_LIMITS[0] as f64, VIEWPORT_LIMITS[1] as f64) as u32
        })
    };
    match page.eval(SIZE_SCRIPT).await {
        Ok(found) if found.get("width").is_some() && found.get("height").is_some() => {
            (side(&found["width"], 1280), side(&found["height"], 800))
        }
        _ => (1280, 800),
    }
}

/// `resize`: sets the size of the viewport by emulation, or gives it back to
/// the pane with `reset`.
///
/// # Errors
/// Fails for a size outside the limits, an unknown tab or a refused command.
async fn resize(set: &ToolSet, args: &Value) -> Result<Body> {
    let page = page_of(set, args).await?;
    let mut wanted = page.ext().emulation.get();
    if flag(args, "reset") {
        wanted.viewport = None;
        apply(&page, wanted).await?;
        return Ok(Body::text("The viewport follows the pane again."));
    }
    let (low, high) = (VIEWPORT_LIMITS[0], VIEWPORT_LIMITS[1]);
    let sides = args
        .get("width")
        .and_then(devices::side)
        .zip(args.get("height").and_then(devices::side));
    let Some((width, height)) = sides else {
        return Err(Error::InvalidArgument(format!(
            "give width and height as whole numbers from {low} to {high}, or reset as true"
        )));
    };
    wanted.viewport = Some(Emulated {
        width,
        height,
        device_scale_factor: 0.0,
        mobile: false,
    });
    apply(&page, wanted).await?;
    let found = page.eval(SIZE_SCRIPT).await?;
    Ok(Body::text(format!(
        "The viewport is {width} by {height}; the page reports {} by {}.",
        shown(&found["width"]),
        shown(&found["height"])
    )))
}

/// `emulate`: a device preset, or a viewport, pixel ratio, mobile mode and
/// user agent; `reset` clears all of them, and no arguments say what is
/// emulated.
///
/// # Errors
/// Fails for an invalid field, an unknown tab or a refused command.
async fn emulate(set: &ToolSet, args: &Value) -> Result<Body> {
    let page = page_of(set, args).await?;
    if flag(args, "reset") {
        apply(&page, Emulation::default()).await?;
        return Ok(Body::text(
            "Emulation cleared: the viewport follows the pane and the user agent is the browser's own.",
        ));
    }
    let asked = [
        "device",
        "width",
        "height",
        "device_scale_factor",
        "mobile",
        "user_agent",
    ]
    .iter()
    .any(|name| args.get(*name).is_some());
    let current = page.ext().emulation.get();
    if !asked {
        return Ok(Body::text(format!(
            "Emulating: {}.",
            devices::describe(&current)
        )));
    }
    let needs_pane = current.viewport.is_none() && args.get("device").is_none();
    let pane = if needs_pane {
        pane_size(&page).await
    } else {
        (0, 0)
    };
    let wanted = devices::resolve(args, &current, pane).map_err(Error::InvalidArgument)?;
    let described = devices::describe(&wanted);
    apply(&page, wanted).await?;
    let seen = match page.eval(EMULATED_SCRIPT).await {
        Ok(found) if found.get("width").is_some() => format!(
            " The page reports {} by {}, pixel ratio {}, {} touch points, user agent \"{}\".",
            shown(&found["width"]),
            shown(&found["height"]),
            shown(&found["ratio"]),
            shown(&found["touch"]),
            shown(&found["agent"])
        ),
        _ => String::new(),
    };
    Ok(Body::text(format!(
        "Emulating: {described}. It stays through navigation and pane resizes.{seen} Only the page's view changes: the engine is still Chromium, so layout, features and client hints stay Chromium's."
    )))
}
