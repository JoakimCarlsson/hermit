//! Downloads of a page: what the embedder is told when one starts and as it goes, and the commands that act on one.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use cef::{DownloadItemCallback, ImplDownloadItemCallback};

use super::listener::PageId;
use super::pages::with_host;

thread_local! {
    /// The callbacks that stop or pause the downloads under way, by the engine's number for each.
    static RUNNING: RefCell<HashMap<u32, DownloadItemCallback>> = RefCell::new(HashMap::new());
}

/// A download the page started, before anything is saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadStart {
    /// The engine's number for the download.
    pub id: u32,
    /// Where it comes from.
    pub url: String,
    /// The name the server or the page proposes.
    pub suggested_name: String,
    /// The type of its content.
    pub mime_type: String,
    /// How many bytes there are in all, or 0 when not known.
    pub total: u64,
}

/// What the embedder decides about a download that starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadDecision {
    /// Saves the file at this path, which the embedder chose.
    Save(PathBuf),
    /// Refuses the download.
    Cancel,
}

/// How a download stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadState {
    /// Bytes are arriving.
    Running,
    /// The file is saved.
    Complete,
    /// It was cancelled.
    Cancelled,
    /// It stopped because something went wrong.
    Interrupted,
}

/// How far a download got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadStatus {
    /// The engine's number for the download.
    pub id: u32,
    /// How it stands.
    pub state: DownloadState,
    /// How many bytes have arrived.
    pub received: u64,
    /// How many bytes there are in all, or 0 when not known.
    pub total: u64,
    /// Where the file is saved; empty before the engine knows.
    pub path: PathBuf,
}

/// Keeps the callback that controls download `id` while it runs, and lets go of it once it ended.
pub(super) fn track(id: u32, callback: DownloadItemCallback, running: bool) {
    RUNNING.with(|held| {
        let mut held = held.borrow_mut();
        if running {
            held.insert(id, callback);
        } else {
            held.remove(&id);
        }
    });
}

/// Stops the download `id`; the engine reports it cancelled. Does nothing when it is not running.
pub fn cancel_download(id: u32) {
    let callback = RUNNING.with(|held| held.borrow().get(&id).cloned());
    if let Some(callback) = callback {
        callback.cancel();
    }
}

/// Starts downloading `url` in the browser of `page`, as the browser's own "save link as" does.
pub fn start_download(page: PageId, url: &str) {
    with_host(page, |host| {
        cef::ImplBrowserHost::start_download(host, Some(&cef::CefString::from(url)));
    });
}
