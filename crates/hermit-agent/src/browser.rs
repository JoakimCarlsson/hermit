//! The browser: tab bookkeeping on top of one CDP connection.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::cdp::{Cdp, lock};
use crate::diff::DiffMode;
use crate::downloads::{self, Downloads};
use crate::error::{Error, Result};
use crate::ext::Shared;
use crate::host::{self, HostFeed, PageHost};
use crate::page::{Outcome, Page};

/// Summary of one open tab.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TabInfo {
    /// Tab id (the CDP target id).
    pub id: String,
    /// Page title.
    pub title: String,
    /// Current URL.
    pub url: String,
    /// Whether this is the tab tools act on by default.
    pub active: bool,
    /// Whether this connection owns the tab (opened or adopted it).
    pub owned: bool,
}

/// Command line switch that marks a hermit helper in headless or offscreen
/// mode, whose tabs are windowless; `SystemInfo.getInfo` shows it.
const WINDOWLESS_TABS_SWITCH: &str = "--hermit-windowless-tabs";

/// How long to wait for the tab a `window.open` created.
const WINDOWLESS_OPEN_WAIT: Duration = Duration::from_secs(5);

/// How long to wait for a closed page to be gone.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// Pause between two looks for a popup.
const POPUP_LOOK: Duration = Duration::from_millis(50);

/// Start of the address of a tab a connection opens for itself with
/// `window.open`, which tells every connection that the tab is no popup of the
/// page it came from; a nonce follows it.
const OWN_TAB_URL: &str = "about:blank#hermit-tab-";

/// The most popup notices kept for the next tool answer.
const MOST_NOTICES: usize = 8;

/// A popup that is not the active tab yet and was not told of.
struct Popup {
    /// Target id of the popup.
    id: String,
    /// Whether a script received it from `waitForPopup`.
    taken: bool,
}

/// Tab bookkeeping.
#[derive(Default)]
struct BrowserState {
    /// Attached pages by target id.
    pages: HashMap<String, Page>,
    /// Target id of the active tab.
    active: Option<String>,
    /// Ids of the tabs this connection created, oldest first.
    created: Vec<String>,
    /// Ids of pre-existing tabs this connection took over with
    /// [`Browser::adopt`]; owned, but not closed at the end.
    adopted: HashSet<String>,
    /// Whether the browser opens windowless tabs for `window.open`, once known.
    windowless_tabs: Option<bool>,
    /// Whether every page of the connection counts as owned, as for a
    /// browser an embedder hosts.
    owns_all: bool,
    /// The tab that opened each popup this connection took over, by the
    /// target id of the popup.
    openers: HashMap<String, String>,
    /// Ids of tabs opened from another tab that are no popups of this
    /// connection: those another connection opened for itself, and those a
    /// tab had opened before it was adopted.
    foreign: HashSet<String>,
    /// Popups waiting to become active and to be told of, oldest first.
    fresh: Vec<Popup>,
    /// How many [`Hold`]s keep popups from becoming active.
    holds: usize,
    /// What happened to popups since the last tool answer.
    notices: Vec<String>,
}

impl BrowserState {
    /// Whether this connection owns tab `id` (created, adopted or hosted it).
    fn owns(&self, id: &str) -> bool {
        self.owns_all || self.created.iter().any(|c| c == id) || self.adopted.contains(id)
    }

    /// Keeps `text` for the next tool answer, dropping the oldest notice when
    /// there are too many.
    fn note(&mut self, text: String) {
        if self.notices.len() == MOST_NOTICES {
            self.notices.remove(0);
        }
        self.notices.push(text);
    }

    /// Takes over the tabs in `targets` that a tab of this connection opened.
    /// A popup is owned the way its opener is, so it is closed at the end only
    /// when its opener is.
    ///
    /// A tab that cannot reach its opener and has no address yet may be one a
    /// connection opens for itself, so it is left for a later look.
    fn take_popups(&mut self, targets: &[Value]) {
        for target in targets {
            let (Some(id), Some(opener)) =
                (target["targetId"].as_str(), target["openerId"].as_str())
            else {
                continue;
            };
            let url = target["url"].as_str().unwrap_or_default();
            let unclear = url.is_empty() && target["canAccessOpener"] != true;
            if unclear
                || url.starts_with(OWN_TAB_URL)
                || !self.owns(opener)
                || self.owns(id)
                || self.foreign.contains(id)
            {
                continue;
            }
            if self.created.iter().any(|c| c == opener) {
                self.created.push(id.to_string());
            } else {
                self.adopted.insert(id.to_string());
            }
            self.openers.insert(id.to_string(), opener.to_string());
            self.fresh.push(Popup {
                id: id.to_string(),
                taken: false,
            });
        }
    }

    /// The tab to make active after `gone` closed: the nearest of its openers
    /// that is owned and in `live`, else the first owned tab in `live`.
    fn successor(&self, gone: &str, live: &[String]) -> Option<String> {
        let usable = |id: &str| id != gone && self.owns(id) && live.iter().any(|l| l == id);
        std::iter::successors(self.openers.get(gone), |id| self.openers.get(*id))
            .find(|id| usable(id))
            .or_else(|| live.iter().find(|id| usable(id)))
            .cloned()
    }

    /// Replaces an active tab that is no longer in `live`, and tells of it
    /// when it was a popup.
    fn replace_gone_active(&mut self, live: &[String]) {
        let gone = match &self.active {
            Some(active) if live.contains(active) => return,
            Some(active) => active.clone(),
            None => String::new(),
        };
        self.active = self.successor(&gone, live);
        if let (true, Some(now)) = (self.openers.contains_key(&gone), &self.active) {
            let text = format!("popup closed: tab {gone}; the active tab is {now}");
            self.note(text);
        }
    }

    /// Makes the waiting popups in `live` active, each when its opener is the
    /// active tab, and tells of them; does nothing while popups are held.
    fn show_popups(&mut self, live: &[String]) {
        if self.holds > 0 {
            return;
        }
        for popup in std::mem::take(&mut self.fresh) {
            let id = popup.id;
            if !live.contains(&id) {
                continue;
            }
            let opener = self.openers.get(&id).cloned().unwrap_or_default();
            let place = if self.active.as_ref() == Some(&opener) {
                self.active = Some(id.clone());
                "it is now the active tab"
            } else {
                "pass tab to act on it"
            };
            self.note(format!(
                "popup opened: tab {id}, from tab {opener}; {place}"
            ));
        }
    }
}

/// Keeps popups from becoming active until dropped, so that what runs meanwhile
/// stays on its tab.
pub(crate) struct Hold {
    /// The tabs of the connection.
    state: Arc<Mutex<BrowserState>>,
}

impl Drop for Hold {
    /// Lets popups become active again.
    fn drop(&mut self) {
        lock(&self.state).holds -= 1;
    }
}

/// Starts a task noting the tabs that connections open for themselves, so that
/// they are never taken for popups.
///
/// # Errors
/// Fails when the browser does not report its targets.
async fn follow_own_tabs(cdp: &Cdp, state: Arc<Mutex<BrowserState>>) -> Result<()> {
    let mut rx = cdp.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let info = &event.params["targetInfo"];
                    if let (Some(url), Some(id)) = (info["url"].as_str(), info["targetId"].as_str())
                        && url.starts_with(OWN_TAB_URL)
                    {
                        lock(&state).foreign.insert(id.to_string());
                    }
                }
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    });
    cdp.send(None, "Target.setDiscoverTargets", json!({"discover": true}))
        .await?;
    Ok(())
}

/// Starts a task feeding the browser's download events into `downloads`.
fn follow_downloads(cdp: &Cdp, downloads: Arc<Downloads>) {
    let mut rx = cdp.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(ev) if ev.session_id.is_none() => downloads.handle(&ev),
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    });
}

/// A connection to one browser, reachable at any CDP endpoint.
#[derive(Clone)]
pub struct Browser {
    /// The browser websocket.
    cdp: Cdp,
    /// Tabs.
    state: Arc<Mutex<BrowserState>>,
    /// Download bookkeeping shared with the pages.
    downloads: Arc<Downloads>,
    /// The program that owns the pages, for a hosted browser.
    host: Option<Arc<dyn PageHost>>,
    /// What the pages and tool calls of the connection share.
    shared: Arc<Shared>,
    /// Held while the first tab is made, so that calls running side by side
    /// share one.
    first_tab: Arc<tokio::sync::Mutex<()>>,
}

impl Browser {
    /// Connects to a CDP endpoint: `http://127.0.0.1:PORT` (resolved through
    /// `/json/version`), `host:port`, or a `ws://` URL.
    ///
    /// The connection owns no tab yet: tabs that exist are left to their
    /// users until [`Browser::adopt`], and the first tool that needs a tab
    /// opens a blank one. Downloads are not redirected until
    /// [`Browser::set_download_dir`] is called.
    ///
    /// # Errors
    /// Fails when the endpoint is unreachable or the handshake fails.
    pub async fn connect(endpoint: &str) -> Result<Browser> {
        let cdp = Cdp::connect(endpoint).await?;
        let downloads = Arc::new(Downloads::new(downloads::default_dir()));
        follow_downloads(&cdp, downloads.clone());
        let state = Arc::new(Mutex::new(BrowserState::default()));
        follow_own_tabs(&cdp, state.clone()).await?;
        Ok(Browser {
            cdp,
            state,
            downloads,
            host: None,
            shared: Arc::new(Shared::new()),
            first_tab: Arc::default(),
        })
    }

    /// A browser made of the pages of `host`, driven in-process: no port is
    /// opened. Every page of the host counts as owned. The returned feed is
    /// how the host reports what its pages emit and when they open or close.
    pub fn hosted(host: Arc<dyn PageHost>) -> (Browser, HostFeed) {
        let (cdp, feed) = host::hosted(host.clone());
        let downloads = Arc::new(Downloads::new(downloads::default_dir()));
        let state = BrowserState {
            owns_all: true,
            ..BrowserState::default()
        };
        let browser = Browser {
            cdp,
            state: Arc::new(Mutex::new(state)),
            downloads,
            host: Some(host),
            shared: Arc::new(Shared::with_host(true)),
            first_tab: Arc::default(),
        };
        (browser, feed)
    }

    /// The program that owns the pages, when the browser is hosted.
    pub fn host(&self) -> Option<&Arc<dyn PageHost>> {
        self.host.as_ref()
    }

    /// Whether the connection to the browser is gone; it never comes back, so
    /// the owner has to connect again.
    pub fn is_closed(&self) -> bool {
        self.cdp.is_closed()
    }

    /// What the pages and tool calls of the connection share.
    pub(crate) fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }

    /// Attaches to the page `id`, opened outside the tab list (a page of a
    /// context), and counts it as created by this connection. It does not
    /// become the active tab.
    ///
    /// # Errors
    /// Fails when the page cannot be attached.
    pub(crate) async fn claim(&self, id: &str) -> Result<Page> {
        let page = Page::attach(&self.cdp, id, self.downloads.clone(), self.shared.clone()).await?;
        let mut state = lock(&self.state);
        state.pages.insert(id.to_string(), page.clone());
        state.created.push(id.to_string());
        Ok(page)
    }

    /// Forgets the page `id` made by [`Browser::claim`], after it was closed.
    pub(crate) fn release(&self, id: &str) {
        let mut state = lock(&self.state);
        state.pages.remove(id);
        state.created.retain(|held| held != id);
        if state.active.as_deref() == Some(id) {
            state.active = None;
        }
    }

    /// Makes the browser save downloads under `dir` (created when missing)
    /// and report them. Responses of actions that trigger a download then
    /// name the finished file.
    ///
    /// # Errors
    /// Fails when the directory cannot be created or the browser refuses.
    pub async fn set_download_dir(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let dir = crate::downloads::canonical(dir)?;
        self.cdp
            .send(
                None,
                "Browser.setDownloadBehavior",
                json!({
                    "behavior": "allowAndName",
                    "downloadPath": dir.display().to_string(),
                    "eventsEnabled": true,
                }),
            )
            .await?;
        self.downloads.set_dir(dir);
        Ok(())
    }

    /// The directory downloads are saved in.
    pub fn download_dir(&self) -> PathBuf {
        self.downloads.dir()
    }

    /// Paths of every download completed so far, in completion order.
    pub fn downloads(&self) -> Vec<PathBuf> {
        self.downloads.all()
    }

    /// Lists the browser's page targets.
    async fn page_targets(&self) -> Result<Vec<Value>> {
        let r = self.cdp.send(None, "Target.getTargets", json!({})).await?;
        Ok(r["targetInfos"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|t| {
                        t["type"] == "page"
                            && !t["url"]
                                .as_str()
                                .unwrap_or_default()
                                .starts_with("devtools://")
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }

    /// Creates a blank page target and returns its id.
    ///
    /// A hermit helper in headless or offscreen mode creates the tab itself
    /// as a windowless browser when a page opens it with `window.open`, while
    /// `Target.createTarget` would make a desktop window; so against such a
    /// helper the tab is opened from an existing page, and against any other
    /// browser, or when that fails, through `Target.createTarget`.
    async fn create_target(&self) -> Result<String> {
        let id = match self.open_windowless_target().await {
            Some(id) => id,
            None => self.create_target_by_cdp().await?,
        };
        lock(&self.state).created.push(id.clone());
        Ok(id)
    }

    /// Creates a blank page target with `Target.createTarget`.
    ///
    /// # Errors
    /// Fails when the browser refuses or returns no target id.
    async fn create_target_by_cdp(&self) -> Result<String> {
        let r = self
            .cdp
            .send(None, "Target.createTarget", json!({"url": "about:blank"}))
            .await?;
        r["targetId"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| Error::Page("createTarget returned no target".into()))
    }

    /// Tells whether no person can see the browser's pages: a hermit helper
    /// with windowless tabs, or a browser started with `--headless`. A browser
    /// that does not answer counts as visible.
    pub async fn is_headless(&self) -> bool {
        match self.cdp.send(None, "SystemInfo.getInfo", json!({})).await {
            Ok(info) => info["commandLine"].as_str().is_some_and(|line| {
                line.contains(WINDOWLESS_TABS_SWITCH) || line.contains("--headless")
            }),
            Err(_) => false,
        }
    }

    /// Tells whether the browser is a hermit helper whose tabs are windowless,
    /// by looking for [`WINDOWLESS_TABS_SWITCH`] in its command line; the
    /// answer is asked once per connection.
    async fn helper_opens_windowless_tabs(&self) -> bool {
        if let Some(known) = lock(&self.state).windowless_tabs {
            return known;
        }
        let known = match self.cdp.send(None, "SystemInfo.getInfo", json!({})).await {
            Ok(info) => info["commandLine"]
                .as_str()
                .is_some_and(|line| line.contains(WINDOWLESS_TABS_SWITCH)),
            Err(_) => false,
        };
        lock(&self.state).windowless_tabs = Some(known);
        known
    }

    /// Opens a tab as a windowless browser by running `window.open` in an
    /// existing page of a hermit helper, and returns the id of the new target.
    ///
    /// Returns `None` when the browser is not such a helper, no page can act
    /// as the opener, or no new page target shows up in time; the caller then
    /// falls back to `Target.createTarget`.
    async fn open_windowless_target(&self) -> Option<String> {
        if !self.helper_opens_windowless_tabs().await {
            return None;
        }
        let targets = self.page_targets().await.ok()?;
        let opener = targets.first()?["targetId"].as_str()?;
        let url = format!("{OWN_TAB_URL}{}", crate::tools::nonce());
        let mut events = self.cdp.subscribe();
        self.evaluate_once(
            opener,
            &format!("void window.open('{url}', '_blank', 'noopener')"),
        )
        .await?;
        let wait = async {
            loop {
                match events.recv().await {
                    Ok(ev) if ev.params["targetInfo"]["url"] == url.as_str() => {
                        return ev.params["targetInfo"]["targetId"]
                            .as_str()
                            .map(str::to_string);
                    }
                    Err(RecvError::Closed) => return None,
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                }
            }
        };
        let made = tokio::time::timeout(WINDOWLESS_OPEN_WAIT, wait)
            .await
            .ok()
            .flatten()?;
        let _ = self
            .evaluate_once(&made, "history.replaceState(null, '', 'about:blank')")
            .await;
        Some(made)
    }

    /// Evaluates `js` in the page `target` over a session of its own, owned or
    /// not; `None` when the page cannot be reached.
    async fn evaluate_once(&self, target: &str, js: &str) -> Option<()> {
        let attached = self
            .cdp
            .send(
                None,
                "Target.attachToTarget",
                json!({"targetId": target, "flatten": true}),
            )
            .await
            .ok()?;
        let session = attached["sessionId"].as_str()?;
        let done = self
            .cdp
            .send(
                Some(session),
                "Runtime.evaluate",
                json!({"expression": js, "userGesture": true}),
            )
            .await;
        let _ = self
            .cdp
            .send(
                None,
                "Target.detachFromTarget",
                json!({"sessionId": session}),
            )
            .await;
        done.ok().map(|_| ())
    }

    /// Whether this connection owns tab `id` (created or adopted it).
    fn owns(&self, id: &str) -> bool {
        lock(&self.state).owns(id)
    }

    /// Refuses tab `id` unless this connection owns it.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] naming how to take the tab over.
    fn require_owned(&self, id: &str) -> Result<()> {
        if self.owns(id) {
            return Ok(());
        }
        Err(Error::InvalidArgument(format!(
            "tab {id} belongs to the user or another session; tab_list with all=true shows it and tab_adopt takes it over"
        )))
    }

    /// Takes over the existing tab `id` (exact or unique prefix) and makes
    /// it active. An adopted tab is not closed when the connection ends. Tabs
    /// it opens from now on are taken over too; those it opened before are not.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] for an unknown tab.
    pub async fn adopt(&self, id: &str) -> Result<Page> {
        let target = self.resolve_id(id).await?;
        if !self.owns(&target) {
            let targets = self.page_targets().await?;
            let earlier = targets
                .iter()
                .filter(|t| t["openerId"] == target.as_str())
                .filter_map(|t| t["targetId"].as_str().map(str::to_string));
            let mut state = lock(&self.state);
            state.foreign.extend(earlier);
            state.adopted.insert(target.clone());
        }
        self.select(&target).await
    }

    /// Takes over the popups opened so far and keeps them, and those opened
    /// later, from becoming active until the result is dropped.
    pub(crate) async fn hold_popups(&self) -> Hold {
        lock(&self.state).holds += 1;
        let hold = Hold {
            state: self.state.clone(),
        };
        if self.host.is_none() {
            let _ = self.tabs().await;
        }
        hold
    }

    /// Whether a [`Hold`] is alive, as while a script runs.
    pub(crate) fn holds_popups(&self) -> bool {
        lock(&self.state).holds > 0
    }

    /// Takes over the popups opened so far, makes them active unless they are
    /// held, and gives what happened to popups since the last time.
    pub(crate) async fn popup_notices(&self) -> Vec<String> {
        if self.host.is_none() {
            let _ = self.tabs().await;
        }
        std::mem::take(&mut lock(&self.state).notices)
    }

    /// Waits at most `timeout` for a popup of tab `opener` that was neither
    /// told of nor taken yet, and takes it.
    ///
    /// # Errors
    /// Returns [`Error::Page`] when none opens in time.
    pub(crate) async fn take_popup(&self, opener: &str, timeout: Duration) -> Result<String> {
        let end = Instant::now() + timeout;
        loop {
            self.tabs().await?;
            {
                let mut state = lock(&self.state);
                let BrowserState { fresh, openers, .. } = &mut *state;
                let found = fresh.iter_mut().find(|popup| {
                    !popup.taken && openers.get(&popup.id).is_some_and(|from| from == opener)
                });
                if let Some(popup) = found {
                    popup.taken = true;
                    return Ok(popup.id.clone());
                }
            }
            if Instant::now() >= end {
                return Err(Error::Page(format!(
                    "waitForPopup: no popup opened within {} ms",
                    timeout.as_millis()
                )));
            }
            tokio::time::sleep(POPUP_LOOK).await;
        }
    }

    /// Ids of the tabs this connection created that were not closed since.
    pub fn created_tabs(&self) -> Vec<String> {
        lock(&self.state).created.clone()
    }

    /// Closes every tab this connection created and returns how many were
    /// closed, popups of those tabs included. Tabs that were open before the
    /// connection are left alone. Tabs already gone are skipped.
    pub async fn close_created(&self) -> usize {
        let _ = self.tabs().await;
        let ids = {
            let mut state = lock(&self.state);
            state.adopted.clear();
            std::mem::take(&mut state.created)
        };
        let Ok(targets) = self.page_targets().await else {
            return 0;
        };
        let live: Vec<String> = targets
            .iter()
            .filter_map(|t| t["targetId"].as_str().map(str::to_string))
            .collect();
        let mut closed = 0;
        for id in ids.iter().filter(|id| live.contains(id)) {
            let sent = self
                .cdp
                .send(None, "Target.closeTarget", json!({"targetId": id}))
                .await;
            if sent.is_ok() {
                closed += 1;
            }
        }
        closed
    }

    /// Resolves a tab id (exact or unique prefix) among the live targets.
    async fn resolve_id(&self, id: &str) -> Result<String> {
        let targets = self.page_targets().await?;
        let ids: Vec<&str> = targets
            .iter()
            .filter_map(|t| t["targetId"].as_str())
            .collect();
        if let Some(exact) = ids.iter().find(|t| **t == id) {
            return Ok((*exact).to_string());
        }
        let matches: Vec<&&str> = ids.iter().filter(|t| t.starts_with(id)).collect();
        match matches.as_slice() {
            [one] => Ok((**one).to_string()),
            [] => Err(Error::NotFound(format!("tab {id}"))),
            _ => Err(Error::InvalidArgument(format!("tab id {id} is ambiguous"))),
        }
    }

    /// Returns the page of tab `id`, or of the active tab when `None`,
    /// attaching to it on first use. Without an active tab a blank one is
    /// opened.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] for an unknown tab and
    /// [`Error::InvalidArgument`] for a tab this connection does not own.
    pub async fn page(&self, id: Option<&str>) -> Result<Page> {
        let wanted = match id {
            Some(id) => {
                let known = lock(&self.state).pages.contains_key(id);
                if known {
                    id.to_string()
                } else {
                    self.resolve_id(id).await?
                }
            }
            None => {
                let _making = self.first_tab.lock().await;
                let active = lock(&self.state).active.clone();
                match active {
                    Some(a) => a,
                    None => {
                        let id = self.create_target().await?;
                        lock(&self.state).active = Some(id.clone());
                        id
                    }
                }
            }
        };
        self.require_owned(&wanted)?;
        if let Some(p) = lock(&self.state).pages.get(&wanted) {
            return Ok(p.clone());
        }
        let page = Page::attach(
            &self.cdp,
            &wanted,
            self.downloads.clone(),
            self.shared.clone(),
        )
        .await?;
        lock(&self.state).pages.insert(wanted.clone(), page.clone());
        Ok(page)
    }

    /// The active tab; when it is gone, the first tab this connection owns,
    /// or a new blank one.
    ///
    /// # Errors
    /// Fails when no tab can be created.
    pub async fn active(&self) -> Result<Page> {
        match self.page(None).await {
            Ok(p) => Ok(p),
            Err(_) => {
                lock(&self.state).active = None;
                self.tabs().await?;
                self.page(None).await
            }
        }
    }

    /// Lists the tabs this connection owns.
    ///
    /// # Errors
    /// Propagates CDP errors.
    pub async fn tabs(&self) -> Result<Vec<TabInfo>> {
        self.list(false).await
    }

    /// Lists every open tab, owned or not; [`TabInfo::owned`] tells them
    /// apart.
    ///
    /// # Errors
    /// Propagates CDP errors.
    pub async fn all_tabs(&self) -> Result<Vec<TabInfo>> {
        self.list(true).await
    }

    /// Lists the open tabs, only the owned ones unless `all`. Popups of owned
    /// tabs are taken over first; an active tab that is gone is replaced by
    /// the tab that opened it, else by the first owned one.
    ///
    /// # Errors
    /// Propagates CDP errors.
    async fn list(&self, all: bool) -> Result<Vec<TabInfo>> {
        let targets = self.page_targets().await?;
        let mut state = lock(&self.state);
        let live: Vec<String> = targets
            .iter()
            .filter_map(|t| t["targetId"].as_str().map(str::to_string))
            .collect();
        state.pages.retain(|id, _| live.contains(id));
        if !state.owns_all {
            state.take_popups(&targets);
        }
        state.replace_gone_active(&live);
        state.show_popups(&live);
        let active = state.active.clone();
        Ok(targets
            .iter()
            .map(|t| {
                let id = t["targetId"].as_str().unwrap_or_default().to_string();
                TabInfo {
                    active: active.as_deref() == Some(id.as_str()),
                    owned: state.owns(&id),
                    title: t["title"].as_str().unwrap_or_default().to_string(),
                    url: match t["url"].as_str().unwrap_or_default() {
                        url if url.starts_with(OWN_TAB_URL) => "about:blank".to_string(),
                        url => url.to_string(),
                    },
                    id,
                }
            })
            .filter(|tab| all || tab.owned)
            .collect())
    }

    /// Creates a blank tab and makes it active.
    async fn new_active_tab(&self) -> Result<Page> {
        let id = self.create_target().await?;
        let page = self.page(Some(&id)).await?;
        lock(&self.state).active = Some(id.clone());
        let _ = self
            .cdp
            .send(None, "Target.activateTarget", json!({"targetId": id}))
            .await;
        Ok(page)
    }

    /// Opens a new tab at `url`, makes it active and returns it with the
    /// outcome of its first navigation.
    ///
    /// # Errors
    /// Fails when the tab cannot be created or the navigation fails.
    pub async fn open(&self, url: &str) -> Result<(Page, Outcome)> {
        self.open_with(url, DiffMode::Full).await
    }

    /// Like [`Browser::open`] with the response carrying `mode` of the page
    /// change.
    ///
    /// # Errors
    /// Fails when the tab cannot be created or the navigation fails.
    pub async fn open_with(&self, url: &str, mode: DiffMode) -> Result<(Page, Outcome)> {
        let page = self.new_active_tab().await?;
        let target = if url.is_empty() { "about:blank" } else { url };
        let outcome = page.with_diff(mode).navigate(target).await?;
        Ok((page, outcome))
    }

    /// Like [`Browser::open`] but without snapshot or diff: the settle wait
    /// is deferred (see [`Page::quick`]). Used by the `run` sandbox.
    ///
    /// # Errors
    /// Fails when the tab cannot be created or the navigation fails.
    pub async fn open_quick(&self, url: &str) -> Result<Page> {
        let page = self.new_active_tab().await?;
        let target = if url.is_empty() { "about:blank" } else { url };
        page.quick().navigate(target).await?;
        Ok(page)
    }

    /// Makes tab `id` the active tab.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] for an unknown tab.
    pub async fn select(&self, id: &str) -> Result<Page> {
        let page = self.page(Some(id)).await?;
        lock(&self.state).active = Some(page.id().to_string());
        let _ = self
            .cdp
            .send(
                None,
                "Target.activateTarget",
                json!({"targetId": page.id()}),
            )
            .await;
        Ok(page)
    }

    /// Closes tab `id`; when it was active the tab that opened it becomes
    /// active, else the first remaining owned tab.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] for an unknown tab and
    /// [`Error::InvalidArgument`] for a tab this connection does not own.
    pub async fn close(&self, id: &str) -> Result<()> {
        let live: Vec<String> = self.tabs().await?.into_iter().map(|tab| tab.id).collect();
        let target = self.resolve_id(id).await?;
        self.require_owned(&target)?;
        {
            let mut state = lock(&self.state);
            state.fresh.retain(|popup| popup.id != target);
        }
        if self.host.is_some() {
            self.cdp
                .send(None, "Target.closeTarget", json!({"targetId": target}))
                .await?;
        } else {
            close_window(&self.cdp, &target).await?;
        }
        {
            let mut state = lock(&self.state);
            state.pages.remove(&target);
            state.created.retain(|id| *id != target);
            state.adopted.remove(&target);
            state.foreign.insert(target.clone());
            if state.active.as_deref() == Some(target.as_str()) {
                state.active = state.successor(&target, &live);
            }
        }
        self.tabs().await?;
        Ok(())
    }
}

/// Closes the target `id` and waits until the browser reports it destroyed, at
/// most [`CLOSE_WAIT`]. `Target.closeTarget` answers before the page is gone:
/// the tab would still be listed, and disposing the context of a page still
/// closing crashes the helper when the next context is made.
///
/// # Errors
/// Fails when the browser refuses to close the target.
pub(crate) async fn close_window(cdp: &Cdp, id: &str) -> Result<()> {
    let mut events = cdp.subscribe();
    cdp.send(None, "Target.closeTarget", json!({ "targetId": id }))
        .await?;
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
    Ok(())
}
