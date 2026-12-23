//! Work done off the drawing thread: reading a font, saving a file, waiting for a helper.
//!
//! ```ignore
//! // Start it. The closure runs on a thread of its own:
//! self.scan = Some(Job::start("font-scan", move |worker| {
//!     for (n, path) in paths.iter().enumerate() {
//!         if worker.cancelled() { break; }
//!         worker.progress(n, paths.len());
//!         ...
//!     }
//!     fonts
//! })?);
//! // After each event, look again soon while it runs, and not at all once it is done:
//! ui.poll_every(self.scan.as_ref().filter(|job| job.running()).map(|_| LOOK));
//! // On `UiEvent::Poll`, take the result, which is given once:
//! if let Some(result) = job.poll() { ... }
//! ```
//!
//! A cancelled job does not give its result, even if the work was already done. Dropping a job
//! cancels it.
//! The closure keeps running until it next asks `Worker::cancelled`, so one that cannot be
//! interrupted, such as a read of a lost share, ends on its own and its result is dropped.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{Builder, JoinHandle};
use std::time::Duration;

/// How often a window looks at a job that is running.
pub const LOOK: Duration = Duration::from_millis(50);

#[derive(Default)]
struct Shared {
    cancelled: AtomicBool,
    progress: Mutex<Option<(usize, usize)>>,
}

/// The closure's side of a job.
pub struct Worker(Arc<Shared>);

impl Worker {
    /// Whether nobody wants the result any more.
    pub fn cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Relaxed)
    }
    /// `done` of `total` parts are finished.
    pub fn progress(&self, done: usize, total: usize) {
        *self.0.progress.lock().unwrap_or_else(PoisonError::into_inner) = Some((done, total));
    }
}

/// A closure running on a thread, and its result.
pub struct Job<T> {
    shared: Arc<Shared>,
    /// Gone once the result was taken or the job cancelled.
    thread: Option<JoinHandle<T>>,
}

impl<T: Send + 'static> Job<T> {
    /// Run `work` on a new thread called `name`. The error is the system's, for no thread.
    pub fn start(name: &str, work: impl FnOnce(&Worker) -> T + Send + 'static) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let worker = Worker(shared.clone());
        let thread = Builder::new().name(name.into()).spawn(move || work(&worker))?;
        Ok(Self { shared, thread: Some(thread) })
    }
}

impl<T> Job<T> {
    /// Whether a result is still to come.
    pub fn running(&self) -> bool {
        self.thread.is_some()
    }
    /// The parts done, of how many, once the closure has said.
    pub fn progress(&self) -> Option<(usize, usize)> {
        *self.shared.progress.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// The result, once, when the closure has returned. An error means that it panicked.
    pub fn poll(&mut self) -> Option<std::thread::Result<T>> {
        self.thread.take_if(|thread| thread.is_finished()).map(JoinHandle::join)
    }
    /// Give the result up. `poll` does not give it from here on.
    pub fn cancel(&mut self) {
        self.shared.cancelled.store(true, Ordering::Relaxed);
        self.thread = None;
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}
