//! The blocker: the live filter engine, the allowlist and the per-tab counters.
//!
//! One [`Blocker`] lives in the browser process. The network callbacks run on
//! Chromium's IO thread and the cosmetic callbacks on the UI thread, so
//! everything here is behind locks held for a few instructions: the engine is
//! swapped as a whole `Arc`, the allowlist likewise, and the tab table is read
//! under a shared lock and counts with atomics.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use adblock::Engine;
use adblock::request::Request;

use super::allow::{AllowList, host_of};
use super::cosmetic;
use super::kind::ResourceKind;
use crate::protocol::TabBlocked;

/// Most distinct blocked addresses remembered per document.
const MAX_SEEN: usize = 50_000;

/// Most latency samples kept when statistics are on.
const MAX_SAMPLES: usize = 200_000;

/// What the blocker knows about the page a tab shows.
#[derive(Debug)]
struct Tab {
    /// Address of the top-level document.
    url: Arc<str>,
    /// Lower-case host of that address.
    host: String,
    /// Distinct addresses blocked since the document was requested; the page
    /// and its preload scanner often ask for the same address twice.
    blocked: AtomicU64,
    /// Hashes of the addresses counted in `blocked`.
    seen: Mutex<HashSet<u64>>,
}

impl Tab {
    /// Counts a blocked request unless the same address was counted before;
    /// returns whether the count changed.
    fn count_once(&self, url: &str) -> bool {
        let mut hasher = DefaultHasher::new();
        url.hash(&mut hasher);
        let key = hasher.finish();
        let Ok(mut seen) = self.seen.lock() else {
            return false;
        };
        if seen.len() >= MAX_SEEN || !seen.insert(key) {
            return false;
        }
        self.blocked.fetch_add(1, Ordering::Relaxed);
        true
    }
}

/// Latency statistics of the engine check, in microseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LatencySummary {
    /// Number of checks measured.
    pub count: usize,
    /// Median check time.
    pub median_us: u64,
    /// 99th percentile check time.
    pub p99_us: u64,
    /// Slowest check.
    pub max_us: u64,
}

/// The ad and tracker blocker of one helper.
pub struct Blocker {
    /// The live engine, `None` until the first one is ready (requests pass).
    engine: RwLock<Option<Arc<Engine>>>,
    /// Sites where nothing is blocked.
    allow: RwLock<Arc<AllowList>>,
    /// The tabs by Chromium browser id.
    tabs: RwLock<HashMap<i32, Arc<Tab>>>,
    /// True when a count changed since the last [`Blocker::take_changed_counts`].
    dirty: AtomicBool,
    /// Latency samples in microseconds, when statistics are on.
    samples: Option<Mutex<Vec<u32>>>,
    /// Set once the first engine load attempt finished.
    loaded: (Mutex<bool>, Condvar),
}

impl std::fmt::Debug for Blocker {
    /// Writes the blocker without its engine.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Blocker")
            .field("has_engine", &self.has_engine())
            .finish_non_exhaustive()
    }
}

impl Blocker {
    /// Creates a blocker without an engine; `statistics` turns on latency sampling.
    #[must_use]
    pub fn new(statistics: bool) -> Self {
        Self {
            engine: RwLock::new(None),
            allow: RwLock::new(Arc::new(AllowList::default())),
            tabs: RwLock::new(HashMap::new()),
            dirty: AtomicBool::new(false),
            samples: statistics.then(|| Mutex::new(Vec::new())),
            loaded: (Mutex::new(false), Condvar::new()),
        }
    }

    /// Installs `engine`, replacing the previous one, and marks the first load done.
    pub fn set_engine(&self, engine: Engine) {
        if let Ok(mut slot) = self.engine.write() {
            *slot = Some(Arc::new(engine));
        }
        self.mark_loaded();
    }

    /// Marks the first load attempt as finished, whether it produced an engine or not.
    pub fn mark_loaded(&self) {
        if let Ok(mut done) = self.loaded.0.lock() {
            *done = true;
            self.loaded.1.notify_all();
        }
    }

    /// Waits until the first load attempt finished or `timeout` passes;
    /// returns whether it finished.
    #[must_use]
    pub fn wait_loaded(&self, timeout: Duration) -> bool {
        let Ok(done) = self.loaded.0.lock() else {
            return false;
        };
        self.loaded
            .1
            .wait_timeout_while(done, timeout, |done| !*done)
            .map(|(done, _)| *done)
            .unwrap_or(false)
    }

    /// Reports whether latency sampling (and with it the blocked-request log) is on.
    #[must_use]
    pub fn statistics_enabled(&self) -> bool {
        self.samples.is_some()
    }

    /// Reports whether an engine is installed.
    #[must_use]
    pub fn has_engine(&self) -> bool {
        self.engine.read().is_ok_and(|slot| slot.is_some())
    }

    /// Returns the live engine.
    fn engine(&self) -> Option<Arc<Engine>> {
        self.engine.read().ok().and_then(|slot| slot.clone())
    }

    /// Replaces the allowlist with `sites`.
    pub fn set_allowlist(&self, sites: &[String]) {
        if let Ok(mut slot) = self.allow.write() {
            *slot = Arc::new(AllowList::new(sites));
        }
    }

    /// Returns the allowlist.
    fn allowlist(&self) -> Arc<AllowList> {
        self.allow
            .read()
            .map_or_else(|_| Arc::new(AllowList::default()), |slot| slot.clone())
    }

    /// Records that tab `tab` requested the top-level document `url`: its
    /// counter starts again from zero.
    pub fn navigated(&self, tab: i32, url: &str) {
        let host = host_of(url).unwrap_or_default();
        let entry = Arc::new(Tab {
            url: Arc::from(url),
            host,
            blocked: AtomicU64::new(0),
            seen: Mutex::new(HashSet::new()),
        });
        if let Ok(mut tabs) = self.tabs.write() {
            tabs.insert(tab, entry);
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    /// Forgets a closed tab.
    pub fn forget(&self, tab: i32) {
        if let Ok(mut tabs) = self.tabs.write() {
            tabs.remove(&tab);
            self.dirty.store(true, Ordering::Relaxed);
        }
    }

    /// Returns the tab's entry.
    fn tab(&self, tab: i32) -> Option<Arc<Tab>> {
        self.tabs
            .read()
            .ok()
            .and_then(|tabs| tabs.get(&tab).cloned())
    }

    /// Reports whether tab `tab` shows a page the blocker works on: it has requested a top-level document that was not forgotten since.
    #[must_use]
    pub fn tracks(&self, tab: i32) -> bool {
        self.tab(tab).is_some()
    }

    /// Reports whether the page shown in `tab` is on an allowed site.
    #[must_use]
    pub fn is_allowed(&self, tab: i32) -> bool {
        let allow = self.allowlist();
        !allow.is_empty() && self.tab(tab).is_some_and(|tab| allow.matches(&tab.host))
    }

    /// Decides whether a request must be cancelled.
    ///
    /// `tab` is the Chromium browser id, `url` the request address and `kind`
    /// its resource type. The page address the rules see is the tab's
    /// top-level document. Top-level documents, other schemes than
    /// `http(s)`/`ws(s)`, unknown tabs, allowed sites and requests before the
    /// first engine is ready always pass. A blocked request is counted for the tab.
    #[must_use]
    pub fn should_block(&self, tab: i32, url: &str, kind: ResourceKind) -> bool {
        let Some(request_type) = kind.engine_type() else {
            return false;
        };
        if !(url.starts_with("http://")
            || url.starts_with("https://")
            || url.starts_with("ws://")
            || url.starts_with("wss://"))
        {
            return false;
        }
        let Some(engine) = self.engine() else {
            return false;
        };
        let Some(entry) = self.tab(tab) else {
            return false;
        };
        let allow = self.allowlist();
        if !allow.is_empty() && allow.matches(&entry.host) {
            return false;
        }
        let started = self.samples.as_ref().map(|_| Instant::now());
        let blocked = Request::new(url, &entry.url, request_type, "get")
            .is_ok_and(|request| engine.check_network_request(&request).should_block());
        if let (Some(samples), Some(started)) = (&self.samples, started)
            && let Ok(mut samples) = samples.lock()
            && samples.len() < MAX_SAMPLES
        {
            samples.push(u32::try_from(started.elapsed().as_micros()).unwrap_or(u32::MAX));
        }
        if blocked && entry.count_once(url) {
            self.dirty.store(true, Ordering::Relaxed);
        }
        blocked
    }

    /// Returns the script that hides ad containers in the frame at `frame_url`
    /// of tab `tab`, or `None` when the engine is not ready, the site is
    /// allowed or there is nothing to hide.
    #[must_use]
    pub fn cosmetic_script(&self, tab: i32, frame_url: &str) -> Option<String> {
        let engine = self.engine()?;
        if self.is_allowed(tab) {
            return None;
        }
        let resources = engine.url_cosmetic_resources(frame_url);
        let css = cosmetic::stylesheet(resources.hide_selectors.iter().map(String::as_str));
        cosmetic::adopt_script(&css)
    }

    /// Returns the generic hide selectors that apply to the given class names
    /// and ids found in the frame at `frame_url`; empty when there are none, the
    /// engine is not ready, the site is allowed or the page has `$generichide`.
    #[must_use]
    pub fn generic_selectors(
        &self,
        tab: i32,
        frame_url: &str,
        classes: &[String],
        ids: &[String],
    ) -> Vec<String> {
        let Some(engine) = self.engine() else {
            return Vec::new();
        };
        if self.is_allowed(tab) {
            return Vec::new();
        }
        let resources = engine.url_cosmetic_resources(frame_url);
        if resources.generichide {
            return Vec::new();
        }
        let exceptions: HashSet<String> = resources.exceptions;
        engine.hidden_class_id_selectors(classes, ids, &exceptions)
    }

    /// Returns the counters of every tab when any changed since the last call.
    #[must_use]
    pub fn take_changed_counts(&self) -> Option<Vec<TabBlocked>> {
        if !self.dirty.swap(false, Ordering::Relaxed) {
            return None;
        }
        let tabs = self.tabs.read().ok()?;
        let mut counts: Vec<TabBlocked> = tabs
            .iter()
            .map(|(id, tab)| TabBlocked {
                tab: *id,
                url: tab.url.to_string(),
                blocked: tab.blocked.load(Ordering::Relaxed),
            })
            .collect();
        counts.sort_by_key(|count| count.tab);
        Some(counts)
    }

    /// Returns the counter of one tab, for tests and tools.
    #[must_use]
    pub fn blocked_count(&self, tab: i32) -> u64 {
        self.tab(tab)
            .map_or(0, |tab| tab.blocked.load(Ordering::Relaxed))
    }

    /// Summarises the sampled check latencies; `None` without statistics or samples.
    #[must_use]
    pub fn latency_summary(&self) -> Option<LatencySummary> {
        let mut samples = self.samples.as_ref()?.lock().ok()?.clone();
        if samples.is_empty() {
            return None;
        }
        samples.sort_unstable();
        let pick = |fraction: f64| {
            let index = ((samples.len() as f64 - 1.0) * fraction).round() as usize;
            u64::from(samples[index.min(samples.len() - 1)])
        };
        Some(LatencySummary {
            count: samples.len(),
            median_us: pick(0.5),
            p99_us: pick(0.99),
            max_us: u64::from(samples[samples.len() - 1]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adblock::engine::compile;

    /// Builds a blocker with a small engine installed.
    fn blocker() -> Blocker {
        let blocker = Blocker::new(true);
        blocker.set_engine(compile([
            "||ads.test^$third-party\n@@||ads.test/ok.js\n||tracker.test^\nexample.com##.banner\n##div[data-ad]\n##.sponsor\n###promo\n".to_string(),
        ]));
        blocker
    }

    /// Third-party matches are blocked and counted; first-party, exceptions,
    /// documents and non-web schemes pass.
    #[test]
    fn blocks_counts_and_passes() {
        let blocker = blocker();
        blocker.navigated(1, "https://page.test/");
        assert!(blocker.should_block(1, "https://ads.test/a.js", ResourceKind::Script));
        assert!(blocker.should_block(1, "https://tracker.test/p.gif", ResourceKind::Image));
        assert!(!blocker.should_block(1, "https://ads.test/ok.js", ResourceKind::Script));
        assert!(!blocker.should_block(1, "https://page.test/a.js", ResourceKind::Script));
        assert!(!blocker.should_block(1, "https://ads.test/", ResourceKind::MainFrame));
        assert!(!blocker.should_block(1, "data:text/plain,x", ResourceKind::Image));
        assert!(!blocker.should_block(2, "https://ads.test/a.js", ResourceKind::Script));
        assert_eq!(blocker.blocked_count(1), 2);
        assert!(blocker.should_block(1, "https://ads.test/a.js", ResourceKind::Script));
        assert_eq!(blocker.blocked_count(1), 2);
        let counts = blocker.take_changed_counts().unwrap();
        assert_eq!(counts[0].blocked, 2);
        assert!(blocker.take_changed_counts().is_none());
        blocker.navigated(1, "https://page.test/next");
        assert_eq!(blocker.blocked_count(1), 0);
    }

    /// An allowed site is left alone, live, including subdomains.
    #[test]
    fn allowlist_applies_live() {
        let blocker = blocker();
        blocker.navigated(1, "https://www.page.test/");
        assert!(blocker.should_block(1, "https://tracker.test/p.gif", ResourceKind::Image));
        blocker.set_allowlist(&["page.test".to_string()]);
        assert!(blocker.is_allowed(1));
        assert!(!blocker.should_block(1, "https://tracker.test/p.gif", ResourceKind::Image));
        assert!(
            blocker
                .cosmetic_script(1, "https://www.page.test/")
                .is_none()
        );
        blocker.set_allowlist(&[]);
        assert!(blocker.should_block(1, "https://tracker.test/p.gif", ResourceKind::Image));
    }

    /// Without an engine everything passes.
    #[test]
    fn no_engine_passes_everything() {
        let blocker = Blocker::new(false);
        blocker.navigated(1, "https://page.test/");
        assert!(!blocker.should_block(1, "https://tracker.test/p.gif", ResourceKind::Image));
        assert!(blocker.cosmetic_script(1, "https://page.test/").is_none());
        assert!(!blocker.wait_loaded(Duration::from_millis(5)));
        blocker.mark_loaded();
        assert!(blocker.wait_loaded(Duration::from_millis(5)));
    }

    /// Cosmetic rules apply to the matching host and generic ones everywhere.
    #[test]
    fn cosmetic_script_has_specific_and_generic_rules() {
        let blocker = blocker();
        blocker.navigated(1, "https://example.com/");
        let script = blocker.cosmetic_script(1, "https://example.com/").unwrap();
        assert!(script.contains(".banner"));
        assert!(script.contains("div[data-ad]"));
        let other = blocker.cosmetic_script(1, "https://other.test/").unwrap();
        assert!(!other.contains(".banner"));
        assert!(other.contains("div[data-ad]"));
    }

    /// Generic class and id rules apply to the names a page uses, and only those.
    #[test]
    fn generic_selectors_follow_the_page_names() {
        let blocker = blocker();
        blocker.navigated(1, "https://page.test/");
        let names = |list: &[&str]| list.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        let selectors = blocker.generic_selectors(
            1,
            "https://page.test/",
            &names(&["sponsor", "other"]),
            &names(&["promo", "x"]),
        );
        assert!(selectors.contains(&".sponsor".to_string()), "{selectors:?}");
        assert!(selectors.contains(&"#promo".to_string()), "{selectors:?}");
        assert_eq!(selectors.len(), 2);
        assert!(
            blocker
                .generic_selectors(1, "https://page.test/", &names(&["zzz"]), &[])
                .is_empty()
        );
        blocker.set_allowlist(&["page.test".to_string()]);
        assert!(
            blocker
                .generic_selectors(1, "https://page.test/", &names(&["sponsor"]), &[])
                .is_empty()
        );
    }

    /// Latency statistics are collected when asked for.
    #[test]
    fn latency_statistics_are_summarised() {
        let blocker = blocker();
        blocker.navigated(1, "https://page.test/");
        for _ in 0..20 {
            let _ = blocker.should_block(1, "https://ads.test/a.js", ResourceKind::Script);
        }
        let summary = blocker.latency_summary().unwrap();
        assert_eq!(summary.count, 20);
        assert!(summary.median_us <= summary.p99_us && summary.p99_us <= summary.max_us);
    }
}
