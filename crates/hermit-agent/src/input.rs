//! Pointer and file actions beyond a plain click: click at coordinates,
//! check or uncheck, drag and drop, and file upload, plus the pure helpers of
//! pointer motion.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;

use crate::actions::{Located, Spot};
use crate::cdp::Event;
use crate::error::{Error, Result};
use crate::page::{Outcome, Page};
use crate::settle::SettleKind;

/// Steps the pointer takes on its way to a human-like click.
pub(crate) const HUMAN_STEPS: u32 = 14;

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
        self.set_pointer(x, y);
        Ok(())
    }

    /// Clicks at viewport coordinates, with real mouse events.
    ///
    /// # Errors
    /// Propagates CDP errors.
    pub async fn click_at(&self, x: f64, y: f64) -> Result<Outcome> {
        let spot = Spot {
            x: Some(x),
            y: Some(y),
            ..Spot::default()
        };
        self.click_spot(&spot, false).await
    }

    /// Makes a checkbox, radio button or ARIA checkable `checked` or not,
    /// clicking it only when its state differs.
    ///
    /// # Errors
    /// Returns [`Error::Page`] when the element is not checkable, when a radio
    /// button is asked to be unchecked, or when the click did not change it.
    pub async fn check(&self, reference: &str, checked: bool) -> Result<Outcome> {
        self.check_in(Some(reference), None, checked).await
    }

    /// Checks like [`Page::check`], with the element named by a ref or a CSS
    /// selector.
    ///
    /// # Errors
    /// As [`Page::check`], plus the errors of [`Page::resolve_target`].
    pub async fn check_in(
        &self,
        reference: Option<&str>,
        selector: Option<&str>,
        checked: bool,
    ) -> Result<Outcome> {
        let mark = self.mark();
        let target = self.resolve_target(reference, selector).await?;
        let object = target.object.clone();
        let label = target.label.clone();
        let state = self.call_on(&object, CHECKED_JS, vec![]).await?;
        let Some(current) = state.as_bool() else {
            return Err(Error::Page(format!(
                "{label} is not a checkbox, radio or switch"
            )));
        };
        let word = if checked { "checked" } else { "unchecked" };
        if current == checked {
            return self
                .finish(
                    &mark,
                    format!("{label} already {word}"),
                    target.number,
                    None,
                )
                .await;
        }
        let radio = self.call_on(&object, IS_RADIO_JS, vec![]).await?;
        if !checked && radio == Value::Bool(true) {
            return Err(Error::Page(format!(
                "{label} is a radio button; check another one in its group instead"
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
                "clicking {label} did not leave it {word}"
            )));
        }
        self.finish(
            &mark,
            format!("{word} {label}"),
            target.number,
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
        self.drag_spots(&Spot::element(from), &Spot::element(to))
            .await
    }

    /// Drags like [`Page::drag`], each end being an element (ref or
    /// selector) or a viewport point.
    ///
    /// # Errors
    /// As [`Page::click_spot`]; the message names the end that failed.
    pub async fn drag_spots(&self, from: &Spot, to: &Spot) -> Result<Outcome> {
        let mark = self.mark();
        let start = self
            .locate(from, false)
            .await
            .map_err(|e| Error::InvalidArgument(format!("from: {e}")))?;
        let end = self
            .locate(to, false)
            .await
            .map_err(|e| Error::InvalidArgument(format!("to: {e}")))?;
        let draggable = match &start.target {
            Some(t) => self.call_on(&t.object, DRAGGABLE_JS, vec![]).await? == Value::Bool(true),
            None => false,
        };
        let mut rx = self.inner.cdp.subscribe();
        self.call("Input.setInterceptDrags", json!({"enabled": true}))
            .await?;
        let moved = self
            .drag_gesture((start.x, start.y), (end.x, end.y), draggable, &mut rx)
            .await;
        let _ = self
            .call("Input.setInterceptDrags", json!({"enabled": false}))
            .await;
        moved?;
        let name = |at: &Located| match &at.target {
            Some(t) => t.label.clone(),
            None => format!("({}, {})", at.x, at.y),
        };
        let message = format!("dragged {} to {}", name(&start), name(&end));
        self.finish(
            &mark,
            message,
            end.target.and_then(|t| t.number),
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
        self.upload_in(Some(reference), None, paths).await
    }

    /// Uploads like [`Page::upload`], with the input named by a ref or a CSS
    /// selector.
    ///
    /// # Errors
    /// As [`Page::upload`], plus the errors of [`Page::resolve_target`].
    pub async fn upload_in(
        &self,
        reference: Option<&str>,
        selector: Option<&str>,
        paths: &[String],
    ) -> Result<Outcome> {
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
        let target = self.resolve_target(reference, selector).await?;
        self.call(
            "DOM.setFileInputFiles",
            json!({"objectId": target.object, "files": files}),
        )
        .await?;
        self.finish(
            &mark,
            format!("uploaded {} file(s) to {}", files.len(), target.label),
            target.number,
            Some(SettleKind::Action),
        )
        .await
    }
}

/// A fraction of one from the clock, enough to vary a pause.
pub(crate) fn unit() -> f64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    f64::from(nanos % 10_000) / 10_000.0
}

/// The points of an eased path from `from` to `to` in `steps` steps, each
/// rounded to a whole pixel; the last is `to`.
pub(crate) fn glide_path(from: (f64, f64), to: (f64, f64), steps: u32) -> Vec<(f64, f64)> {
    (1..=steps)
        .map(|step| {
            let along = f64::from(step) / f64::from(steps);
            let eased = if along < 0.5 {
                2.0 * along * along
            } else {
                1.0 - (-2.0 * along + 2.0).powi(2) / 2.0
            };
            (
                (from.0 + (to.0 - from.0) * eased).round(),
                (from.1 + (to.1 - from.1) * eased).round(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The eased path takes every step, starts slowly and ends on the target.
    #[test]
    fn glide_ends_on_the_target() {
        let path = glide_path((0.0, 0.0), (100.0, 50.0), HUMAN_STEPS);
        assert_eq!(path.len(), HUMAN_STEPS as usize);
        assert_eq!(path.last(), Some(&(100.0, 50.0)));
        assert!(path[0].0 < 100.0 / f64::from(HUMAN_STEPS));
    }
}
