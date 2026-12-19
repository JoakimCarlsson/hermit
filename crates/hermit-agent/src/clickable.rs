//! Clickable elements that have no ARIA role: `div`s and `span`s that act as
//! buttons through a click handler or a pointer cursor.
//!
//! One in-page pass lists them, bounded in time and count; the browser's
//! DOM domain turns the elements into backend node ids, which the snapshot
//! matches against accessibility nodes (see `AxTree::mark_clickable`).

use futures_util::future::join_all;
use serde_json::{Value, json};

use crate::page::Page;

/// Object group of the in-page result, released after each pass.
const GROUP: &str = "hermit-clickable";

/// In-page pass returning `[element, label, element, label, ...]`.
///
/// An element qualifies when its cursor is `pointer` (and its parent's is
/// not, so only the outermost element of a clickable region counts) or it has
/// an `onclick` handler; it must be visible, must not be or contain a native
/// or ARIA control, and must have a text, `aria-label` or `title`. The pass
/// stops after 40 ms, 8 000 elements or 200 hits.
const DETECT_JS: &str = r#"(() => {
  const t0 = performance.now();
  if (!document.body) return [];
  const CONTROL = 'a[href],button,input,select,textarea,summary,label,option,[role=button],[role=link],[role=menuitem],[role=menuitemcheckbox],[role=menuitemradio],[role=tab],[role=checkbox],[role=radio],[role=switch],[role=option],[role=combobox],[role=textbox],[role=searchbox],[role=slider],[role=spinbutton],[role=treeitem]';
  const pointer = new Map();
  const out = [];
  const all = document.body.querySelectorAll('*');
  const max = Math.min(all.length, 8000);
  for (let i = 0; i < max && out.length < 400; i++) {
    if ((i & 127) === 0 && performance.now() - t0 > 40) break;
    const el = all[i];
    const cs = getComputedStyle(el);
    const isPointer = cs.cursor === 'pointer';
    pointer.set(el, isPointer);
    const parent = el.parentElement;
    if (isPointer && parent && pointer.get(parent) === true) continue;
    if (!isPointer && typeof el.onclick !== 'function') continue;
    if (cs.visibility === 'hidden' || cs.display === 'none') continue;
    if (el.closest(CONTROL) || el.querySelector(CONTROL)) continue;
    const r = el.getBoundingClientRect();
    if (r.width < 4 || r.height < 4) continue;
    const label = (el.getAttribute('aria-label') || el.getAttribute('title') || el.innerText || el.textContent || '').replace(/\s+/g, ' ').trim().slice(0, 80);
    if (!label) continue;
    out.push(el, label);
  }
  return out;
})()"#;

impl Page {
    /// Finds the clickable elements without a role in the main frame and
    /// returns `(backend node id, label)` pairs in document order. Failures
    /// (a page that is navigating, say) yield no elements.
    pub(crate) async fn clickables(&self) -> Vec<(i64, String)> {
        let found = self.detect_clickables().await.unwrap_or_default();
        let _ = self
            .call("Runtime.releaseObjectGroup", json!({"objectGroup": GROUP}))
            .await;
        found
    }

    /// Runs the in-page pass and resolves its elements to backend ids.
    async fn detect_clickables(&self) -> Option<Vec<(i64, String)>> {
        let r = self
            .call(
                "Runtime.evaluate",
                json!({"expression": DETECT_JS, "returnByValue": false, "objectGroup": GROUP}),
            )
            .await
            .ok()?;
        let array = r["result"]["objectId"].as_str()?.to_string();
        let count = r["result"]["description"]
            .as_str()?
            .strip_prefix("Array(")?
            .strip_suffix(')')?
            .parse::<usize>()
            .ok()?;
        if count == 0 {
            return Some(Vec::new());
        }
        let props = self
            .call(
                "Runtime.getProperties",
                json!({"objectId": array, "ownProperties": true}),
            )
            .await
            .ok()?;
        let mut slots: Vec<(usize, &Value)> = props["result"]
            .as_array()?
            .iter()
            .filter_map(|p| Some((p["name"].as_str()?.parse::<usize>().ok()?, &p["value"])))
            .collect();
        slots.sort_by_key(|(i, _)| *i);
        let pairs: Vec<(&str, &str)> = slots
            .chunks(2)
            .filter_map(|c| match c {
                [(_, el), (_, label)] => Some((el["objectId"].as_str()?, label["value"].as_str()?)),
                _ => None,
            })
            .collect();
        let described = join_all(
            pairs
                .iter()
                .map(|(object, _)| self.call("DOM.describeNode", json!({"objectId": object}))),
        )
        .await;
        Some(
            described
                .into_iter()
                .zip(&pairs)
                .filter_map(|(d, (_, label))| {
                    let backend = d.ok()?["node"]["backendNodeId"].as_i64()?;
                    Some((backend, (*label).to_string()))
                })
                .collect(),
        )
    }
}
