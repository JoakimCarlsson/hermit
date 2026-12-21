//! Fetching an address through Chromium's own network stack, as the embedder's lists and data files need.
//!
//! The request carries no cookies and skips the HTTP cache. The generated
//! struct comes from a `wrap_*!` macro, which cannot carry doc comments, hence
//! the module-level allow.

#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use std::cell::RefCell;
use std::rc::Rc as Shared;

use cef::rc::Rc;
use cef::{
    CefString, ImplRequest, ImplResponse, ImplUrlrequest, ImplUrlrequestClient, Urlrequest,
    UrlrequestClient, UrlrequestStatus, WrapUrlrequestClient, request_create, urlrequest_create,
    wrap_urlrequest_client,
};

/// The request flag that bypasses the HTTP cache (`UR_FLAG_SKIP_CACHE`).
const FLAG_SKIP_CACHE: i32 = 1;

/// What the callback of a fetch is given: the body, or why there is none.
type Done = Box<dyn FnOnce(Result<Vec<u8>, String>)>;

/// One fetch under way.
struct Job {
    /// The body so far.
    body: Vec<u8>,
    /// The most bytes of body kept.
    limit: usize,
    /// What to tell when it ends; taken once.
    done: Option<Done>,
    /// The request, kept alive until it ends.
    handle: Option<Urlrequest>,
}

wrap_urlrequest_client! {
    pub struct Fetching {
        job: Shared<RefCell<Job>>,
    }

    impl UrlrequestClient {
        /// Keeps a chunk of the body, up to the limit.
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
            let mut job = self.job.borrow_mut();
            if job.body.len() <= job.limit {
                job.body.extend_from_slice(chunk);
            }
        }

        /// Hands the body, or the failure, to the callback.
        fn on_request_complete(&self, request: Option<&mut Urlrequest>) {
            let outcome = request.map_or(Err("no request".to_string()), |request| {
                let status = request.request_status();
                let code = request.response().map_or(0, |response| response.status());
                if status == UrlrequestStatus::SUCCESS && code == 200 {
                    Ok(())
                } else {
                    Err(format!("status {status:?}, HTTP {code}"))
                }
            });
            let (done, body) = {
                let mut job = self.job.borrow_mut();
                job.handle.take();
                (job.done.take(), std::mem::take(&mut job.body))
            };
            if let Some(done) = done {
                done(outcome.map(|()| body));
            }
        }
    }
}

/// Fetches `url` with a GET and calls `done` with the body, which is cut to `limit` bytes, or with why it failed. Call on the UI thread; `done` runs on it too, once.
pub fn fetch(url: &str, limit: usize, done: impl FnOnce(Result<Vec<u8>, String>) + 'static) {
    let job = Shared::new(RefCell::new(Job {
        body: Vec::new(),
        limit,
        done: Some(Box::new(done)),
        handle: None,
    }));
    let fail = |job: &Shared<RefCell<Job>>, reason: &str| {
        let done = job.borrow_mut().done.take();
        if let Some(done) = done {
            done(Err(reason.to_string()));
        }
    };
    let Some(mut request) = request_create() else {
        return fail(&job, "no request could be made");
    };
    request.set_url(Some(&CefString::from(url)));
    request.set_method(Some(&CefString::from("GET")));
    request.set_flags(FLAG_SKIP_CACHE);
    let mut client = Fetching::new(job.clone());
    match urlrequest_create(Some(&mut request), Some(&mut client), None) {
        Some(handle) => job.borrow_mut().handle = Some(handle),
        None => fail(&job, "the request could not start"),
    }
}
