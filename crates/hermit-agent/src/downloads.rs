//! Downloads: where files land and which ones finished.
//!
//! The browser is told (`Browser.setDownloadBehavior`) to save every download
//! under a directory, named by its guid. This module follows the browser's
//! download events and, when a download completes, moves the file to its
//! suggested name (made unique) so responses can name the final path.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::sync::Notify;

use crate::cdp::{Event, lock};

/// Longest time a response waits for a started download to finish.
const WAIT_LIMIT: Duration = Duration::from_secs(10);

/// One download the browser announced.
#[derive(Debug)]
struct Item {
    /// Directory the browser saves it in, under its guid.
    dir: PathBuf,
    /// File name the page suggested.
    name: String,
}

/// Mutable bookkeeping of the downloads.
#[derive(Debug)]
struct State {
    /// Directory new downloads are saved in.
    dir: PathBuf,
    /// Downloads in progress by guid.
    running: HashMap<String, Item>,
    /// Completed downloads in completion order.
    done: Vec<PathBuf>,
    /// How many of `done` were already reported in a response.
    reported: usize,
}

/// Download bookkeeping shared by a browser and its pages.
#[derive(Debug)]
pub struct Downloads {
    /// The state.
    state: Mutex<State>,
    /// Woken when a download completes or is cancelled.
    finished: Notify,
}

/// The directory downloads go to unless configured: `~/.cache/hermit/downloads`.
pub fn default_dir() -> PathBuf {
    let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("."));
    home.join(".cache/hermit/downloads")
}

/// Returns the absolute form of `path` with symlinks resolved, in a form the
/// browser accepts: on Windows without the `\\?\` prefix that
/// [`std::fs::canonicalize`] adds.
///
/// # Errors
/// Fails when `path` does not exist or cannot be resolved.
pub fn canonical(path: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path).map(without_verbatim_prefix)
}

/// Drops the verbatim `\\?\` prefix of a drive path on Windows.
#[cfg(windows)]
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|text| text.strip_prefix(r"\\?\")) {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path,
    }
}

/// Returns `path` unchanged; only Windows has verbatim prefixes.
#[cfg(not(windows))]
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

/// Reduces a suggested file name to a plain file name.
fn clean_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    if base.is_empty() || base == "." || base == ".." {
        "download".to_string()
    } else {
        base.to_string()
    }
}

/// A path in `dir` for `name` that does not exist yet: `name`, then
/// `stem (1).ext`, `stem (2).ext`, and so on.
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    (1..)
        .map(|n| dir.join(format!("{stem} ({n}){ext}")))
        .find(|p| !p.exists())
        .unwrap_or(first)
}

impl Downloads {
    /// Bookkeeping for downloads saved under `dir`.
    pub fn new(dir: PathBuf) -> Downloads {
        Downloads {
            state: Mutex::new(State {
                dir,
                running: HashMap::new(),
                done: Vec::new(),
                reported: 0,
            }),
            finished: Notify::new(),
        }
    }

    /// The directory new downloads are saved in.
    pub fn dir(&self) -> PathBuf {
        lock(&self.state).dir.clone()
    }

    /// Changes the directory new downloads are saved in.
    pub fn set_dir(&self, dir: PathBuf) {
        lock(&self.state).dir = dir;
    }

    /// Follows one browser event: a download starting, progressing, finishing
    /// or being cancelled. Other events are ignored.
    pub fn handle(&self, ev: &Event) {
        let guid = ev.params["guid"].as_str().unwrap_or_default().to_string();
        match ev.method.as_str() {
            "Browser.downloadWillBegin" => {
                let name = clean_name(ev.params["suggestedFilename"].as_str().unwrap_or(""));
                let mut state = lock(&self.state);
                let dir = state.dir.clone();
                state.running.insert(guid, Item { dir, name });
            }
            "Browser.downloadProgress" => {
                match ev.params["state"].as_str() {
                    Some("completed") => self.complete(&guid),
                    Some("canceled") => {
                        lock(&self.state).running.remove(&guid);
                    }
                    _ => {}
                }
                self.finished.notify_waiters();
            }
            _ => {}
        }
    }

    /// Moves a finished download to its suggested name and records it.
    fn complete(&self, guid: &str) {
        let mut state = lock(&self.state);
        let Some(item) = state.running.remove(guid) else {
            return;
        };
        let target = unique_path(&item.dir, &item.name);
        let from = item.dir.join(guid);
        let path = match std::fs::rename(&from, &target) {
            Ok(()) => target,
            Err(_) => from,
        };
        state.done.push(path);
    }

    /// Whether a download has started and not finished.
    pub fn in_progress(&self) -> bool {
        !lock(&self.state).running.is_empty()
    }

    /// Waits (at most ten seconds) until no download is running.
    pub async fn wait_idle(&self) {
        let deadline = Instant::now() + WAIT_LIMIT;
        loop {
            let finished = self.finished.notified();
            tokio::pin!(finished);
            finished.as_mut().enable();
            if !self.in_progress() {
                return;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if tokio::time::timeout(left, finished).await.is_err() {
                return;
            }
        }
    }

    /// Completed downloads not yet reported; marks them reported.
    pub fn take_new(&self) -> Vec<PathBuf> {
        let mut state = lock(&self.state);
        let new = state.done[state.reported..].to_vec();
        state.reported = state.done.len();
        new
    }

    /// Every completed download so far.
    pub fn all(&self) -> Vec<PathBuf> {
        lock(&self.state).done.clone()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// Builds a browser event.
    fn event(method: &str, params: serde_json::Value) -> Event {
        Event {
            method: method.into(),
            params,
            session_id: None,
        }
    }

    /// File names lose their directories and never end up empty.
    #[test]
    fn names_are_plain() {
        assert_eq!(clean_name("../../etc/passwd"), "passwd");
        assert_eq!(clean_name("a\\b.txt"), "b.txt");
        assert_eq!(clean_name(""), "download");
        assert_eq!(clean_name(".."), "download");
    }

    /// A finished download is renamed from its guid and reported once.
    #[test]
    fn completed_download_is_renamed_and_reported_once() {
        let dir = default_dir()
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join(format!("scratch/hermit/dl-unit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("g1"), "x").unwrap();
        std::fs::write(dir.join("g2"), "y").unwrap();
        let d = Downloads::new(dir.clone());
        for (guid, name) in [("g1", "a.txt"), ("g2", "a.txt")] {
            d.handle(&event(
                "Browser.downloadWillBegin",
                json!({"guid": guid, "suggestedFilename": name}),
            ));
            assert!(d.in_progress());
            d.handle(&event(
                "Browser.downloadProgress",
                json!({"guid": guid, "state": "completed"}),
            ));
        }
        assert!(!d.in_progress());
        let new = d.take_new();
        assert_eq!(new, vec![dir.join("a.txt"), dir.join("a (1).txt")]);
        assert!(d.take_new().is_empty());
        assert_eq!(d.all().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
