//! A minimal fixed-size worker pool for background jobs (image decodes,
//! disk-cache writes) that should not block a frontend's render loop.

use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex,
        mpsc::{self, Sender},
    },
    thread,
};

type Job = Box<dyn FnOnce() + Send>;

/// A handle to a pool of worker threads. Clones share the same workers, which
/// exit once every handle has been dropped.
#[derive(Clone)]
pub struct ThreadPool {
    runner: Runner,
}

#[derive(Clone)]
enum Runner {
    Workers(Sender<Job>),
    /// Runs each job on the spawning thread before `spawn` returns, so that
    /// tests observe background work as finished without waiting for it.
    #[cfg(any(test, feature = "test-support"))]
    Inline,
}

impl ThreadPool {
    pub fn new(num_threads: usize) -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..num_threads {
            let rx = rx.clone();
            thread::spawn(move || {
                loop {
                    // Take the job while holding the lock, but release it
                    // before running the job — holding it across `job()`
                    // would serialize the workers, and a panicking job would
                    // poison the mutex and kill the whole pool.
                    let job = match rx.lock() {
                        Ok(receiver) => receiver.recv(),
                        Err(_) => break,
                    };
                    let Ok(job) = job else { break };
                    if catch_unwind(AssertUnwindSafe(job)).is_err() {
                        tracing::error!("a thread pool job panicked");
                    }
                }
            });
        }
        Self {
            runner: Runner::Workers(tx),
        }
    }

    /// A pool that runs each job on the spawning thread before
    /// [`spawn`](Self::spawn) returns, for tests that need background work
    /// to have finished deterministically. A panicking job panics the
    /// spawner.
    #[cfg(any(test, feature = "test-support"))]
    pub fn inline() -> Self {
        Self {
            runner: Runner::Inline,
        }
    }

    pub fn spawn(&self, f: impl FnOnce() + Send + 'static) {
        match &self.runner {
            Runner::Workers(tx) => {
                let _ = tx.send(Box::new(f));
            }
            #[cfg(any(test, feature = "test-support"))]
            Runner::Inline => f(),
        }
    }
}
