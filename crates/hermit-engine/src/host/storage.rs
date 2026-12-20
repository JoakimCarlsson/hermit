//! Keeps the profile's cookies on disk while the helper runs.
//!
//! Chromium writes cookie changes to the profile in batches, up to 30 seconds
//! apart, so a login made shortly before the process dies (a crash, a kill by
//! the out-of-memory killer) would be lost with it. Flushing the cookie store
//! every few seconds shrinks that window to the flush interval.

use std::sync::atomic::Ordering;
use std::time::Duration;

use cef::{ImplCookieManager, cookie_manager_get_global_manager};

use super::{state, ui};

/// Time between two flushes of the cookie store.
pub const FLUSH_INTERVAL: Duration = Duration::from_secs(3);

/// Asks the global cookie manager to write pending changes to disk.
fn flush_now() {
    if let Some(manager) = cookie_manager_get_global_manager(None) {
        manager.flush_store(None);
    }
}

/// Flushes the cookie store now and again every [`FLUSH_INTERVAL`] until the
/// helper shuts down. Must run on the CEF UI thread.
pub fn keep_cookies_flushed() {
    if state::shared().stopping.load(Ordering::SeqCst) {
        return;
    }
    flush_now();
    ui::post_later(
        i64::try_from(FLUSH_INTERVAL.as_millis()).unwrap_or(3000),
        keep_cookies_flushed,
    );
}
