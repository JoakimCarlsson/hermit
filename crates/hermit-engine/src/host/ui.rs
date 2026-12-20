//! Running closures on the CEF UI thread from other threads.
//!
//! The task struct comes from `wrap_task!`, whose macro cannot carry doc
//! comments on the generated struct, hence the module-level allow.

#![allow(missing_docs, clippy::missing_docs_in_private_items)]

use std::sync::{Arc, Mutex};

use cef::rc::Rc;
use cef::{ImplTask, Task, ThreadId, WrapTask, post_delayed_task, post_task, wrap_task};

/// A closure that runs once on the UI thread.
type Job = Box<dyn FnOnce() + Send + 'static>;

wrap_task! {
    struct UiTask {
        job: Arc<Mutex<Option<Job>>>,
    }

    impl Task {
        /// Runs the stored closure, once.
        fn execute(&self) {
            let job = match self.job.lock() {
                Ok(mut slot) => slot.take(),
                Err(_) => None,
            };
            if let Some(job) = job {
                job();
            }
        }
    }
}

/// Queues `job` to run on the CEF UI thread.
pub fn post(job: impl FnOnce() + Send + 'static) {
    let mut task = UiTask::new(Arc::new(Mutex::new(Some(Box::new(job) as Job))));
    post_task(ThreadId::UI, Some(&mut task));
}

/// Queues `job` to run on the CEF UI thread after `delay_ms` milliseconds.
pub fn post_later(delay_ms: i64, job: impl FnOnce() + Send + 'static) {
    let mut task = UiTask::new(Arc::new(Mutex::new(Some(Box::new(job) as Job))));
    post_delayed_task(ThreadId::UI, Some(&mut task), delay_ms);
}
