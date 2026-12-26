//! `browser.newContext`: disposable profiles of a script. Each context is a
//! fresh in-memory profile with cookies and storage of its own, and a device,
//! locale, time zone and user agent its pages emulate. Hosted browsers open
//! its pages through [`PageHost::open_context_page`](crate::host::PageHost);
//! a browser reached over the protocol uses browser contexts of its own.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Mutex, OnceCell};

use super::script::{Env, State};
use crate::browser::Browser;
use crate::cdp::Cdp;
use crate::error::{Error, Result};
use crate::page::Page;

/// The size of a hidden page when its context names no device or viewport.
const HEADLESS_SIZE: (u32, u32) = (1280, 800);

/// The largest width or height of a viewport.
const MOST_SIDE: u64 = 10_000;

/// How many contexts every run of this process made, which names their profiles.
static CONTEXTS_MADE: AtomicU64 = AtomicU64::new(0);

/// Held while a window is opened, closed or disposed with its context: the
/// browser crashes when one is closed while another is being made.
static WINDOW_WORK: Mutex<()> = Mutex::const_new(());

/// How long to wait for a closed page to be gone.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// A screen a page emulates.
#[derive(Clone, Debug, PartialEq)]
pub struct Viewport {
    /// Width in CSS pixels.
    pub width: u32,
    /// Height in CSS pixels.
    pub height: u32,
    /// Device pixels per CSS pixel.
    pub scale: f64,
    /// Whether it is a phone or tablet.
    pub mobile: bool,
}

/// What a context's pages emulate besides locale and time zone.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wanted {
    /// The screen, when a device or viewport was named.
    pub viewport: Option<Viewport>,
    /// The user agent, when a device or `userAgent` named one.
    pub user_agent: Option<String>,
}

/// A context a script made: pages that share a fresh in-memory profile.
pub(crate) struct Context {
    /// The host's name for the profile.
    pub partition: String,
    /// What its pages emulate.
    pub wanted: Wanted,
    /// The locale its pages emulate, or empty.
    pub locale: String,
    /// The time zone its pages emulate, or empty.
    pub timezone: String,
    /// Whether its pages are made without a tab.
    pub headless: bool,
    /// Whether it was closed.
    pub closed: bool,
    /// The ids of the pages open in it.
    pub pages: Vec<String>,
    /// The id of its browser context, once made, on a browser reached over the protocol.
    pub browser_context: Arc<OnceCell<String>>,
}

/// The device named `name`, ignoring case, spaces and dashes.
///
/// This is the one place a device table lives for scripts; it can be replaced
/// by the emulation module's presets without touching its callers.
#[must_use]
pub fn device_preset(name: &str) -> Option<Wanted> {
    let key: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_lowercase();
    let phone = |width, height, scale, agent: &str| Wanted {
        viewport: Some(Viewport {
            width,
            height,
            scale,
            mobile: true,
        }),
        user_agent: Some(agent.to_string()),
    };
    let iphone = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";
    let ipad = "Mozilla/5.0 (iPad; CPU OS 17_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.0 Mobile/15E148 Safari/604.1";
    let pixel = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Mobile Safari/537.36";
    match key.as_str() {
        "iphonese" => Some(phone(375, 667, 2.0, iphone)),
        "iphone15" | "iphone" => Some(phone(393, 852, 3.0, iphone)),
        "ipad" => Some(phone(820, 1180, 2.0, ipad)),
        "pixel8" | "pixel" => Some(phone(412, 915, 2.625, pixel)),
        "desktop" | "laptop" => Some(Wanted {
            viewport: Some(Viewport {
                width: 1280,
                height: 800,
                scale: 1.0,
                mobile: false,
            }),
            user_agent: None,
        }),
        _ => None,
    }
}

/// A side of a viewport from the options: absent gives `None`.
///
/// # Errors
/// That the side is not a whole number from 1 to 10000.
fn side(viewport: &Map<String, Value>, key: &str) -> std::result::Result<Option<u32>, String> {
    match viewport.get(key).filter(|value| !value.is_null()) {
        None => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|size| (1..=MOST_SIDE).contains(size))
            .and_then(|size| u32::try_from(size).ok())
            .map(Some)
            .ok_or_else(|| format!("viewport {key} must be a whole number from 1 to {MOST_SIDE}")),
    }
}

/// What the options of `newContext` ask a page to emulate.
///
/// # Errors
/// `newContext: ` and why the device or viewport was not understood.
pub fn resolve_wanted(options: &Value) -> std::result::Result<Wanted, String> {
    let mut wanted = Wanted::default();
    if let Some(name) = options.get("device").filter(|value| !value.is_null()) {
        let name = name
            .as_str()
            .ok_or_else(|| "newContext: device must be a name".to_string())?;
        wanted = device_preset(name).ok_or_else(|| {
            format!("newContext: unknown device {name}; try iPhone 15, iPhone SE, iPad, Pixel 8 or Desktop")
        })?;
    }
    if let Some(viewport) = options.get("viewport").and_then(Value::as_object) {
        let width = side(viewport, "width").map_err(|e| format!("newContext: {e}"))?;
        let height = side(viewport, "height").map_err(|e| format!("newContext: {e}"))?;
        if width.is_some() || height.is_some() {
            let held = wanted.viewport.clone().unwrap_or(Viewport {
                width: HEADLESS_SIZE.0,
                height: HEADLESS_SIZE.1,
                scale: 1.0,
                mobile: false,
            });
            wanted.viewport = Some(Viewport {
                width: width.unwrap_or(held.width),
                height: height.unwrap_or(held.height),
                ..held
            });
        }
    }
    if let Some(agent) = options.get("userAgent").and_then(Value::as_str) {
        wanted.user_agent = Some(agent.to_string());
    }
    Ok(wanted)
}

/// A string option of `newContext`, empty when absent.
fn text(options: &Value, key: &str) -> String {
    options
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// Makes a context from the options the script gave `newContext`.
///
/// # Errors
/// `InvalidArgument` (`newContext: ...`) when the device or viewport was not understood.
pub(crate) fn new_context(env: &Env, options: &Value) -> Result<Value> {
    let wanted = resolve_wanted(options).map_err(Error::InvalidArgument)?;
    let made = CONTEXTS_MADE.fetch_add(1, Ordering::SeqCst) + 1;
    let context = Context {
        partition: format!("context-{}-{made}", std::process::id()),
        wanted,
        locale: text(options, "locale"),
        timezone: text(options, "timezone"),
        headless: options.get("headless").and_then(Value::as_bool) != Some(false),
        closed: false,
        pages: Vec::new(),
        browser_context: Arc::new(OnceCell::new()),
    };
    let mut state = super::lock_state(env);
    state.contexts.push(context);
    Ok(json!({ "id": state.contexts.len() - 1 }))
}

/// What opening a page needs of its context, taken while a place is reserved.
struct Reservation {
    /// The profile's name.
    partition: String,
    /// What the page emulates.
    wanted: Wanted,
    /// Its locale.
    locale: String,
    /// Its time zone.
    timezone: String,
    /// Whether it has no tab.
    headless: bool,
    /// The context's browser context holder.
    browser_context: Arc<OnceCell<String>>,
}

/// Reserves a place for a page in the context `index`.
///
/// # Errors
/// That the context does not exist or is closed, or that the limit is reached.
fn reserve(state: &mut State, limit: usize, index: usize) -> Result<Reservation> {
    let context = state
        .contexts
        .get(index)
        .ok_or_else(|| Error::InvalidArgument("newPage: there is no such context".into()))?;
    if context.closed {
        return Err(Error::InvalidArgument(
            "newPage: the context is closed".into(),
        ));
    }
    if state.open >= limit {
        return Err(Error::InvalidArgument(format!(
            "newPage: {limit} pages are open already, which is the limit; close one first or give limit"
        )));
    }
    let held = Reservation {
        partition: context.partition.clone(),
        wanted: context.wanted.clone(),
        locale: context.locale.clone(),
        timezone: context.timezone.clone(),
        headless: context.headless,
        browser_context: context.browser_context.clone(),
    };
    state.open += 1;
    Ok(held)
}

/// The width and height of a hidden page for `wanted`.
fn size_of(wanted: &Wanted) -> (u32, u32) {
    wanted
        .viewport
        .as_ref()
        .map_or(HEADLESS_SIZE, |view| (view.width, view.height))
}

/// Opens a page in the context numbered `index`, once fewer than the run's
/// limit of pages are open, and sets it up.
///
/// # Errors
/// That the context is closed, that the limit is reached, or why the page
/// could not be made or set up.
pub(crate) async fn new_page(env: &Env, index: usize, tab: Option<&str>) -> Result<Value> {
    let held = {
        let mut state = super::lock_state(env);
        reserve(&mut state, env.script.options.limit, index)?
    };
    match open_and_setup(env, &held, tab).await {
        Ok(id) => {
            super::lock_state(env).contexts[index]
                .pages
                .push(id.clone());
            Ok(json!({ "page": id }))
        }
        Err(error) => {
            let mut state = super::lock_state(env);
            state.open = state.open.saturating_sub(1);
            Err(error)
        }
    }
}

/// Opens the page of `held` and gives it the emulation of its context.
async fn open_and_setup(env: &Env, held: &Reservation, tab: Option<&str>) -> Result<String> {
    let id = open_page(env, held, tab).await?;
    let setup = async {
        let page = env.browser.claim(&id).await?;
        emulate(&page, &held.wanted, &held.locale, &held.timezone).await
    }
    .await;
    if let Err(error) = setup {
        close_target(&env.browser, &id, !held.headless).await;
        return Err(Error::Page(format!("newPage: {error}")));
    }
    Ok(id)
}

/// Opens an empty page in the profile of `held`.
///
/// # Errors
/// Why the host or the browser could not open it.
async fn open_page(env: &Env, held: &Reservation, tab: Option<&str>) -> Result<String> {
    let _window = WINDOW_WORK.lock().await;
    let base = env.browser.page(tab).await?;
    if let Some(host) = env.browser.host().cloned() {
        let base_id = base.id().to_string();
        let partition = held.partition.clone();
        let size = size_of(&held.wanted);
        let shown = !held.headless;
        return tokio::task::spawn_blocking(move || {
            host.open_context_page(&base_id, &partition, size, shown)
        })
        .await
        .map_err(|error| Error::Page(format!("newPage: {error}")))?
        .map_err(|error| Error::Page(format!("newPage: {error}")));
    }
    let cdp = base.cdp().clone();
    let context = held
        .browser_context
        .get_or_try_init(|| async {
            let made = cdp
                .send(None, "Target.createBrowserContext", json!({}))
                .await
                .map_err(|error| {
                    Error::Page(format!(
                        "newContext: this browser cannot make contexts: {error}"
                    ))
                })?;
            made["browserContextId"]
                .as_str()
                .map(str::to_string)
                .ok_or_else(|| Error::Page("newContext: the browser made no context".into()))
        })
        .await?;
    refuse_without_monitor(&base).await?;
    let size = size_of(&held.wanted);
    let made = cdp
        .send(
            None,
            "Target.createTarget",
            json!({
                "url": "about:blank",
                "browserContextId": context,
                "newWindow": true,
                "width": size.0,
                "height": size.1,
            }),
        )
        .await?;
    made["targetId"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| Error::Page("newPage: the browser made no page".into()))
}

/// Refuses to open one more browser window while the desktop has no monitor, as
/// when the screen is asleep: Chromium places a new window next to the last one
/// and crashes when the screen it is on has no size. The first window is safe.
/// A browser that cannot tell its screens is let through.
///
/// # Errors
/// [`Error::Page`] when no monitor is on and a browser window is open already.
async fn refuse_without_monitor(base: &Page) -> Result<()> {
    let Ok(found) = base.call("Emulation.getScreenInfos", json!({})).await else {
        return Ok(());
    };
    if has_monitor(&found) || !has_window(base.cdp()).await? {
        return Ok(());
    }
    Err(Error::Page(
        "newPage: no monitor is on, and the browser cannot open a second window without one; wake the screen or run the browser headless".into(),
    ))
}

/// Whether an `Emulation.getScreenInfos` answer has a screen with a size.
fn has_monitor(found: &Value) -> bool {
    let Some(screens) = found["screenInfos"].as_array() else {
        return true;
    };
    screens
        .iter()
        .any(|screen| screen["availWidth"] != 0 && screen["availHeight"] != 0)
}

/// Whether any page lives in a browser window of its own, unlike the first page
/// of a hermit helper.
///
/// # Errors
/// Why the browser could not list its pages.
async fn has_window(cdp: &Cdp) -> Result<bool> {
    let listed = cdp.send(None, "Target.getTargets", json!({})).await?;
    let targets = listed["targetInfos"].as_array().into_iter().flatten();
    for target in targets.filter(|target| target["type"] == "page") {
        let window = json!({ "targetId": target["targetId"] });
        if cdp
            .send(None, "Browser.getWindowForTarget", window)
            .await
            .is_ok()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Gives `page` the screen, user agent, languages and time zone of its context.
///
/// # Errors
/// Why the browser refused one of the commands.
async fn emulate(page: &Page, wanted: &Wanted, locale: &str, timezone: &str) -> Result<()> {
    if let Some(view) = &wanted.viewport {
        page.call(
            "Emulation.setDeviceMetricsOverride",
            json!({
                "width": view.width,
                "height": view.height,
                "deviceScaleFactor": view.scale,
                "mobile": view.mobile,
            }),
        )
        .await?;
    }
    if wanted.user_agent.is_some() || !locale.is_empty() {
        let agent = match &wanted.user_agent {
            Some(agent) => agent.clone(),
            None => page
                .eval("navigator.userAgent")
                .await
                .ok()
                .and_then(|value| value.as_str().map(String::from))
                .unwrap_or_default(),
        };
        let mut params = json!({ "userAgent": agent });
        if !locale.is_empty() {
            params["acceptLanguage"] = json!(locale);
        }
        page.call("Emulation.setUserAgentOverride", params).await?;
    }
    if !locale.is_empty() {
        page.call("Emulation.setLocaleOverride", json!({ "locale": locale }))
            .await
            .map_err(|error| Error::Page(format!("newContext: locale {locale}: {error}")))?;
    }
    if !timezone.is_empty() {
        page.call(
            "Emulation.setTimezoneOverride",
            json!({ "timezoneId": timezone }),
        )
        .await
        .map_err(|error| Error::Page(format!("newContext: timezone {timezone}: {error}")))?;
    }
    Ok(())
}

/// Closes the target `id` and waits until the browser reports it destroyed, at
/// most [`CLOSE_WAIT`]. `Target.closeTarget` answers before the page is gone,
/// and disposing the context of a page still closing crashes the helper when
/// the next context is made.
async fn close_window(cdp: &Cdp, id: &str) {
    let mut events = cdp.subscribe();
    let _ = cdp
        .send(
            None,
            "Target.setDiscoverTargets",
            json!({ "discover": true }),
        )
        .await;
    let closed = cdp
        .send(None, "Target.closeTarget", json!({ "targetId": id }))
        .await;
    if closed.is_err() {
        return;
    }
    let destroyed = async {
        loop {
            match events.recv().await {
                Ok(event)
                    if event.method == "Target.targetDestroyed"
                        && event.params["targetId"] == id =>
                {
                    break;
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    };
    let _ = tokio::time::timeout(CLOSE_WAIT, destroyed).await;
}

/// Closes the page `id` a context made, through the host or by closing its
/// target, and forgets it.
async fn close_target(browser: &Browser, id: &str, shown: bool) {
    let _window = WINDOW_WORK.lock().await;
    if let Some(host) = browser.host().cloned() {
        let owned = id.to_string();
        let _ = tokio::task::spawn_blocking(move || host.close_context_page(&owned, shown)).await;
    } else if let Ok(page) = browser.page(Some(id)).await {
        close_window(page.cdp(), id).await;
    }
    browser.release(id);
}

/// Closes one page of a context and gives its place back to the run.
pub(crate) async fn close_page(env: &Env, index: usize, page: &str) {
    let shown = {
        let mut state = super::lock_state(env);
        let Some(context) = state.contexts.get_mut(index) else {
            return;
        };
        let Some(at) = context.pages.iter().position(|open| open == page) else {
            return;
        };
        context.pages.remove(at);
        let shown = !context.headless;
        state.open = state.open.saturating_sub(1);
        shown
    };
    close_target(&env.browser, page, shown).await;
}

/// Closes a context and every page it still has open.
pub(crate) async fn close_context(env: &Env, index: usize) {
    let (pages, shown, holder) = {
        let mut state = super::lock_state(env);
        let Some(context) = state.contexts.get_mut(index) else {
            return;
        };
        if context.closed {
            return;
        }
        context.closed = true;
        let pages = std::mem::take(&mut context.pages);
        let shown = !context.headless;
        let holder = context.browser_context.clone();
        state.open = state.open.saturating_sub(pages.len());
        (pages, shown, holder)
    };
    for page in &pages {
        close_target(&env.browser, page, shown).await;
    }
    let _window = WINDOW_WORK.lock().await;
    if let (Some(context), Ok(base)) = (holder.get(), env.browser.active().await) {
        let _ = base
            .cdp()
            .send(
                None,
                "Target.disposeBrowserContext",
                json!({ "browserContextId": context }),
            )
            .await;
    }
}

/// Closes every context the script left open.
pub(crate) async fn close_all(env: &Env) {
    let count = super::lock_state(env).contexts.len();
    for index in 0..count {
        close_context(env, index).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Device names ignore case, spaces and dashes.
    #[test]
    fn devices_are_found_by_name() {
        let phone = device_preset("iPhone 15").unwrap();
        assert_eq!(phone.viewport.as_ref().map(|v| v.width), Some(393));
        assert!(device_preset("pixel-8").is_some());
        assert!(device_preset("toaster").is_none());
    }

    /// A viewport overrides a device's size and keeps its other settings.
    #[test]
    fn options_resolve_to_a_screen() {
        let wanted = resolve_wanted(
            &json!({"device": "iPad", "viewport": {"width": 500}, "userAgent": "x"}),
        )
        .unwrap();
        let view = wanted.viewport.unwrap();
        assert_eq!((view.width, view.height, view.mobile), (500, 1180, true));
        assert_eq!(wanted.user_agent.as_deref(), Some("x"));
        assert!(
            resolve_wanted(&json!({"device": "toaster"}))
                .unwrap_err()
                .contains("unknown device")
        );
        assert!(resolve_wanted(&json!({"viewport": {"width": 0}})).is_err());
        assert_eq!(resolve_wanted(&json!({})).unwrap(), Wanted::default());
    }
}
