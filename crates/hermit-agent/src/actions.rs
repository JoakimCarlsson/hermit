//! Actions on a page: navigate, click, type, fill, select, press, scroll,
//! hover, wait_for, plus text and screenshot reads. Every action returns an
//! [`Outcome`] carrying the page diff.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::error::{Error, Result};
use crate::keys::{self, Chord, parse_chord};
use crate::page::{Outcome, Page};
use crate::refs::format_ref;
use crate::settle::SettleKind;

/// Longest wait for a page load event after `Page.navigate`.
const LOAD_TIMEOUT: Duration = Duration::from_secs(15);

/// Default timeout of `wait_for` in milliseconds.
pub const DEFAULT_WAIT_MS: u64 = 5000;

/// Largest timeout `wait_for` accepts in milliseconds.
pub const MAX_WAIT_MS: u64 = 60_000;

/// Focuses an element and moves the caret to the end of its content.
const FOCUS_JS: &str = "function() { this.focus(); try { if (typeof this.setSelectionRange === 'function' && typeof this.value === 'string') { const n = this.value.length; this.setSelectionRange(n, n); } else if (this.isContentEditable) { const r = document.createRange(); r.selectNodeContents(this); r.collapse(false); const s = getSelection(); s.removeAllRanges(); s.addRange(r); } } catch (e) {} }";

/// Focuses an element. A contenteditable element gets its whole content
/// selected and `"editable"` is returned so the text can be inserted with real
/// input; any other element gets `v` assigned through the native value setter,
/// `input` and `change` fired, and `"value"` is returned.
const FILL_JS: &str = "function(v) { this.focus(); if (this.isContentEditable) { const r = document.createRange(); r.selectNodeContents(this); const s = getSelection(); s.removeAllRanges(); s.addRange(r); return 'editable'; } const proto = this instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; const d = Object.getOwnPropertyDescriptor(proto, 'value'); if (d && d.set) { d.set.call(this, v); } else { this.value = v; } this.dispatchEvent(new Event('input', { bubbles: true })); this.dispatchEvent(new Event('change', { bubbles: true })); return 'value'; }";

/// Reads the text an element holds: its value, or the text of an editable.
const CONTENT_JS: &str = "function() { return this.isContentEditable ? this.innerText : (typeof this.value === 'string' ? this.value : this.textContent); }";

/// Whether the focused element accepts line breaks: a textarea or an editable.
const MULTILINE_JS: &str = "(() => { const e = document.activeElement; return !!e && (e.tagName === 'TEXTAREA' || e.isContentEditable); })()";

/// Scrolls the nearest descendant, else ancestor, with a non-empty box into
/// view and returns the centre of that box as `[x, y]`, or `null`.
const BOX_FALLBACK_JS: &str = "function() { const ok = e => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; }; let t = Array.from(this.querySelectorAll('*')).find(ok); for (let p = this.parentElement; !t && p; p = p.parentElement) { if (ok(p)) t = p; } if (!t) return null; t.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' }); const r = t.getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; }";

/// Chooses an option of a `<select>` by value or label.
const SELECT_JS: &str = "function(want) { let sel = this; if (sel.tagName === 'OPTION') sel = sel.parentElement; if (!sel || sel.tagName !== 'SELECT') throw new Error('not a select element'); const opts = Array.from(sel.options); const t = s => s.trim(); const lower = want.toLowerCase(); const o = opts.find(o => o.value === want) || opts.find(o => t(o.text) === want || o.label === want) || opts.find(o => t(o.text).toLowerCase() === lower); if (!o) throw new Error('no option ' + JSON.stringify(want) + ' (options: ' + opts.map(o => t(o.text)).join(', ') + ')'); sel.selectedIndex = o.index; sel.dispatchEvent(new Event('input', { bubbles: true })); sel.dispatchEvent(new Event('change', { bubbles: true })); return t(o.text); }";

/// In-page wait: `(mode, arg, gone, timeout)` to a promise of `"now"`,
/// `"later"` or `"timeout"`, settled by a `MutationObserver` and a 250 ms
/// safety timer.
const WAIT_JS: &str = "(mode, arg, gone, timeout) => new Promise(resolve => { const holds = () => mode === 'text' ? (document.body ? document.body.innerText : '').includes(arg) : !!document.querySelector(arg); const done = () => holds() !== gone; if (done()) return resolve('now'); let obs = null, tick = 0, t = 0; const finish = v => { obs.disconnect(); clearInterval(tick); clearTimeout(t); resolve(v); }; const check = () => { if (done()) finish('later'); }; obs = new MutationObserver(check); obs.observe(document, { subtree: true, childList: true, characterData: true, attributes: true }); tick = setInterval(check, 250); t = setTimeout(() => finish('timeout'), timeout); })";

/// Options of [`Page::scroll`].
#[derive(Clone, Debug, Default)]
pub struct ScrollOptions {
    /// Scroll this element into view (takes precedence over `direction`).
    pub reference: Option<String>,
    /// `up`, `down`, `left`, `right`, `top` or `bottom`; default `down`.
    pub direction: Option<String>,
    /// Pixels to scroll; default 80 % of the viewport in that direction.
    pub amount: Option<f64>,
}

/// Options of [`Page::wait_for`]; exactly one of text, selector or reference.
#[derive(Clone, Debug, Default)]
pub struct WaitOptions {
    /// Wait for this text in the page's visible text.
    pub text: Option<String>,
    /// Wait for an element matching this CSS selector.
    pub selector: Option<String>,
    /// Wait for the node of this ref to exist.
    pub reference: Option<String>,
    /// Wait for the condition to become false instead.
    pub gone: bool,
    /// Timeout in milliseconds, [`DEFAULT_WAIT_MS`] when `None`.
    pub timeout_ms: Option<u64>,
}

impl WaitOptions {
    /// Checks that exactly one of text, selector or reference is given.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] otherwise.
    pub fn validate(&self) -> Result<()> {
        let given = [
            self.text.is_some(),
            self.selector.is_some(),
            self.reference.is_some(),
        ];
        if given.iter().filter(|g| **g).count() != 1 {
            return Err(Error::InvalidArgument(
                "a wait condition needs exactly one of text, selector, ref".into(),
            ));
        }
        Ok(())
    }
}

/// Interval between `wait_for` condition checks, in milliseconds.
const WAIT_POLL_MS: u64 = 20;

impl Page {
    /// Navigates to `url`, waits for the load event and for the page to
    /// settle (cap 1.5 s), and returns the new page as a full snapshot.
    ///
    /// # Errors
    /// Returns [`Error::Page`] when the browser reports a navigation error
    /// such as a refused connection.
    pub async fn navigate(&self, url: &str) -> Result<Outcome> {
        let mark = self.mark();
        let mut rx = self.inner.cdp.subscribe();
        let r = self.call("Page.navigate", json!({"url": url})).await?;
        if let Some(e) = r["errorText"].as_str() {
            return Err(Error::Page(format!("navigation to {url} failed: {e}")));
        }
        if r.get("loaderId").is_some() {
            let session = self.inner.session.clone();
            let wait = async {
                loop {
                    match rx.recv().await {
                        Ok(ev)
                            if ev.session_id.as_deref() == Some(session.as_str())
                                && ev.method == "Page.loadEventFired" =>
                        {
                            break;
                        }
                        Ok(_) | Err(RecvError::Lagged(_)) => {}
                        Err(RecvError::Closed) => break,
                    }
                }
            };
            let _ = tokio::time::timeout(LOAD_TIMEOUT, wait).await;
        }
        self.finish(
            &mark,
            format!("navigated to {url}"),
            None,
            Some(SettleKind::Navigation),
        )
        .await
    }

    /// Scrolls an element into view and returns its centre in viewport
    /// coordinates, from the box model. An element without a usable box
    /// (an accessible button whose content lives in descendants, say) falls
    /// back to its nearest descendant, then ancestor, with a non-empty box.
    ///
    /// # Errors
    /// Returns [`Error::Page`] when neither the element nor a relative has a box.
    pub(crate) async fn center_of(&self, object_id: &str) -> Result<(f64, f64)> {
        let (_, model) = tokio::join!(
            self.call("DOM.scrollIntoViewIfNeeded", json!({"objectId": object_id})),
            self.call("DOM.getBoxModel", json!({"objectId": object_id})),
        );
        let quad: Vec<f64> = model
            .ok()
            .and_then(|m| {
                m["model"]["content"]
                    .as_array()
                    .map(|a| a.iter().filter_map(Value::as_f64).collect())
            })
            .unwrap_or_default();
        if quad.len() >= 8 {
            let xs = [quad[0], quad[2], quad[4], quad[6]];
            let ys = [quad[1], quad[3], quad[5], quad[7]];
            let width = xs.iter().cloned().fold(f64::MIN, f64::max)
                - xs.iter().cloned().fold(f64::MAX, f64::min);
            let height = ys.iter().cloned().fold(f64::MIN, f64::max)
                - ys.iter().cloned().fold(f64::MAX, f64::min);
            if width > 0.0 && height > 0.0 {
                return Ok((xs.iter().sum::<f64>() / 4.0, ys.iter().sum::<f64>() / 4.0));
            }
        }
        let centre = self.call_on(object_id, BOX_FALLBACK_JS, vec![]).await?;
        match (centre[0].as_f64(), centre[1].as_f64()) {
            (Some(x), Some(y)) => Ok((x, y)),
            _ => Err(Error::Page(
                "element has an empty box and no descendant or ancestor with one".into(),
            )),
        }
    }

    /// Dispatches one mouse event.
    pub(crate) async fn mouse(&self, kind: &str, x: f64, y: f64, pressed: bool) -> Result<()> {
        self.call(
            "Input.dispatchMouseEvent",
            json!({
                "type": kind,
                "x": x,
                "y": y,
                "button": if kind == "mouseMoved" { "none" } else { "left" },
                "buttons": if pressed { 1 } else { 0 },
                "clickCount": if kind == "mouseMoved" { 0 } else { 1 },
            }),
        )
        .await?;
        Ok(())
    }

    /// Clicks the element `reference` with real mouse events at the centre
    /// of its box model, scrolling it into view first.
    ///
    /// # Errors
    /// Fails with [`Error::StaleRef`] or [`Error::BadRef`] for unusable refs
    /// and [`Error::Page`] when the element has no box.
    pub async fn click(&self, reference: &str) -> Result<Outcome> {
        let mark = self.mark();
        let (n, object) = self.resolve(reference).await?;
        let (x, y) = self.center_of(&object).await?;
        tokio::try_join!(
            self.mouse("mouseMoved", x, y, false),
            self.mouse("mousePressed", x, y, true),
            self.mouse("mouseReleased", x, y, false),
        )?;
        self.finish(
            &mark,
            format!("clicked {}", format_ref(n)),
            Some(n),
            Some(SettleKind::Action),
        )
        .await
    }

    /// Moves the pointer over the element `reference`.
    ///
    /// # Errors
    /// Same as [`Page::click`].
    pub async fn hover(&self, reference: &str) -> Result<Outcome> {
        let mark = self.mark();
        let (n, object) = self.resolve(reference).await?;
        let (x, y) = self.center_of(&object).await?;
        self.mouse("mouseMoved", x, y, false).await?;
        self.finish(
            &mark,
            format!("hovered {}", format_ref(n)),
            Some(n),
            Some(SettleKind::Light),
        )
        .await
    }

    /// The `Input.dispatchKeyEvent` parameters of the down and up events of a
    /// chord.
    fn chord_events(chord: &Chord) -> [Value; 2] {
        let blocked = chord.modifiers & (keys::ALT | keys::CONTROL | keys::META) != 0;
        let text = if blocked {
            None
        } else {
            chord.key.text.clone()
        };
        let mut down = json!({
            "type": if text.is_some() { "keyDown" } else { "rawKeyDown" },
            "modifiers": chord.modifiers,
            "key": chord.key.key,
            "code": chord.key.code,
            "windowsVirtualKeyCode": chord.key.vk,
            "nativeVirtualKeyCode": chord.key.vk,
        });
        if let Some(t) = &text {
            down["text"] = json!(t);
            down["unmodifiedText"] = json!(t);
        }
        if let Some(c) = keys::editing_command(chord) {
            down["commands"] = json!([c]);
        }
        let up = json!({
            "type": "keyUp",
            "modifiers": chord.modifiers,
            "key": chord.key.key,
            "code": chord.key.code,
            "windowsVirtualKeyCode": chord.key.vk,
            "nativeVirtualKeyCode": chord.key.vk,
        });
        [down, up]
    }

    /// Sends key events in order without waiting between them: every frame is
    /// queued on the ordered writer before the first reply is awaited.
    ///
    /// # Errors
    /// The first error of any event.
    async fn dispatch_keys(&self, events: Vec<Value>) -> Result<()> {
        let sends = events
            .into_iter()
            .map(|e| self.call("Input.dispatchKeyEvent", e));
        for reply in futures_util::future::join_all(sends).await {
            reply?;
        }
        Ok(())
    }

    /// Sends the key down and up events of a chord.
    async fn send_chord(&self, chord: &Chord) -> Result<()> {
        self.dispatch_keys(Self::chord_events(chord).into()).await
    }

    /// Focuses the element of `reference` and returns its ref number.
    pub(crate) async fn focus_ref(&self, reference: &str) -> Result<u32> {
        let (n, object) = self.resolve(reference).await?;
        self.call_on(&object, FOCUS_JS, vec![]).await?;
        Ok(n)
    }

    /// Types `text` key by key (all events are queued back to back and their
    /// replies awaited together) into the element `reference` (focused first,
    /// caret at the end) or, without a ref, into the focused element.
    /// `\t` presses Tab. `\n` never submits: in a textarea or an editable it
    /// inserts a line break (Shift+Enter) and in a single-line input it is
    /// skipped; submit explicitly with [`Page::press`].
    ///
    /// # Errors
    /// Fails for unusable refs or when key events are rejected.
    pub async fn type_text(&self, reference: Option<&str>, text: &str) -> Result<Outcome> {
        let mark = self.mark();
        let target = match reference {
            Some(r) => Some(self.focus_ref(r).await?),
            None => None,
        };
        let mut chords: HashMap<char, Chord> = HashMap::new();
        let mut batch: Vec<Value> = Vec::new();
        let mut multiline: Option<bool> = None;
        for c in text.chars() {
            let key = match c {
                '\n' => {
                    if multiline.is_none() {
                        self.dispatch_keys(std::mem::take(&mut batch)).await?;
                        multiline = Some(self.eval(MULTILINE_JS).await? == json!(true));
                    }
                    if multiline != Some(true) {
                        continue;
                    }
                    '\n'
                }
                '\t' => {
                    multiline = None;
                    '\t'
                }
                other => other,
            };
            let chord = match chords.entry(key) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(v) => {
                    let spec = match key {
                        '\n' => "Shift+Enter".to_string(),
                        '\t' => "Tab".to_string(),
                        other => other.to_string(),
                    };
                    v.insert(parse_chord(&spec, &[])?)
                }
            };
            batch.extend(Self::chord_events(chord));
        }
        self.dispatch_keys(batch).await?;
        let what = target.map_or("focused element".to_string(), format_ref);
        self.finish(
            &mark,
            format!("typed {} chars into {what}", text.chars().count()),
            target,
            Some(SettleKind::Action),
        )
        .await
    }

    /// Sets the content of the element `reference` to `text`, replacing it.
    /// Inputs and textareas get their value set with `input` and `change`
    /// fired; a contenteditable editor is emptied with real Control+A and
    /// Delete key presses, so editors that keep their own selection (Lexical,
    /// ProseMirror) drop the old content, and the text is then inserted with
    /// real input events (`\n` becomes a line break, never a submit). The
    /// result is read back, and an editor that still holds other content is
    /// emptied and filled once more.
    ///
    /// # Errors
    /// Fails for unusable refs and returns [`Error::Page`] when the element's
    /// content, ignoring whitespace, is not `text` afterwards.
    pub async fn fill(&self, reference: &str, text: &str) -> Result<Outcome> {
        let mark = self.mark();
        let (n, object) = self.resolve(reference).await?;
        let kind = self.call_on(&object, FILL_JS, vec![json!(text)]).await?;
        let editable = kind == json!("editable");
        if editable {
            self.replace_editable(text).await?;
        }
        let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let mut got = self.content_of(&object).await?;
        if editable && squash(&got) != squash(text) {
            self.call_on(&object, FILL_JS, vec![json!(text)]).await?;
            self.replace_editable(text).await?;
            got = self.content_of(&object).await?;
        }
        if squash(&got) != squash(text) {
            return Err(Error::Page(format!(
                "fill of {} did not take: expected {text:?}, element holds {got:?}",
                format_ref(n)
            )));
        }
        self.finish(
            &mark,
            format!("filled {}", format_ref(n)),
            Some(n),
            Some(SettleKind::Action),
        )
        .await
    }

    /// Reads the text a field or editor holds.
    ///
    /// # Errors
    /// Fails when the element is gone or the browser rejects the call.
    async fn content_of(&self, object: &str) -> Result<String> {
        let got = self.call_on(object, CONTENT_JS, vec![]).await?;
        Ok(got.as_str().unwrap_or_default().to_string())
    }

    /// Empties the focused editor with Control+A and Delete, then inserts
    /// `text` with [`Self::insert_lines`].
    ///
    /// # Errors
    /// Fails when the browser rejects the key or input events.
    async fn replace_editable(&self, text: &str) -> Result<()> {
        self.send_chord(&parse_chord("Control+a", &[])?).await?;
        self.send_chord(&parse_chord("Delete", &[])?).await?;
        self.insert_lines(text).await
    }

    /// Inserts `text` at the selection with `Input.insertText`, with a
    /// Shift+Enter line break between its lines.
    ///
    /// # Errors
    /// Fails when the browser rejects the key or input events.
    async fn insert_lines(&self, text: &str) -> Result<()> {
        let shift_enter = parse_chord("Shift+Enter", &[])?;
        for (i, line) in text.split('\n').enumerate() {
            if i > 0 {
                self.send_chord(&shift_enter).await?;
            }
            if !line.is_empty() {
                self.call("Input.insertText", json!({"text": line})).await?;
            }
        }
        Ok(())
    }

    /// Chooses the option of a `<select>` (ref of the select or of one of
    /// its options) whose value or label equals `choice`.
    ///
    /// # Errors
    /// Returns [`Error::Page`] when the element is no select or has no such
    /// option (the message lists the options).
    pub async fn select(&self, reference: &str, choice: &str) -> Result<Outcome> {
        let mark = self.mark();
        let (n, object) = self.resolve(reference).await?;
        let label = self
            .call_on(&object, SELECT_JS, vec![json!(choice)])
            .await?;
        self.finish(
            &mark,
            format!(
                "selected {} in {}",
                label.as_str().unwrap_or(choice),
                format_ref(n)
            ),
            Some(n),
            Some(SettleKind::Action),
        )
        .await
    }

    /// Presses a key or chord (`Enter`, `Tab`, `Escape`, `a`, `Control+a`)
    /// with optional extra `modifiers`, after focusing `reference` if given.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] for unknown keys or modifiers.
    pub async fn press(
        &self,
        key: &str,
        modifiers: &[String],
        reference: Option<&str>,
    ) -> Result<Outcome> {
        let chord = parse_chord(key, modifiers)?;
        let mark = self.mark();
        let target = match reference {
            Some(r) => Some(self.focus_ref(r).await?),
            None => None,
        };
        self.send_chord(&chord).await?;
        self.finish(
            &mark,
            format!("pressed {key}"),
            target,
            Some(SettleKind::Action),
        )
        .await
    }

    /// Scrolls an element into view, or the page in a direction.
    ///
    /// # Errors
    /// Returns [`Error::InvalidArgument`] for an unknown direction.
    pub async fn scroll(&self, opts: &ScrollOptions) -> Result<Outcome> {
        let mark = self.mark();
        let message = if let Some(r) = &opts.reference {
            let (n, object) = self.resolve(r).await?;
            self.call_on(
                &object,
                "function() { this.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' }); }",
                vec![],
            )
            .await?;
            format!("scrolled {} into view", format_ref(n))
        } else {
            let direction = opts.direction.clone().unwrap_or_else(|| "down".into());
            if !["up", "down", "left", "right", "top", "bottom"].contains(&direction.as_str()) {
                return Err(Error::InvalidArgument(format!(
                    "unknown scroll direction {direction:?}"
                )));
            }
            let script = format!(
                "(() => {{ const dir = {}; const amt = {}; const el = document.scrollingElement || document.documentElement; const h = amt === null ? window.innerHeight * 0.8 : amt; const w = amt === null ? window.innerWidth * 0.8 : amt; let x = 0, y = 0; if (dir === 'down') y = h; else if (dir === 'up') y = -h; else if (dir === 'right') x = w; else if (dir === 'left') x = -w; else if (dir === 'top') y = -el.scrollTop; else y = el.scrollHeight; window.scrollBy({{ left: x, top: y, behavior: 'instant' }}); return 'scrolled ' + dir + ' to x=' + Math.round(window.scrollX) + ' y=' + Math.round(window.scrollY) + ' of ' + (el.scrollHeight - window.innerHeight); }})()",
                json!(direction),
                json!(opts.amount),
            );
            self.eval(&script)
                .await?
                .as_str()
                .unwrap_or("scrolled")
                .to_string()
        };
        self.finish(&mark, message, None, Some(SettleKind::Light))
            .await
    }

    /// Checks whether the wait condition currently holds.
    pub(crate) async fn wait_holds(&self, opts: &WaitOptions) -> bool {
        if let Some(t) = &opts.text {
            let js = format!(
                "(document.body ? document.body.innerText : '').includes({})",
                json!(t)
            );
            return self
                .eval(&js)
                .await
                .map(|v| v == json!(true))
                .unwrap_or(false);
        }
        if let Some(s) = &opts.selector {
            let js = format!("!!document.querySelector({})", json!(s));
            return self
                .eval(&js)
                .await
                .map(|v| v == json!(true))
                .unwrap_or(false);
        }
        if let Some(r) = &opts.reference {
            return self.ref_is_live(r).await;
        }
        false
    }

    /// Waits until text, selector or ref appears (or, with `gone`, vanishes):
    /// text and selector waits resolve inside the page on DOM mutations, and
    /// fall back to polling every [`WAIT_POLL_MS`] ms when the page cannot
    /// answer; ref waits poll.
    ///
    /// # Errors
    /// Returns [`Error::Timeout`] when the condition does not come true in
    /// time and [`Error::InvalidArgument`] unless exactly one of text,
    /// selector or reference is given.
    pub async fn wait_for(&self, opts: &WaitOptions) -> Result<Outcome> {
        opts.validate()?;
        let timeout = opts.timeout_ms.unwrap_or(DEFAULT_WAIT_MS).min(MAX_WAIT_MS);
        let mark = self.mark();
        let start = Instant::now();
        let what = opts
            .text
            .clone()
            .map(|t| format!("text {t:?}"))
            .or_else(|| opts.selector.clone().map(|s| format!("selector {s}")))
            .or_else(|| opts.reference.clone().map(|r| format!("ref {r}")))
            .unwrap_or_default();
        let in_page = if opts.reference.is_none() {
            self.wait_in_page(opts, timeout, &what).await
        } else {
            None
        };
        let polls = match in_page {
            Some(done) => done?,
            None => self.poll_wait(opts, &what, start, timeout).await?,
        };
        if self.quick {
            crate::cdp::lock(&self.inner.pending).take();
        }
        let verb = if opts.gone { "gone" } else { "found" };
        let kind = (polls > 0).then_some(SettleKind::Action);
        self.finish(
            &mark,
            format!("{what} {verb} after {} ms", start.elapsed().as_millis()),
            None,
            kind,
        )
        .await
    }

    /// Error of a wait that ran out of time.
    fn wait_timeout(opts: &WaitOptions, what: &str, timeout: u64) -> Error {
        Error::Timeout(format!(
            "{what} {} after {timeout} ms",
            if opts.gone {
                "still present"
            } else {
                "not found"
            }
        ))
    }

    /// Waits for a text or selector condition with one in-page promise that a
    /// `MutationObserver` (and a slow safety timer) resolves. Returns the
    /// number of polls (0 when it already held), or `None` when the page
    /// could not answer, such as when a navigation destroyed the context.
    async fn wait_in_page(
        &self,
        opts: &WaitOptions,
        timeout: u64,
        what: &str,
    ) -> Option<Result<u32>> {
        let (mode, arg) = match (&opts.text, &opts.selector) {
            (Some(t), _) => ("text", t),
            (None, Some(s)) => ("selector", s),
            (None, None) => return None,
        };
        let expression = format!(
            "({WAIT_JS})({}, {}, {}, {timeout})",
            json!(mode),
            json!(arg),
            opts.gone
        );
        match self.eval(&expression).await.ok()?.as_str()? {
            "now" => Some(Ok(0)),
            "later" => Some(Ok(1)),
            _ => Some(Err(Self::wait_timeout(opts, what, timeout))),
        }
    }

    /// Polls the wait condition every [`WAIT_POLL_MS`] until it holds (or,
    /// with `gone`, stops holding) and returns the number of polls.
    ///
    /// # Errors
    /// Returns [`Error::Timeout`] after `timeout` milliseconds since `start`.
    async fn poll_wait(
        &self,
        opts: &WaitOptions,
        what: &str,
        start: Instant,
        timeout: u64,
    ) -> Result<u32> {
        let mut polls = 0u32;
        loop {
            if self.wait_holds(opts).await != opts.gone {
                return Ok(polls);
            }
            if start.elapsed() >= Duration::from_millis(timeout) {
                return Err(Self::wait_timeout(opts, what, timeout));
            }
            polls += 1;
            tokio::time::sleep(Duration::from_millis(WAIT_POLL_MS)).await;
        }
    }

    /// The visible text of the page (`document.body.innerText`).
    ///
    /// # Errors
    /// Propagates CDP errors.
    pub async fn text(&self) -> Result<String> {
        let v = self
            .eval("document.body ? document.body.innerText : ''")
            .await?;
        Ok(v.as_str().unwrap_or_default().to_string())
    }

    /// Captures a PNG screenshot of the viewport, or of the whole page with
    /// `full_page`.
    ///
    /// # Errors
    /// Propagates CDP errors.
    pub async fn screenshot(&self, full_page: bool) -> Result<Vec<u8>> {
        let r = self
            .call(
                "Page.captureScreenshot",
                json!({"format": "png", "captureBeyondViewport": full_page}),
            )
            .await?;
        keys::base64_decode(r["data"].as_str().unwrap_or_default())
    }
}
