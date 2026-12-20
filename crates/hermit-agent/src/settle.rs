//! Waiting for a page to become quiet after an action.
//!
//! A `MutationObserver` installed in every document records the time of the
//! last DOM mutation. After an action the page counts as settled once
//! [`QUIET_MS`] pass without a mutation; the wait is cut off at
//! [`ACTION_CAP_MS`] (or [`NAVIGATION_CAP_MS`] after a navigation).

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::page::Page;

/// Milliseconds without a DOM mutation after which a page is settled.
pub const QUIET_MS: u64 = 100;

/// Longest settle wait after an ordinary action, in milliseconds.
pub const ACTION_CAP_MS: u64 = 600;

/// Longest settle wait after a navigation, in milliseconds.
pub const NAVIGATION_CAP_MS: u64 = 1500;

/// Milliseconds after which a pointer move or scroll that mutated nothing
/// counts as settled.
pub const LIGHT_QUIET_MS: u64 = 30;

/// Script installed in every document: records the last mutation time.
pub const INSTALL_JS: &str = "(() => { if (window.__hermit) return; const s = { last: performance.now() }; window.__hermit = s; const obs = new MutationObserver(() => { s.last = performance.now(); }); obs.observe(document, { subtree: true, childList: true, attributes: true, characterData: true }); })()";

/// Which cap applies to a settle wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettleKind {
    /// After a pointer move or scroll: capped at [`ACTION_CAP_MS`], and over
    /// after [`LIGHT_QUIET_MS`] when nothing in the page mutated.
    Light,
    /// After a click, key press or similar: capped at [`ACTION_CAP_MS`].
    Action,
    /// After a navigation: capped at [`NAVIGATION_CAP_MS`].
    Navigation,
}

impl SettleKind {
    /// The cap of this kind in milliseconds.
    pub fn cap_ms(self) -> u64 {
        match self {
            SettleKind::Light | SettleKind::Action => ACTION_CAP_MS,
            SettleKind::Navigation => NAVIGATION_CAP_MS,
        }
    }

    /// Milliseconds after which a page that did not mutate counts as settled
    /// (0: the regular quiet time always applies).
    pub fn fast_ms(self) -> u64 {
        match self {
            SettleKind::Light => LIGHT_QUIET_MS,
            SettleKind::Action | SettleKind::Navigation => 0,
        }
    }

    /// The kind that covers both `self` and `other`: the longer wait wins.
    pub fn max(self, other: SettleKind) -> SettleKind {
        let rank = |k: SettleKind| match k {
            SettleKind::Light => 0,
            SettleKind::Action => 1,
            SettleKind::Navigation => 2,
        };
        if rank(other) > rank(self) {
            other
        } else {
            self
        }
    }
}

/// How a settle wait ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settled {
    /// Milliseconds waited.
    pub waited_ms: u64,
    /// Whether the cap ended the wait while mutations were still coming.
    pub capped: bool,
}

/// Builds the in-page promise that resolves once `quiet` ms pass without a
/// mutation or `cap` ms elapse; it resolves to `{capped: bool}`.
///
/// The page counts as active until `since` ms before the wait starts (the end
/// of the action), so the wait ends `quiet` ms after the later of the last
/// mutation and the action, never at a coarser poll boundary. With `fast`
/// above zero the wait also ends `fast` ms after the action when no mutation
/// happened since the action ended; any later mutation falls back to the
/// `quiet` rule.
fn wait_script(quiet: u64, cap: u64, since: u64, fast: u64) -> String {
    format!(
        "new Promise(res => {{ const s = window.__hermit; const t0 = performance.now(); if (!s) {{ setTimeout(() => res({{capped: false}}), {quiet}); return; }} const end = t0 - {since}; s.last = Math.max(s.last, end); const tick = () => {{ const n = performance.now(); const idle = n - s.last; const el = n - t0; if (idle >= {quiet}) res({{capped: false}}); else if (el >= {cap}) res({{capped: true}}); else setTimeout(tick, Math.max(1, Math.min({quiet} - idle, {cap} - el))); }}; if ({fast} > 0) {{ setTimeout(() => {{ if (s.last > end) tick(); else res({{capped: false}}); }}, Math.max(0, {fast} - {since})); return; }} setTimeout(tick, Math.max(0, {quiet} - (t0 - s.last))); }})"
    )
}

impl Page {
    /// Waits for the page to settle: 100 ms without DOM mutations, capped at
    /// 600 ms after an action and 1.5 s after a navigation.
    ///
    /// While the main frame is loading the wait is extended to the
    /// navigation cap, so actions that navigate (form submits) are covered.
    /// Never fails: if the page cannot be evaluated the cap simply elapses.
    pub async fn settle(&self, kind: SettleKind) -> Settled {
        self.settle_since(kind, 0).await
    }

    /// Like [`Page::settle`] for an action that ended `since_ms` ago: that
    /// time already counts as quiet and against the cap.
    pub async fn settle_since(&self, kind: SettleKind, since_ms: u64) -> Settled {
        let start = Instant::now();
        let mut cap = kind.cap_ms().saturating_sub(since_ms).max(50);
        loop {
            let elapsed = start.elapsed().as_millis() as u64;
            if self.inner.loading.load(Ordering::SeqCst) {
                cap = cap.max(NAVIGATION_CAP_MS.saturating_sub(since_ms));
            }
            if elapsed >= cap {
                return Settled {
                    waited_ms: elapsed,
                    capped: true,
                };
            }
            let changed = self.inner.loading_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.inner.loading.load(Ordering::SeqCst) {
                let _ = tokio::time::timeout(Duration::from_millis(cap - elapsed), changed).await;
                continue;
            }
            let remaining = cap - elapsed;
            let run = tokio::time::timeout(
                Duration::from_millis(remaining + 100),
                self.eval(&wait_script(QUIET_MS, remaining, since_ms, kind.fast_ms())),
            )
            .await;
            match run {
                Ok(Ok(v)) if !self.inner.loading.load(Ordering::SeqCst) => {
                    return Settled {
                        waited_ms: start.elapsed().as_millis() as u64,
                        capped: v.get("capped").and_then(Value::as_bool).unwrap_or(false),
                    };
                }
                Ok(Ok(_)) => {}
                _ => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Caps match the documented values.
    #[test]
    fn caps() {
        assert_eq!(SettleKind::Action.cap_ms(), 600);
        assert_eq!(SettleKind::Navigation.cap_ms(), 1500);
        assert_eq!(SettleKind::Light.cap_ms(), 600);
        assert_eq!(SettleKind::Light.fast_ms(), 30);
        assert_eq!(SettleKind::Action.fast_ms(), 0);
        assert_eq!(
            SettleKind::Light.max(SettleKind::Action),
            SettleKind::Action
        );
        assert_eq!(
            SettleKind::Navigation.max(SettleKind::Light),
            SettleKind::Navigation
        );
    }

    /// The wait script embeds both timings.
    #[test]
    fn script_embeds_timings() {
        let s = wait_script(100, 600, 0, 30);
        assert!(s.contains("idle >= 100") && s.contains("el >= 600"));
    }
}
