//! Pointer and file actions beyond a plain click: click at coordinates,
//! check or uncheck, drag and drop, and file upload.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;

use crate::cdp::Event;
use crate::error::{Error, Result};
use crate::page::{Outcome, Page};
use crate::refs::format_ref;
use crate::settle::SettleKind;

/// Mouse steps between the start and the end of a drag.
const DRAG_STEPS: u32 = 6;

/// How long a drag of a draggable element waits for the browser to report
/// the drag it started.
const DRAG_WAIT: Duration = Duration::from_millis(1000);

/// Whether the element (or its parent, for a text node) can start an HTML5
/// drag: `draggable=true`, an image or a link.
const DRAGGABLE_JS: &str = "function() { const e = this.nodeType === 1 ? this : this.parentElement; return !!(e && e.closest('[draggable=true], img, a[href]')); }";

/// Reads whether a checkbox, radio button or ARIA checkable is checked;
/// `null` when the element is none of those.
const CHECKED_JS: &str = "function() { if (this.type === 'checkbox' || this.type === 'radio') return this.checked; const a = this.getAttribute('aria-checked'); if (a === 'true') return true; if (a === 'false') return false; return null; }";

/// Whether the element is a radio button.
const IS_RADIO_JS: &str = "function() { return this.type === 'radio'; }";

impl Page {
    /// Dispatches one mouse event of a drag; `held` says the left button is
    /// down while the event happens.
    async fn drag_mouse(&self, kind: &str, x: f64, y: f64, held: bool) -> Result<()> {
        let left = held || kind != "mouseMoved";
        self.call(
            "Input.dispatchMouseEvent",
            json!({
                "type": kind,
                "x": x,
                "y": y,
                "button": if left { "left" } else { "none" },
                "buttons": if held { 1 } else { 0 },
                "clickCount": if kind == "mouseMoved" { 0 } else { 1 },
            }),
        )
        .await?;
        Ok(())
    }

    /// Clicks at viewport coordinates, with real mouse events.
    ///
    /// # Errors
    /// Propagates CDP errors.
    pub async fn click_at(&self, x: f64, y: f64) -> Result<Outcome> {
        let mark = self.mark();
        tokio::try_join!(
            self.mouse("mouseMoved", x, y, false),
            self.mouse("mousePressed", x, y, true),
            self.mouse("mouseReleased", x, y, false),
        )?;
        self.finish(
            &mark,
            format!("clicked at ({x}, {y})"),
            None,
            Some(SettleKind::Action),
        )
        .await
    }

    /// Makes a checkbox, radio button or ARIA checkable `checked` or not,
    /// clicking it only when its state differs.
    ///
    /// # Errors
    /// Returns [`Error::Page`] when the element is not checkable, when a radio
    /// button is asked to be unchecked, or when the click did not change it.
    pub async fn check(&self, reference: &str, checked: bool) -> Result<Outcome> {
        let mark = self.mark();
        let (n, object) = self.resolve(reference).await?;
        let state = self.call_on(&object, CHECKED_JS, vec![]).await?;
        let Some(current) = state.as_bool() else {
            return Err(Error::Page(format!(
                "{} is not a checkbox, radio or switch",
                format_ref(n)
            )));
        };
        let word = if checked { "checked" } else { "unchecked" };
        if current == checked {
            return self
                .finish(
                    &mark,
                    format!("{} already {word}", format_ref(n)),
                    Some(n),
                    None,
                )
                .await;
        }
        let radio = self.call_on(&object, IS_RADIO_JS, vec![]).await?;
        if !checked && radio == Value::Bool(true) {
            return Err(Error::Page(format!(
                "{} is a radio button; check another one in its group instead",
                format_ref(n)
            )));
        }
        let (x, y) = self.center_of(&object).await?;
        tokio::try_join!(
            self.mouse("mouseMoved", x, y, false),
            self.mouse("mousePressed", x, y, true),
            self.mouse("mouseReleased", x, y, false),
        )?;
        let now = self.call_on(&object, CHECKED_JS, vec![]).await?;
        if now.as_bool() != Some(checked) {
            return Err(Error::Page(format!(
                "clicking {} did not leave it {word}",
                format_ref(n)
            )));
        }
        self.finish(
            &mark,
            format!("{word} {}", format_ref(n)),
            Some(n),
            Some(SettleKind::Action),
        )
        .await
    }

    /// Drags the element `from` onto the element `to` with real mouse events;
    /// HTML5 drag and drop is completed through drag interception.
    ///
    /// Both elements should be in view: the pointer coordinates are taken from
    /// their boxes before the drag starts.
    ///
    /// # Errors
    /// Same as [`Page::click`].
    pub async fn drag(&self, from: &str, to: &str) -> Result<Outcome> {
        let mark = self.mark();
        let (from_n, from_object) = self.resolve(from).await?;
        let (to_n, to_object) = self.resolve(to).await?;
        let (sx, sy) = self.center_of(&from_object).await?;
        let (tx, ty) = self.center_of(&to_object).await?;
        let draggable =
            self.call_on(&from_object, DRAGGABLE_JS, vec![]).await? == Value::Bool(true);
        let mut rx = self.inner.cdp.subscribe();
        self.call("Input.setInterceptDrags", json!({"enabled": true}))
            .await?;
        let moved = self
            .drag_gesture((sx, sy), (tx, ty), draggable, &mut rx)
            .await;
        let _ = self
            .call("Input.setInterceptDrags", json!({"enabled": false}))
            .await;
        moved?;
        self.finish(
            &mark,
            format!("dragged {} to {}", format_ref(from_n), format_ref(to_n)),
            Some(to_n),
            Some(SettleKind::Action),
        )
        .await
    }

    /// Performs the press, the moves and the release of a drag, completing an
    /// intercepted HTML5 drag with drag events on the target. `draggable`
    /// says whether the source can start an HTML5 drag, so the intercept
    /// event is awaited.
    async fn drag_gesture(
        &self,
        (sx, sy): (f64, f64),
        (tx, ty): (f64, f64),
        draggable: bool,
        rx: &mut Receiver<Event>,
    ) -> Result<()> {
        self.drag_mouse("mouseMoved", sx, sy, false).await?;
        self.drag_mouse("mousePressed", sx, sy, true).await?;
        for step in 1..=DRAG_STEPS {
            let f = f64::from(step) / f64::from(DRAG_STEPS);
            self.drag_mouse("mouseMoved", sx + (tx - sx) * f, sy + (ty - sy) * f, true)
                .await?;
        }
        if let Some(data) = self.intercepted_drag(rx, draggable).await {
            for kind in ["dragEnter", "dragOver", "drop"] {
                self.call(
                    "Input.dispatchDragEvent",
                    json!({"type": kind, "x": tx, "y": ty, "data": data}),
                )
                .await?;
            }
        }
        self.drag_mouse("mouseReleased", tx, ty, false).await
    }

    /// The drag data of an `Input.dragIntercepted` event of this tab: what
    /// already arrived, plus, with `wait`, what arrives within [`DRAG_WAIT`].
    async fn intercepted_drag(&self, rx: &mut Receiver<Event>, wait: bool) -> Option<Value> {
        let limit = if wait { DRAG_WAIT } else { Duration::ZERO };
        let deadline = Instant::now() + limit;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, rx.recv()).await {
                Ok(Ok(ev))
                    if ev.method == "Input.dragIntercepted"
                        && ev.session_id.as_deref() == Some(self.inner.session.as_str()) =>
                {
                    return Some(ev.params["data"].clone());
                }
                Ok(Ok(_)) | Ok(Err(RecvError::Lagged(_))) => {}
                _ => return None,
            }
        }
    }

    /// Puts files into the `<input type=file>` behind `reference`; the page
    /// sees them as if chosen in the file dialog.
    ///
    /// # Errors
    /// Returns [`Error::NotFound`] for a path that does not exist and
    /// [`Error::InvalidArgument`] for an empty list; the browser rejects
    /// elements that are not file inputs.
    pub async fn upload(&self, reference: &str, paths: &[String]) -> Result<Outcome> {
        if paths.is_empty() {
            return Err(Error::InvalidArgument(
                "upload needs at least one path".into(),
            ));
        }
        let mut files: Vec<String> = Vec::new();
        for p in paths {
            let absolute: PathBuf = crate::downloads::canonical(Path::new(p))
                .map_err(|e| Error::NotFound(format!("upload file {p}: {e}")))?;
            files.push(absolute.display().to_string());
        }
        let mark = self.mark();
        let (n, object) = self.resolve(reference).await?;
        self.call(
            "DOM.setFileInputFiles",
            json!({"objectId": object, "files": files}),
        )
        .await?;
        self.finish(
            &mark,
            format!("uploaded {} file(s) to {}", files.len(), format_ref(n)),
            Some(n),
            Some(SettleKind::Action),
        )
        .await
    }
}
