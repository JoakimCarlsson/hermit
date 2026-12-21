//! Background download of the filter lists through Chromium's own network
//! stack.
//!
//! Using Chromium's `URLRequest` instead of an HTTP client of our own means the
//! downloads use exactly the proxy settings of the helper process (the
//! `http_proxy` / `https_proxy` environment or `--proxy-server`), its
//! certificate store and its network log, and add no TLS dependency. The
//! requests are made without cookies and bypass the HTTP cache. The generated
//! struct comes from a `wrap_*!` macro, which cannot carry doc comments, hence
//! the module-level allow.

#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};

use cef::rc::Rc;
use cef::{
    CefString, ImplRequest, ImplResponse, ImplUrlrequest, ImplUrlrequestClient, Urlrequest,
    UrlrequestClient, UrlrequestStatus, WrapUrlrequestClient, request_create, urlrequest_create,
    wrap_urlrequest_client,
};
use hermit_engine::adblock::engine;
use hermit_engine::adblock::lists::{self, ListSpec};

use super::{adblock, ui};

/// Request flag: bypass the HTTP cache (`UR_FLAG_SKIP_CACHE`).
const FLAG_SKIP_CACHE: i32 = 1;

/// A download that sees no end is cancelled after this long.
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);

/// One round of refreshing the lists that are due.
struct Cycle {
    /// Lists still to download.
    queue: Mutex<VecDeque<ListSpec>>,
    /// True once at least one list file was replaced.
    changed: AtomicBool,
    /// True when a download failed.
    failed: AtomicBool,
    /// The cache directory.
    dir: PathBuf,
}

/// One list download in flight.
struct Job {
    /// The list being downloaded.
    spec: ListSpec,
    /// The body received so far.
    body: Mutex<Vec<u8>>,
    /// The round this download belongs to.
    cycle: Arc<Cycle>,
    /// The request, kept alive until it completes.
    handle: Mutex<Option<Urlrequest>>,
    /// True once the request completed.
    done: AtomicBool,
}

wrap_urlrequest_client! {
    pub struct ListDownload {
        job: Arc<Job>,
    }

    impl UrlrequestClient {
        /// Collects a chunk of the body, up to the size limit.
        fn on_download_data(
            &self,
            _request: Option<&mut Urlrequest>,
            data: *const u8,
            data_length: usize,
        ) {
            if data.is_null() || data_length == 0 {
                return;
            }
            let chunk = unsafe { std::slice::from_raw_parts(data, data_length) };
            if let Ok(mut body) = self.job.body.lock()
                && body.len() <= lists::MAX_LIST_BYTES
            {
                body.extend_from_slice(chunk);
            }
        }

        /// Stores the list when the download succeeded and is a list, then
        /// goes on with the next one.
        fn on_request_complete(&self, request: Option<&mut Urlrequest>) {
            let job = &self.job;
            job.done.store(true, Ordering::SeqCst);
            let outcome = request.map_or(Err("no request".to_string()), |request| {
                let status = request.request_status();
                let code = request.response().map_or(0, |response| response.status());
                if status == UrlrequestStatus::SUCCESS && code == 200 {
                    Ok(())
                } else {
                    Err(format!("status {status:?}, HTTP {code}"))
                }
            });
            let body = job
                .body
                .lock()
                .map(|mut body| std::mem::take(&mut *body))
                .unwrap_or_default();
            let stored = outcome
                .and_then(|()| lists::validate_download(&body))
                .and_then(|()| {
                    lists::write_atomic(&lists::list_path(&job.cycle.dir, &job.spec), &body)
                        .map_err(|error| error.to_string())
                });
            match stored {
                Ok(()) => job.cycle.changed.store(true, Ordering::SeqCst),
                Err(reason) => {
                    job.cycle.failed.store(true, Ordering::SeqCst);
                    eprintln!(
                        "hermit: adblock: keeping the old {} list: {reason}",
                        job.spec.id
                    );
                }
            }
            if let Ok(mut handle) = job.handle.lock() {
                handle.take();
            }
            let cycle = job.cycle.clone();
            ui::post(move || next(cycle));
        }
    }
}

/// Starts the periodic refresh of the default lists; call on the UI thread
/// once CEF is initialised.
pub fn start() {
    cycle();
}

/// Looks for lists that are missing or older than the refresh age and
/// downloads them one after the other, then schedules the next look.
fn cycle() {
    let dir = lists::cache_dir();
    let due = lists::stale_lists(&dir, SystemTime::now());
    if due.is_empty() {
        schedule(lists::RECHECK_EVERY);
        return;
    }
    next(Arc::new(Cycle {
        queue: Mutex::new(due.into()),
        changed: AtomicBool::new(false),
        failed: AtomicBool::new(false),
        dir,
    }));
}

/// Schedules the next [`cycle`] after `delay`.
fn schedule(delay: Duration) {
    ui::post_later(i64::try_from(delay.as_millis()).unwrap_or(i64::MAX), cycle);
}

/// Starts the next download of `cycle`, or finishes the round when none is left.
fn next(cycle: Arc<Cycle>) {
    let spec = cycle
        .queue
        .lock()
        .ok()
        .and_then(|mut queue| queue.pop_front());
    match spec {
        Some(spec) => download(cycle, spec),
        None => finish(&cycle),
    }
}

/// Starts the download of one list; on failure to even start, goes on.
fn download(cycle: Arc<Cycle>, spec: ListSpec) {
    let job = Arc::new(Job {
        spec,
        body: Mutex::new(Vec::new()),
        cycle: cycle.clone(),
        handle: Mutex::new(None),
        done: AtomicBool::new(false),
    });
    let request = request_create();
    let Some(mut request) = request else {
        cycle.failed.store(true, Ordering::SeqCst);
        return next(cycle);
    };
    request.set_url(Some(&CefString::from(spec.url)));
    request.set_method(Some(&CefString::from("GET")));
    request.set_flags(FLAG_SKIP_CACHE);
    let mut client = ListDownload::new(job.clone());
    match urlrequest_create(Some(&mut request), Some(&mut client), None) {
        Some(handle) => {
            if let Ok(mut slot) = job.handle.lock() {
                *slot = Some(handle);
            }
            let watched = job;
            ui::post_later(
                i64::try_from(DOWNLOAD_TIMEOUT.as_millis()).unwrap_or(i64::MAX),
                move || {
                    if !watched.done.load(Ordering::SeqCst)
                        && let Ok(slot) = watched.handle.lock()
                        && let Some(handle) = slot.as_ref()
                    {
                        handle.cancel();
                    }
                },
            );
        }
        None => {
            cycle.failed.store(true, Ordering::SeqCst);
            next(cycle);
        }
    }
}

/// Ends a round: rebuilds and installs the engine when a list changed, and
/// schedules the next round sooner after a failure.
fn finish(cycle: &Cycle) {
    if cycle.changed.load(Ordering::SeqCst) {
        let dir = cycle.dir.clone();
        thread::spawn(move || {
            if let (Some(blocker), Some(engine)) = (adblock::get(), engine::rebuild_compiled(&dir))
            {
                blocker.set_engine(engine);
            }
        });
    }
    schedule(if cycle.failed.load(Ordering::SeqCst) {
        lists::RETRY_AFTER
    } else {
        lists::RECHECK_EVERY
    });
}
