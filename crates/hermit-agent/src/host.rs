//! Hosted browsers: the pages of an embedding program, driven in-process.
//!
//! An embedder that owns its pages implements [`PageHost`] and calls
//! [`hosted`] to get a [`Cdp`] connection over a browser-level transport it
//! never exposes on a port. Commands of a flat session go to the page's own
//! DevTools message channel through [`PageHost::send_to_page`]; the `Target`
//! domain and a few browser-level commands are answered here from
//! [`PageHost::pages`] and friends, so the rest of the crate cannot tell the
//! hosted browser from a remote one. The embedder feeds what its pages emit
//! to [`HostFeed`].

use std::sync::{Arc, OnceLock};

use serde_json::{Value, json};

use crate::cdp::{Cdp, Inbound, Transport};

/// Prefix of the flat session id of a hosted page.
const SESSION_PREFIX: &str = "page-";

/// One page of the host as `Target.getTargets` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageEntry {
    /// The page's id, the tab id of the tools.
    pub id: String,
    /// The document's title.
    pub title: String,
    /// The address shown.
    pub url: String,
}

/// What a hosted browser needs of the program that owns its pages.
///
/// Methods run on threads of the tools and may block; none is called from the
/// embedder's own event loop unless the embedder calls the tools from it.
pub trait PageHost: Send + Sync + 'static {
    /// The pages that are open, in the order tabs are listed.
    fn pages(&self) -> Vec<PageEntry>;

    /// Opens a page on `url` (blank when empty) and returns its id once it
    /// answers the protocol.
    ///
    /// # Errors
    /// Returns why no page could be opened.
    fn open_page(&self, url: &str) -> Result<String, String>;

    /// Closes the page `id`.
    ///
    /// # Errors
    /// Returns why the page could not be closed.
    fn close_page(&self, id: &str) -> Result<(), String>;

    /// Brings the page `id` to the front.
    ///
    /// # Errors
    /// Returns why the page could not be shown.
    fn activate_page(&self, _id: &str) -> Result<(), String> {
        Ok(())
    }

    /// Hands one JSON command frame, without a session, to the DevTools
    /// message channel of the page `id`. The answer and the events come back
    /// through [`HostFeed::page_message`].
    ///
    /// # Errors
    /// Returns why the frame could not be handed over.
    fn send_to_page(&self, id: &str, frame: String) -> Result<(), String>;

    /// A number that changes whenever a dialog of the page opens or closes, so
    /// a running tool can notice one that stops the page.
    fn dialog_epoch(&self, _id: &str) -> u64 {
        0
    }

    /// Whether a dialog stops the page `id` now.
    fn dialog_pending(&self, _id: &str) -> bool {
        false
    }

    /// What happened to the dialogs of the page `id` since the agent was last
    /// told, as text to append to an answer; empty when nothing.
    fn dialog_report(&self, _id: &str) -> String {
        String::new()
    }

    /// Answers the dialog that stops the page `id`, accepting or dismissing it
    /// with `text` as the prompt's answer, and describes the result.
    ///
    /// # Errors
    /// Returns why there was no dialog to answer.
    fn answer_dialog(
        &self,
        _id: &str,
        _accept: bool,
        _text: Option<&str>,
    ) -> Result<String, String> {
        Err("this host has no dialogs".to_string())
    }

    /// Whether the page `id` exists and answers the protocol, which includes
    /// pages made by [`PageHost::open_context_page`] that [`PageHost::pages`]
    /// does not list. Defaults to being listed.
    fn page_exists(&self, id: &str) -> bool {
        self.pages().iter().any(|page| page.id == id)
    }

    /// Opens a page in a fresh in-memory profile named `partition`, with its
    /// own cookies and storage, and returns its id once it answers the
    /// protocol. With `shown` it opens as an agent tab next to the page
    /// `base`; otherwise it has no tab and is hidden. `size` is the width and
    /// height of a hidden page. The page is reached with the tools by its id
    /// and need not be listed by [`PageHost::pages`].
    ///
    /// # Errors
    /// Returns why no page could be opened; the default says contexts are not
    /// supported.
    fn open_context_page(
        &self,
        _base: &str,
        _partition: &str,
        _size: (u32, u32),
        _shown: bool,
    ) -> Result<String, String> {
        Err("this host cannot open pages in a fresh profile".to_string())
    }

    /// Closes a page made by [`PageHost::open_context_page`]; `shown` is what
    /// it was opened with.
    fn close_context_page(&self, _id: &str, _shown: bool) {}
}

/// The part of the transport that answers for the browser.
struct HostedTransport {
    /// The program that owns the pages.
    host: Arc<dyn PageHost>,
    /// The way back to the connection, set once it exists.
    inbound: Arc<OnceLock<Inbound>>,
}

/// What the embedder uses to tell the connection what its pages do.
#[derive(Clone)]
pub struct HostFeed {
    /// The way into the connection.
    inbound: Arc<OnceLock<Inbound>>,
}

/// Builds a browser-level connection over the pages of `host`.
///
/// Returns the connection, to hand to [`crate::Browser::hosted`], and the feed
/// the embedder pushes its pages' DevTools messages into.
pub fn hosted(host: Arc<dyn PageHost>) -> (Cdp, HostFeed) {
    let inbound = Arc::new(OnceLock::new());
    let transport = HostedTransport {
        host,
        inbound: inbound.clone(),
    };
    let (cdp, entry) = Cdp::with_transport(transport);
    let _ = inbound.set(entry);
    (cdp, HostFeed { inbound })
}

/// The session id of the page `id`.
fn session_of(id: &str) -> String {
    format!("{SESSION_PREFIX}{id}")
}

/// The page id a session id names.
fn page_of(session: &str) -> Option<&str> {
    session.strip_prefix(SESSION_PREFIX)
}

/// The `targetInfo` object of a page.
fn target_info(entry: &PageEntry) -> Value {
    json!({
        "targetId": entry.id,
        "type": "page",
        "title": entry.title,
        "url": entry.url,
        "attached": false,
    })
}

impl HostFeed {
    /// Hands a frame to the connection.
    fn deliver(&self, frame: &str) {
        if let Some(inbound) = self.inbound.get() {
            inbound.deliver(frame);
        }
    }

    /// Passes one DevTools message of the page `id`, an answer or an event,
    /// on to the connection under the page's session.
    pub fn page_message(&self, id: &str, message: &str) {
        let Some(rest) = message.strip_prefix('{') else {
            return;
        };
        let session = session_of(id);
        self.deliver(&format!("{{\"sessionId\":\"{session}\",{rest}"));
    }

    /// Tells the connection that the page `entry` opened.
    pub fn page_opened(&self, entry: &PageEntry) {
        let event = json!({
            "method": "Target.targetCreated",
            "params": { "targetInfo": target_info(entry) },
        });
        self.deliver(&event.to_string());
    }

    /// Tells the connection that the page `id` closed.
    pub fn page_closed(&self, id: &str) {
        let event = json!({
            "method": "Target.targetDestroyed",
            "params": { "targetId": id },
        });
        self.deliver(&event.to_string());
    }
}

impl HostedTransport {
    /// Answers command `id` with `result`.
    fn reply(&self, id: u64, result: Value) {
        if let Some(inbound) = self.inbound.get() {
            inbound.deliver(&json!({ "id": id, "result": result }).to_string());
        }
    }

    /// Answers command `id` with a protocol error.
    fn fail(&self, id: u64, message: &str) {
        if let Some(inbound) = self.inbound.get() {
            let error = json!({ "id": id, "error": { "code": -32000, "message": message } });
            inbound.deliver(&error.to_string());
        }
    }

    /// Runs `work` on a thread of its own and answers command `id` with what it
    /// gives, because the host may block.
    fn later(
        &self,
        id: u64,
        work: impl FnOnce(&dyn PageHost) -> Result<Value, String> + Send + 'static,
    ) {
        let host = self.host.clone();
        let inbound = self.inbound.clone();
        std::thread::spawn(move || {
            let answer = match work(host.as_ref()) {
                Ok(result) => json!({ "id": id, "result": result }),
                Err(message) => {
                    json!({ "id": id, "error": { "code": -32000, "message": message } })
                }
            };
            if let Some(inbound) = inbound.get() {
                inbound.deliver(&answer.to_string());
            }
        });
    }

    /// Answers a command that has no session: the `Target` domain and the few
    /// browser-level commands the tools send.
    fn browser_command(&self, id: u64, method: &str, params: &Value) {
        let target = params
            .get("targetId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        match method {
            "Target.getTargets" => {
                let infos: Vec<Value> = self.host.pages().iter().map(target_info).collect();
                self.reply(id, json!({ "targetInfos": infos }));
            }
            "Target.attachToTarget" => {
                if self.host.page_exists(&target) {
                    self.reply(id, json!({ "sessionId": session_of(&target) }));
                } else {
                    self.fail(id, "No target with given id found");
                }
            }
            "Target.createTarget" => {
                let url = params
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                self.later(id, move |host| {
                    let id = host.open_page(&url)?;
                    Ok(json!({ "targetId": id }))
                });
            }
            "Target.closeTarget" => {
                self.later(id, move |host| {
                    host.close_page(&target)?;
                    Ok(json!({ "success": true }))
                });
            }
            "Target.activateTarget" => {
                self.later(id, move |host| {
                    host.activate_page(&target)?;
                    Ok(json!({}))
                });
            }
            "SystemInfo.getInfo" => self.reply(id, json!({ "commandLine": "" })),
            "Target.detachFromTarget"
            | "Target.setDiscoverTargets"
            | "Target.setAutoAttach"
            | "Browser.setDownloadBehavior" => self.reply(id, json!({})),
            other => self.fail(id, &format!("'{other}' wasn't found")),
        }
    }
}

impl Transport for HostedTransport {
    /// Routes a frame to its page, or answers it as the browser.
    fn send(&self, frame: String) -> Result<(), String> {
        let parsed: Value = serde_json::from_str(&frame).map_err(|error| error.to_string())?;
        let id = parsed.get("id").and_then(Value::as_u64).unwrap_or(0);
        let session = parsed.get("sessionId").and_then(Value::as_str);
        let Some(session) = session else {
            let method = parsed
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let params = parsed.get("params").unwrap_or(&Value::Null);
            self.browser_command(id, method, params);
            return Ok(());
        };
        let page = page_of(session)
            .ok_or_else(|| format!("no session {session}"))?
            .to_string();
        let mut bare = parsed;
        if let Some(object) = bare.as_object_mut() {
            object.remove("sessionId");
        }
        if let Err(reason) = self.host.send_to_page(&page, bare.to_string()) {
            self.fail(id, &reason);
        }
        Ok(())
    }
}
