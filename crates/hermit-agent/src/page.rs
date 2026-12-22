//! A single tab: session, event handling, snapshots, ref resolution and the
//! response type every action returns.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use std::time::Instant;
use tokio::sync::Notify;

use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::cdp::{Cdp, Event, lock};
use crate::diff::{self, Diff, DiffMode};
use crate::downloads::Downloads;
use crate::error::{Error, Result};
use crate::ext::{PageExt, Shared};
use crate::output::OutputStore;
use crate::refs::{NodeKey, RefEntry, RefTable, format_ref, parse_ref};
use crate::settle::{INSTALL_JS, SettleKind, Settled};
use crate::snapshot::{AxTree, CLICKABLE_ROLE, FrameAx, Rendered, SnapshotOptions, render};

/// In-page search used by `find` when the accessibility tree has no match:
/// `(role, name, exact, nth)` to the element or `null`.
const FIND_DOM_JS: &str = "(role, name, exact, nth) => { const implicit = { button: 'button,input[type=button],input[type=submit],input[type=reset],summary', link: 'a[href]', textbox: 'input:not([type]),input[type=text],input[type=email],input[type=search],input[type=url],input[type=tel],input[type=password],textarea', checkbox: 'input[type=checkbox]', radio: 'input[type=radio]', heading: 'h1,h2,h3,h4,h5,h6', img: 'img' }; const r = role ? role.toLowerCase().replace(/[^a-z-]/g, '') : null; const sel = r ? '[role=\\'' + r + '\\' i]' + (implicit[r] ? ',' + implicit[r] : '') : '*'; const want = name === null ? null : name.toLowerCase(); const label = e => (e.getAttribute('aria-label') || e.getAttribute('title') || e.innerText || e.value || e.textContent || '').replace(/\\s+/g, ' ').trim(); const hits = Array.from(document.querySelectorAll(sel)).filter(e => { if (want === null) return true; const l = label(e); return exact ? l === name : l.toLowerCase().includes(want); }); return hits[nth] || null; }";

/// What to do when the page opens a JavaScript dialog.
///
/// Dialogs never block an action: the page's event task answers them at once
/// and the response lists them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DialogPolicy {
    /// Accept `alert` and `beforeunload`, dismiss `confirm` and `prompt`.
    #[default]
    Auto,
    /// Accept every dialog (prompts get their default text).
    AcceptAll,
    /// Dismiss every dialog except `beforeunload`, which is always accepted
    /// so navigation is never trapped.
    DismissAll,
}

impl DialogPolicy {
    /// Decides whether a dialog of the given type is accepted.
    pub fn accepts(self, kind: &str) -> bool {
        match self {
            DialogPolicy::Auto => matches!(kind, "alert" | "beforeunload"),
            DialogPolicy::AcceptAll => true,
            DialogPolicy::DismissAll => kind == "beforeunload",
        }
    }
}

/// A JavaScript dialog the page opened and the agent layer answered.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Dialog {
    /// `alert`, `confirm`, `prompt` or `beforeunload`.
    pub kind: String,
    /// The dialog message.
    pub message: String,
    /// Whether it was accepted (otherwise dismissed).
    pub accepted: bool,
}

impl Dialog {
    /// The response line of the dialog: `dialog: alert "msg" -> accepted`.
    pub fn line(&self) -> String {
        format!(
            "dialog: {} {:?} -> {}",
            self.kind,
            self.message,
            if self.accepted {
                "accepted"
            } else {
                "dismissed"
            }
        )
    }
}

/// Line appended to a response made while the main frame was still loading.
pub const LOADING_NOTE: &str = "note: page still loading; snapshot again or use wait_for";

/// The result of an action: what happened and how the page changed.
#[derive(Clone, Debug)]
pub struct Outcome {
    /// Short description of the action, for example `clicked e5`.
    pub message: String,
    /// URL of the page after the action.
    pub url: String,
    /// Whether the URL differs from the one before the action.
    pub url_changed: bool,
    /// Dialogs opened since the previous action finished.
    pub dialogs: Vec<Dialog>,
    /// Paths of downloads that completed since the previous response.
    pub downloads: Vec<String>,
    /// Change of the page.
    pub diff: Diff,
    /// Milliseconds spent waiting for the page to settle.
    pub settle_ms: u64,
    /// Whether settling hit its cap while the page was still mutating.
    pub settle_capped: bool,
    /// Whether the main frame was still loading when the response was made.
    pub loading: bool,
}

impl Outcome {
    /// Renders the outcome as response text:
    /// the message, an optional `url:` line, one `dialog:` line per dialog
    /// and finally the diff (`no change`, hunks, or the full snapshot).
    pub fn render(&self) -> String {
        self.render_with(self.diff.render())
    }

    /// Like [`Outcome::render`] with the diff cut to the inline caps; what
    /// does not fit is stored in `store` (see [`Diff::render_capped`]).
    pub fn render_capped(&self, store: &OutputStore) -> String {
        self.render_with(self.diff.render_capped(store))
    }

    /// Joins the message, url (unless the message already holds it),
    /// dialog lines and an already rendered diff. A summary diff makes the
    /// whole response one line.
    fn render_with(&self, diff: String) -> String {
        let mut parts = vec![format!("ok: {}", self.message)];
        if self.url_changed && !self.message.contains(&self.url) {
            parts.push(format!("url: {}", self.url));
        }
        parts.extend(self.dialogs.iter().map(Dialog::line));
        if self.loading {
            parts.push(LOADING_NOTE.to_string());
        }
        parts.extend(self.downloads.iter().map(|p| format!("download: {p}")));
        if matches!(self.diff, Diff::Summary { .. }) {
            parts.insert(1, diff);
            return parts.join("; ");
        }
        if !diff.is_empty() {
            parts.push(diff);
        }
        parts.join("\n")
    }
}

/// The page state an action's diff is measured against.
#[derive(Clone, Debug)]
pub struct Mark {
    /// Snapshot taken before the action, if any.
    last: Option<Arc<Rendered>>,
}

impl Mark {
    /// A mark with no earlier snapshot: the next diff is the full snapshot.
    pub fn empty() -> Mark {
        Mark { last: None }
    }
}

/// Mutable per-page bookkeeping.
#[derive(Debug)]
pub(crate) struct PageState {
    /// Ref table of the page.
    pub refs: RefTable,
    /// Latest snapshot, the baseline of the next diff.
    pub last: Option<Arc<Rendered>>,
    /// Options used for the latest snapshot; interactive until a caller asks
    /// for the full tree.
    pub view: SnapshotOptions,
    /// Dialogs not yet reported.
    pub dialogs: Vec<Dialog>,
    /// Dialog policy.
    pub policy: DialogPolicy,
    /// Where the pointer last was, in viewport coordinates; human-like
    /// moves glide from here.
    pub pointer: Option<(f64, f64)>,
}

impl Default for PageState {
    /// Empty state with the interactive view as default.
    fn default() -> Self {
        Self {
            refs: RefTable::new(),
            last: None,
            view: SnapshotOptions {
                interactive: true,
                max_depth: None,
            },
            dialogs: Vec::new(),
            policy: DialogPolicy::default(),
            pointer: None,
        }
    }
}

/// Shared state behind a [`Page`].
pub(crate) struct PageInner {
    /// Browser connection.
    pub cdp: Cdp,
    /// Flat session id of the tab.
    pub session: String,
    /// Target id of the tab.
    pub target_id: String,
    /// Mutable state.
    pub state: Mutex<PageState>,
    /// Whether the main frame is currently loading.
    pub loading: AtomicBool,
    /// Woken whenever `loading` changes.
    pub loading_changed: Notify,
    /// Settle wait owed by quick actions: its kind and when the action ended.
    pub pending: Mutex<Option<(SettleKind, Instant)>>,
    /// Download bookkeeping shared with the browser.
    pub downloads: Arc<Downloads>,
    /// What the connection's pages and tool calls share.
    pub shared: Arc<Shared>,
    /// What the tool families remember about the page.
    pub ext: PageExt,
}

/// Handle to one tab. Cheap to clone.
#[derive(Clone)]
pub struct Page {
    /// Shared state.
    pub(crate) inner: Arc<PageInner>,
    /// Whether actions skip snapshot and diff (see [`Page::quick`]).
    pub(crate) quick: bool,
    /// How much of the page change action responses carry.
    pub(crate) diff: DiffMode,
}

/// A frame as reported by `Page.getFrameTree`.
struct FrameInfo {
    /// Frame id.
    id: String,
    /// Loader id.
    loader: String,
    /// Parent frame id.
    parent: Option<String>,
    /// Frame URL including fragment.
    url: String,
}

/// Flattens a `Page.getFrameTree` node depth-first, parents first.
fn collect_frames(node: &Value, out: &mut Vec<FrameInfo>) {
    let frame = &node["frame"];
    let text = |k: &str| frame.get(k).and_then(Value::as_str).unwrap_or("");
    out.push(FrameInfo {
        id: text("id").to_string(),
        loader: text("loaderId").to_string(),
        parent: frame
            .get("parentId")
            .and_then(Value::as_str)
            .map(str::to_string),
        url: format!("{}{}", text("url"), text("urlFragment")),
    });
    for child in node
        .get("childFrames")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
    {
        collect_frames(child, out);
    }
}

/// Extracts a readable message from `Runtime` exception details.
fn exception_text(details: &Value) -> String {
    details
        .pointer("/exception/description")
        .and_then(Value::as_str)
        .or_else(|| details.pointer("/exception/value").and_then(Value::as_str))
        .or_else(|| details.get("text").and_then(Value::as_str))
        .unwrap_or("exception")
        .to_string()
}

impl PageInner {
    /// Reacts to one event of this page's session: answers dialogs and
    /// tracks main-frame loading.
    async fn on_event(&self, ev: &Event) {
        let main_frame = ev.params["frameId"].as_str() == Some(self.target_id.as_str());
        match ev.method.as_str() {
            "Page.javascriptDialogOpening" if !self.shared.hosted => {
                let kind = ev.params["type"].as_str().unwrap_or("alert").to_string();
                let message = ev.params["message"].as_str().unwrap_or("").to_string();
                let default = ev.params["defaultPrompt"].as_str().unwrap_or("");
                let policy = lock(&self.state).policy;
                let accepted = policy.accepts(&kind);
                lock(&self.state).dialogs.push(Dialog {
                    kind,
                    message,
                    accepted,
                });
                let _ = self
                    .cdp
                    .send(
                        Some(&self.session),
                        "Page.handleJavaScriptDialog",
                        json!({"accept": accepted, "promptText": default}),
                    )
                    .await;
            }
            "Page.frameStartedLoading" if main_frame => {
                self.loading.store(true, Ordering::SeqCst);
                self.loading_changed.notify_waiters();
            }
            "Page.frameStoppedLoading" if main_frame => {
                self.loading.store(false, Ordering::SeqCst);
                self.loading_changed.notify_waiters();
            }
            _ => {}
        }
    }
}

impl Page {
    /// What the tool families remember about the page.
    pub(crate) fn ext(&self) -> &PageExt {
        &self.inner.ext
    }

    /// What the connection's pages and tool calls share.
    pub(crate) fn shared(&self) -> &Arc<Shared> {
        &self.inner.shared
    }

    /// The browser connection, for sending raw CDP commands with
    /// [`Page::session`] and reading events through `Cdp::subscribe`.
    pub fn cdp(&self) -> &Cdp {
        &self.inner.cdp
    }

    /// The flat CDP session id of this tab.
    pub fn session(&self) -> &str {
        &self.inner.session
    }

    /// Attaches to a page target, enables the domains the agent needs and
    /// installs the settle observer.
    ///
    /// # Errors
    /// Fails when the target cannot be attached or the domains enabled.
    pub(crate) async fn attach(
        cdp: &Cdp,
        target_id: &str,
        downloads: Arc<Downloads>,
        shared: Arc<Shared>,
    ) -> Result<Page> {
        let attached = cdp
            .send(
                None,
                "Target.attachToTarget",
                json!({"targetId": target_id, "flatten": true}),
            )
            .await?;
        let session = attached["sessionId"]
            .as_str()
            .ok_or_else(|| Error::Page("attach returned no session".into()))?
            .to_string();
        let inner = Arc::new(PageInner {
            cdp: cdp.clone(),
            session,
            target_id: target_id.to_string(),
            state: Mutex::new(PageState::default()),
            loading: AtomicBool::new(false),
            loading_changed: Notify::new(),
            pending: Mutex::new(None),
            downloads,
            shared,
            ext: PageExt::default(),
        });
        let mut rx = cdp.subscribe();
        let weak = Arc::downgrade(&inner);
        let session = inner.session.clone();
        tokio::spawn(async move {
            loop {
                let ev = match rx.recv().await {
                    Ok(ev) => ev,
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => break,
                };
                if ev.session_id.as_deref() != Some(session.as_str()) {
                    continue;
                }
                let Some(inner) = weak.upgrade() else {
                    break;
                };
                inner.on_event(&ev).await;
            }
        });
        let page = Page {
            inner,
            quick: false,
            diff: DiffMode::Full,
        };
        tokio::try_join!(
            page.call("Page.enable", json!({})),
            page.call("DOM.enable", json!({})),
            page.call("Accessibility.enable", json!({})),
            page.call(
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled": true}),
            ),
            page.call(
                "Page.addScriptToEvaluateOnNewDocument",
                json!({"source": INSTALL_JS}),
            ),
        )?;
        page.eval(INSTALL_JS).await?;
        crate::ext::start(&page).await;
        Ok(page)
    }

    /// The target id of the tab, used as its tab id.
    pub fn id(&self) -> &str {
        &self.inner.target_id
    }

    /// Sets how JavaScript dialogs are answered.
    pub fn set_dialog_policy(&self, policy: DialogPolicy) {
        lock(&self.inner.state).policy = policy;
    }

    /// Sends a command on this tab's session.
    ///
    /// # Errors
    /// Propagates CDP errors.
    pub(crate) async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.inner
            .cdp
            .send(Some(&self.inner.session), method, params)
            .await
    }

    /// Evaluates JavaScript in the page and returns its JSON value
    /// (promises are awaited).
    ///
    /// # Errors
    /// Returns [`Error::Page`] when the script throws.
    pub async fn eval(&self, expression: &str) -> Result<Value> {
        let r = self
            .call(
                "Runtime.evaluate",
                json!({"expression": expression, "returnByValue": true, "awaitPromise": true}),
            )
            .await?;
        if let Some(d) = r.get("exceptionDetails") {
            return Err(Error::Page(exception_text(d)));
        }
        Ok(r["result"].get("value").cloned().unwrap_or(Value::Null))
    }

    /// Calls a JavaScript function with `this` bound to a remote object.
    ///
    /// # Errors
    /// Returns [`Error::Page`] when the function throws.
    pub(crate) async fn call_on(
        &self,
        object_id: &str,
        function: &str,
        args: Vec<Value>,
    ) -> Result<Value> {
        let arguments: Vec<Value> = args.into_iter().map(|v| json!({"value": v})).collect();
        let r = self
            .call(
                "Runtime.callFunctionOn",
                json!({
                    "objectId": object_id,
                    "functionDeclaration": function,
                    "arguments": arguments,
                    "returnByValue": true,
                    "awaitPromise": true,
                }),
            )
            .await?;
        if let Some(d) = r.get("exceptionDetails") {
            return Err(Error::Page(exception_text(d)));
        }
        Ok(r["result"].get("value").cloned().unwrap_or(Value::Null))
    }

    /// Whether the main frame is loading a document right now.
    pub fn is_loading(&self) -> bool {
        self.inner.loading.load(Ordering::SeqCst)
    }

    /// The current URL of the main frame.
    ///
    /// # Errors
    /// Propagates CDP errors.
    pub async fn url(&self) -> Result<String> {
        self.frames()
            .await?
            .into_iter()
            .next()
            .map(|f| f.url)
            .ok_or_else(|| Error::Page("page has no frame".into()))
    }

    /// Lists the frames of the page, main frame first.
    ///
    /// # Errors
    /// Propagates CDP errors.
    async fn frames(&self) -> Result<Vec<FrameInfo>> {
        let tree = self.call("Page.getFrameTree", json!({})).await?;
        let mut frames = Vec::new();
        collect_frames(&tree["frameTree"], &mut frames);
        Ok(frames)
    }

    /// Fetches the accessibility tree of one frame, with the backend id of
    /// the `<iframe>` element hosting it.
    ///
    /// # Errors
    /// Fails when the frame's tree cannot be fetched.
    async fn fetch_frame(&self, f: &FrameInfo) -> Result<FrameAx> {
        let mut tree = self
            .call("Accessibility.getFullAXTree", json!({"frameId": f.id}))
            .await?;
        let owner = if f.parent.is_some() {
            self.call("DOM.getFrameOwner", json!({"frameId": f.id}))
                .await
                .ok()
                .and_then(|o| o["backendNodeId"].as_i64())
        } else {
            None
        };
        Ok(FrameAx {
            frame_id: f.id.clone(),
            loader_id: f.loader.clone(),
            parent_frame: f.parent.clone(),
            owner_backend: owner,
            nodes: tree["nodes"].take(),
        })
    }

    /// Fetches the merged accessibility tree of the page and its frames; the
    /// frames' trees and, with `detect`, the clickable elements without a
    /// role are fetched concurrently.
    ///
    /// # Errors
    /// Fails when the main frame's tree cannot be fetched.
    pub(crate) async fn fetch_tree(&self, detect: bool) -> Result<AxTree> {
        let frames = self.frames().await?;
        let page_url = frames[0].url.clone();
        let (fetched, clickables) = tokio::join!(
            futures_util::future::join_all(frames.iter().map(|f| self.fetch_frame(f))),
            async {
                if detect {
                    self.clickables().await
                } else {
                    Vec::new()
                }
            }
        );
        let mut axes = Vec::new();
        for (i, frame) in fetched.into_iter().enumerate() {
            match frame {
                Ok(ax) => axes.push(ax),
                Err(e) if i == 0 => return Err(e),
                Err(_) => {}
            }
        }
        let mut tree = AxTree::build(&axes, &page_url);
        tree.mark_clickable(&clickables);
        Ok(tree)
    }

    /// Takes a snapshot and makes it the baseline for the next diff.
    ///
    /// Refs are stable across snapshots of the same document and reset when
    /// the main frame navigates.
    ///
    /// # Errors
    /// Propagates CDP errors.
    pub async fn snapshot(&self, opts: SnapshotOptions) -> Result<Arc<Rendered>> {
        let tree = self.fetch_tree(true).await?;
        let mut state = lock(&self.inner.state);
        state.refs.sync_main_loader(&tree.main_loader);
        let rendered = Arc::new(render(&tree, &mut state.refs, opts, &tree.page_url));
        state.last = Some(rendered.clone());
        state.view = opts;
        Ok(rendered)
    }

    /// Renders a snapshot like [`Page::snapshot`] (refs are minted and stay
    /// valid) without making it the baseline of the next diff or changing
    /// the page's view.
    ///
    /// # Errors
    /// Propagates CDP errors.
    pub(crate) async fn peek(&self, opts: SnapshotOptions) -> Result<Rendered> {
        let tree = self.fetch_tree(true).await?;
        let mut state = lock(&self.inner.state);
        state.refs.sync_main_loader(&tree.main_loader);
        Ok(render(&tree, &mut state.refs, opts, &tree.page_url))
    }

    /// Paths of every download completed so far.
    pub fn downloads(&self) -> Vec<std::path::PathBuf> {
        self.inner.downloads.all()
    }

    /// Finds an element by role and name and returns its ref (`eN`), falling
    /// back to the DOM for elements the accessibility tree omits.
    ///
    /// Without `exact` the name matches case-insensitively as a substring.
    /// `nth` picks the n-th match (0-based). No prior snapshot is needed.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] when nothing matches.
    pub async fn find(
        &self,
        role: Option<&str>,
        name: Option<&str>,
        exact: bool,
        nth: usize,
    ) -> Result<String> {
        let tree = self
            .fetch_tree(role.is_some_and(|r| r.eq_ignore_ascii_case(CLICKABLE_ROLE)))
            .await?;
        let Some(idx) = tree.find(role, name, exact, nth) else {
            let backend = self
                .find_in_dom(role, name, exact, nth)
                .await
                .ok_or_else(|| {
                    Error::NotFound(format!(
                        "no element with role {:?} name {:?}",
                        role.unwrap_or("*"),
                        name.unwrap_or("*")
                    ))
                })?;
            let root = &tree.nodes[tree.roots[0]];
            let key = NodeKey {
                loader: root.loader.clone(),
                frame: root.frame.clone(),
                backend,
            };
            let mut state = lock(&self.inner.state);
            state.refs.sync_main_loader(&tree.main_loader);
            let n = state
                .refs
                .assign(key, role.unwrap_or("generic"), name.unwrap_or(""), 0);
            return Ok(format_ref(n));
        };
        let node = &tree.nodes[idx];
        let mut state = lock(&self.inner.state);
        state.refs.sync_main_loader(&tree.main_loader);
        let n = state
            .refs
            .assign(tree.key(idx), &node.role, &node.name, node.ordinal);
        Ok(format_ref(n))
    }

    /// Looks for the element in the main frame's DOM when the accessibility
    /// tree has none: the tree drops hidden, zero-size and hover-only
    /// elements. Matches `role` through the `role` attribute or the native
    /// element, and `name` through `aria-label`, `title`, text or value, with
    /// the same substring rules as [`Page::find`]. Returns the backend node id.
    async fn find_in_dom(
        &self,
        role: Option<&str>,
        name: Option<&str>,
        exact: bool,
        nth: usize,
    ) -> Option<i64> {
        if role.is_none() && name.is_none() {
            return None;
        }
        let expression = format!(
            "({FIND_DOM_JS})({}, {}, {}, {})",
            json!(role),
            json!(name),
            exact,
            nth
        );
        let r = self
            .call(
                "Runtime.evaluate",
                json!({"expression": expression, "returnByValue": false}),
            )
            .await
            .ok()?;
        let object_id = r["result"]["objectId"].as_str()?;
        let d = self
            .call("DOM.describeNode", json!({"objectId": object_id}))
            .await
            .ok()?;
        d["node"]["backendNodeId"].as_i64()
    }

    /// Resolves a ref to a live remote object, recovering stale refs by
    /// matching role, name and ordinal in a fresh tree.
    ///
    /// # Errors
    /// [`Error::BadRef`] for malformed or unknown refs, [`Error::StaleRef`]
    /// when the node is gone and no equivalent node exists.
    pub(crate) async fn resolve(&self, reference: &str) -> Result<(u32, String)> {
        let n = parse_ref(reference)?;
        let entry = lock(&self.inner.state)
            .refs
            .entry(n)
            .cloned()
            .ok_or_else(|| {
                Error::BadRef(format!("{reference} is unknown; take a snapshot first"))
            })?;
        if let Some(object_id) = self.live_object(entry.key.backend).await {
            return Ok((n, object_id));
        }
        let tree = self.fetch_tree(entry.role == CLICKABLE_ROLE).await?;
        let idx = {
            let state = lock(&self.inner.state);
            if state.refs.entry(n).is_none() || state.refs.is_other_document(&tree.main_loader) {
                return Err(Error::StaleRef(format!(
                    "{reference}: the page navigated; take a new snapshot"
                )));
            }
            tree.locate(&entry.role, &entry.name, entry.ordinal)
        };
        let idx = idx.ok_or_else(|| {
            Error::StaleRef(format!(
                "{reference} ({} {:?}) is gone",
                entry.role, entry.name
            ))
        })?;
        let node = &tree.nodes[idx];
        lock(&self.inner.state).refs.rebind(
            n,
            RefEntry {
                key: tree.key(idx),
                role: node.role.clone(),
                name: node.name.clone(),
                ordinal: node.ordinal,
            },
        );
        self.live_object(node.backend)
            .await
            .map(|o| (n, o))
            .ok_or_else(|| Error::StaleRef(format!("{reference} cannot be resolved")))
    }

    /// Resolves a backend node id to a remote object, checking it is still
    /// attached to a document.
    async fn live_object(&self, backend: i64) -> Option<String> {
        if backend < 0 {
            return None;
        }
        let r = self
            .call("DOM.resolveNode", json!({"backendNodeId": backend}))
            .await
            .ok()?;
        let object_id = r["object"]["objectId"].as_str()?.to_string();
        let connected = self
            .call_on(&object_id, "function(){return this.isConnected}", vec![])
            .await
            .ok()?;
        (connected == Value::Bool(true)).then_some(object_id)
    }

    /// Whether the node behind `reference` still exists, without trying to
    /// recover it.
    pub(crate) async fn ref_is_live(&self, reference: &str) -> bool {
        let Ok(n) = parse_ref(reference) else {
            return false;
        };
        let backend = lock(&self.inner.state).refs.entry(n).map(|e| e.key.backend);
        match backend {
            Some(b) => self.live_object(b).await.is_some(),
            None => false,
        }
    }

    /// Captures the page state a later diff is measured against.
    pub fn mark(&self) -> Mark {
        Mark {
            last: lock(&self.inner.state).last.clone(),
        }
    }

    /// Settles the page (unless `kind` is `None`), snapshots it and diffs
    /// against `mark`.
    ///
    /// On a [`Page::quick`] handle nothing is snapshotted: the settle is
    /// deferred to the next read or [`Page::flush_settle`] and the outcome
    /// carries only the message.
    ///
    /// # Errors
    /// Propagates CDP errors.
    pub async fn finish(
        &self,
        mark: &Mark,
        message: String,
        target: Option<u32>,
        kind: Option<SettleKind>,
    ) -> Result<Outcome> {
        self.finish_many(mark, message, target.as_slice(), kind)
            .await
    }

    /// Like [`Page::finish`] for an action that addressed several controls:
    /// the value change of each of `targets` is reported.
    ///
    /// # Errors
    /// Propagates CDP errors.
    pub(crate) async fn finish_many(
        &self,
        mark: &Mark,
        message: String,
        targets: &[u32],
        kind: Option<SettleKind>,
    ) -> Result<Outcome> {
        if self.quick {
            if let Some(k) = kind {
                self.defer_settle(k);
            }
            return Ok(Outcome {
                message,
                url: String::new(),
                url_changed: false,
                dialogs: Vec::new(),
                downloads: Vec::new(),
                diff: Diff::Unchanged,
                settle_ms: 0,
                settle_capped: false,
                loading: false,
            });
        }
        lock(&self.inner.pending).take();
        let settled = match kind {
            Some(k) => self.settle(k).await,
            None => Settled {
                waited_ms: 0,
                capped: false,
            },
        };
        self.inner.downloads.wait_idle().await;
        let downloads = self.take_downloads();
        if self.diff == DiffMode::None {
            let dialogs = std::mem::take(&mut lock(&self.inner.state).dialogs);
            return Ok(Outcome {
                message,
                url: String::new(),
                url_changed: false,
                dialogs,
                downloads,
                diff: Diff::Skipped,
                settle_ms: settled.waited_ms,
                settle_capped: settled.capped,
                loading: self.is_loading(),
            });
        }
        let opts = match &mark.last {
            Some(l) => l.opts,
            None => lock(&self.inner.state).view,
        };
        let new = self.snapshot(opts).await?;
        let (diff, url_changed) = match &mark.last {
            None => (Diff::Full(new.text()), true),
            Some(old) => (diff::compute_many(old, &new, targets), old.url != new.url),
        };
        let diff = if self.diff == DiffMode::Summary {
            let old_lines = mark.last.as_ref().map_or(0, |o| o.lines.len());
            diff.summarize(old_lines, new.lines.len())
        } else {
            diff
        };
        let dialogs = std::mem::take(&mut lock(&self.inner.state).dialogs);
        Ok(Outcome {
            message,
            url: new.url.clone(),
            url_changed,
            dialogs,
            downloads,
            diff,
            settle_ms: settled.waited_ms,
            settle_capped: settled.capped,
            loading: self.is_loading(),
        })
    }

    /// Completed downloads not yet reported, as path strings.
    fn take_downloads(&self) -> Vec<String> {
        self.inner
            .downloads
            .take_new()
            .iter()
            .map(|p| p.display().to_string())
            .collect()
    }

    /// A handle to the same tab whose responses carry `mode` of the page
    /// change: the diff (default), a one-line summary, or nothing.
    pub fn with_diff(&self, mode: DiffMode) -> Page {
        Page {
            inner: self.inner.clone(),
            quick: self.quick,
            diff: mode,
        }
    }

    /// A handle to the same tab whose actions skip the snapshot and diff and
    /// defer their settle wait (used inside the `run` sandbox).
    ///
    /// The deferred settle runs before the next read (`snapshot`, `find`,
    /// `text`, `eval`) or at [`Page::flush_settle`]; it ends 100 ms after the
    /// later of the last DOM mutation and the end of the last action.
    pub fn quick(&self) -> Page {
        Page {
            inner: self.inner.clone(),
            quick: true,
            diff: self.diff,
        }
    }

    /// Records that a settle wait is owed, to be paid by the next read.
    pub(crate) fn defer_settle(&self, kind: SettleKind) {
        let mut pending = lock(&self.inner.pending);
        let kind = pending.map_or(kind, |(old, _)| old.max(kind));
        *pending = Some((kind, Instant::now()));
    }

    /// Whether a deferred settle wait is owed.
    pub fn settle_pending(&self) -> bool {
        lock(&self.inner.pending).is_some()
    }

    /// Pays a deferred settle wait, if any.
    pub async fn flush_settle(&self) {
        let owed = lock(&self.inner.pending).take();
        if let Some((kind, at)) = owed {
            self.settle_since(kind, at.elapsed().as_millis() as u64)
                .await;
        }
    }
}
