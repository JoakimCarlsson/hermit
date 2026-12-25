//! The browser: tab bookkeeping on top of one CDP connection.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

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
const WINDOWLESS_OPEN_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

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
        Ok(Browser {
            cdp,
            state: Arc::new(Mutex::new(BrowserState::default())),
            downloads,
            host: None,
            shared: Arc::new(Shared::new()),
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
        let before = self.page_targets().await.ok()?;
        let known: Vec<String> = before
            .iter()
            .filter_map(|t| t["targetId"].as_str().map(str::to_string))
            .collect();
        let opener = known.first()?;
        let mut created = self.cdp.subscribe();
        self.cdp
            .send(None, "Target.setDiscoverTargets", json!({"discover": true}))
            .await
            .ok()?;
        let attached = self
            .cdp
            .send(
                None,
                "Target.attachToTarget",
                json!({"targetId": opener, "flatten": true}),
            )
            .await
            .ok()?;
        let session = attached["sessionId"].as_str()?.to_string();
        let opened = self
            .cdp
            .send(
                Some(&session),
                "Runtime.evaluate",
                json!({
                    "expression": "void window.open('about:blank', '_blank', 'noopener')",
                    "userGesture": true,
                }),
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
        opened.ok()?;
        let wait = async {
            loop {
                match created.recv().await {
                    Ok(ev)
                        if ev.method == "Target.targetCreated"
                            && ev.session_id.is_none()
                            && ev.params["targetInfo"]["type"] == "page" =>
                    {
                        let info = &ev.params["targetInfo"];
                        let url = info["url"].as_str().unwrap_or_default();
                        let id = info["targetId"].as_str()?;
                        if !url.starts_with("devtools://") && !known.iter().any(|k| k == id) {
                            return Some(id.to_string());
                        }
                    }
                    Err(RecvError::Closed) => return None,
                    Ok(_) | Err(RecvError::Lagged(_)) => {}
                }
            }
        };
        tokio::time::timeout(WINDOWLESS_OPEN_WAIT, wait)
            .await
            .ok()
            .flatten()
    }

    /// Whether this connection owns tab `id` (created or adopted it).
    fn owns(&self, id: &str) -> bool {
        let state = lock(&self.state);
        state.owns_all || state.created.iter().any(|c| c == id) || state.adopted.contains(id)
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
    /// it active. An adopted tab is not closed when the connection ends.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] for an unknown tab.
    pub async fn adopt(&self, id: &str) -> Result<Page> {
        let target = self.resolve_id(id).await?;
        lock(&self.state).adopted.insert(target.clone());
        self.select(&target).await
    }

    /// Ids of the tabs this connection created that were not closed since.
    pub fn created_tabs(&self) -> Vec<String> {
        lock(&self.state).created.clone()
    }

    /// Closes every tab this connection created and returns how many were
    /// closed. Tabs that were open before the connection, or that a page
    /// opened by itself, are left alone. Tabs already gone are skipped.
    pub async fn close_created(&self) -> usize {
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

    /// Lists the open tabs, only the owned ones unless `all`; the active tab
    /// falls back to the first owned live tab when it is gone.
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
        let owned = |state: &BrowserState, id: &str| {
            state.owns_all || state.created.iter().any(|c| c == id) || state.adopted.contains(id)
        };
        if state.active.as_ref().is_none_or(|a| !live.contains(a)) {
            state.active = live.iter().find(|id| owned(&state, id)).cloned();
        }
        let active = state.active.clone();
        Ok(targets
            .iter()
            .map(|t| {
                let id = t["targetId"].as_str().unwrap_or_default().to_string();
                TabInfo {
                    active: active.as_deref() == Some(id.as_str()),
                    owned: owned(&state, &id),
                    title: t["title"].as_str().unwrap_or_default().to_string(),
                    url: t["url"].as_str().unwrap_or_default().to_string(),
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

    /// Closes tab `id`; when it was active the first remaining owned tab
    /// becomes active.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] for an unknown tab and
    /// [`Error::InvalidArgument`] for a tab this connection does not own.
    pub async fn close(&self, id: &str) -> Result<()> {
        let target = self.resolve_id(id).await?;
        self.require_owned(&target)?;
        self.cdp
            .send(None, "Target.closeTarget", json!({"targetId": target}))
            .await?;
        {
            let mut state = lock(&self.state);
            state.pages.remove(&target);
            state.created.retain(|id| *id != target);
            state.adopted.remove(&target);
            if state.active.as_deref() == Some(target.as_str()) {
                state.active = None;
            }
        }
        self.tabs().await?;
        Ok(())
    }
}
