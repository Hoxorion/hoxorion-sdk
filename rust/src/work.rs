// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! Threads of the plugin's own, for work too slow for the script thread.
//!
//! A native that waits on a database, a request or the disk holds every script and every
//! player while it waits. A [`Pool`] runs that work elsewhere, and hands the result back to
//! the script thread:
//!
//! ```ignore
//! static POOL: LazyLock<Pool> = LazyLock::new(|| Pool::new("mysql", 4, 256).unwrap());
//!
//! #[native("Query_Run")]
//! fn query(amx: &Amx, sql: AmxStr) -> bool {
//!     let Some(reply) = amx.reply("OnQueryDone") else { return false };
//!     POOL.run(move || {
//!         let rows = run_query(sql.as_str());
//!         reply.send(vec![rows.into()]);
//!     })
//!     .is_ok()
//! }
//! ```
//!
//! The pool is bounded: each thread holds at most `capacity` jobs waiting, and a job past
//! that is refused ([`Refused::Full`]) instead of piling up memory a script could exhaust.
//! Jobs given the same key ([`Pool::run_keyed`]) run on the same thread, one after another,
//! in the order given: the queries of one player, the writes to one file. Dropping the pool
//! runs the jobs already queued, then ends its threads.

use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;

type Job = Box<dyn FnOnce() + Send>;

/// Why a job was not taken. It is handed back unrun either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Every thread it could go to already holds `capacity` jobs.
    Full,
    /// The pool's threads are gone.
    Stopped,
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Refused::Full => "the pool's queue is full",
            Refused::Stopped => "the pool has stopped",
        })
    }
}

impl std::error::Error for Refused {}

struct Lane {
    sender: Option<SyncSender<Job>>,
    thread: Option<JoinHandle<()>>,
}

/// A fixed set of threads with a bounded queue each. See the [module](self).
pub struct Pool {
    lanes: Vec<Lane>,
    next: AtomicUsize,
}

impl Pool {
    /// `threads` threads named `<name>-<n>`, each holding at most `capacity` jobs waiting.
    /// Both are at least 1.
    ///
    /// # Errors
    /// A thread could not be started; the ones started before it end.
    pub fn new(name: &str, threads: usize, capacity: usize) -> std::io::Result<Pool> {
        let mut lanes = Vec::with_capacity(threads.max(1));
        for n in 0..threads.max(1) {
            let (sender, receiver) = sync_channel::<Job>(capacity.max(1));
            let thread = std::thread::Builder::new()
                .name(format!("{name}-{n}"))
                .spawn(move || work(&receiver))?;
            lanes.push(Lane {
                sender: Some(sender),
                thread: Some(thread),
            });
        }
        Ok(Pool {
            lanes,
            next: AtomicUsize::new(0),
        })
    }

    /// How many threads it has.
    pub fn threads(&self) -> usize {
        self.lanes.len()
    }

    /// Runs `job` on the first thread with room, starting from the one after the last used.
    ///
    /// # Errors
    /// [`Refused::Full`] when every thread holds `capacity` jobs, [`Refused::Stopped`] when
    /// the threads are gone. The job is not run.
    pub fn run(&self, job: impl FnOnce() + Send + 'static) -> Result<(), Refused> {
        let start = self.next.fetch_add(1, Ordering::Relaxed);
        let mut job: Job = Box::new(job);
        let mut full = false;
        for i in 0..self.lanes.len() {
            match self.give(start.wrapping_add(i) % self.lanes.len(), job) {
                Ok(()) => return Ok(()),
                Err((back, why)) => {
                    full |= why == Refused::Full;
                    job = back;
                }
            }
        }
        Err(if full {
            Refused::Full
        } else {
            Refused::Stopped
        })
    }

    /// Runs `job` on the thread `key` maps to: jobs with the same key run one after
    /// another, in the order given.
    ///
    /// # Errors
    /// [`Refused::Full`] when that thread holds `capacity` jobs (the job does not move to
    /// another, which would break the order), [`Refused::Stopped`] when it is gone.
    pub fn run_keyed(
        &self,
        key: impl Hash,
        job: impl FnOnce() + Send + 'static,
    ) -> Result<(), Refused> {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut hasher);
        let lane = usize::try_from(hasher.finish() % self.lanes.len() as u64).unwrap_or(0);
        self.give(lane, Box::new(job)).map_err(|(_, why)| why)
    }

    /// Runs `job` here, then `done` with its result on the script thread at the next tick.
    ///
    /// # Errors
    /// As [`run`](Self::run).
    pub fn run_then<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(T) + Send + 'static,
    ) -> Result<(), Refused> {
        self.run(move || {
            let value = job();
            crate::safe::scripts::post(move || done(value));
        })
    }

    /// [`run_keyed`](Self::run_keyed), then `done` with the result on the script thread.
    ///
    /// # Errors
    /// As [`run_keyed`](Self::run_keyed).
    pub fn run_keyed_then<T: Send + 'static>(
        &self,
        key: impl Hash,
        job: impl FnOnce() -> T + Send + 'static,
        done: impl FnOnce(T) + Send + 'static,
    ) -> Result<(), Refused> {
        self.run_keyed(key, move || {
            let value = job();
            crate::safe::scripts::post(move || done(value));
        })
    }

    fn give(&self, lane: usize, job: Job) -> Result<(), (Job, Refused)> {
        let Some(sender) = self.lanes[lane].sender.as_ref() else {
            return Err((job, Refused::Stopped));
        };
        sender.try_send(job).map_err(|e| match e {
            TrySendError::Full(job) => (job, Refused::Full),
            TrySendError::Disconnected(job) => (job, Refused::Stopped),
        })
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        // Closing every queue first lets all the threads finish their jobs at once.
        for lane in &mut self.lanes {
            lane.sender = None;
        }
        for lane in &mut self.lanes {
            if let Some(thread) = lane.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

fn work(receiver: &Receiver<Job>) {
    while let Ok(job) = receiver.recv() {
        // A panicking job is logged and the thread goes on with the next.
        let _ = crate::safe::catch_logged("a job of a work::Pool", job);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier, Mutex};

    #[test]
    fn every_job_runs_once_and_drop_waits_for_them() {
        let count = Arc::new(AtomicUsize::new(0));
        {
            let pool = Pool::new("t", 3, 64).unwrap();
            for _ in 0..100 {
                let c = Arc::clone(&count);
                while pool
                    .run({
                        let c = Arc::clone(&c);
                        move || {
                            c.fetch_add(1, Ordering::Relaxed);
                        }
                    })
                    .is_err()
                {
                    std::thread::yield_now();
                }
            }
        }
        assert_eq!(count.load(Ordering::Relaxed), 100);
    }

    #[test]
    fn a_full_pool_refuses_and_hands_nothing_to_a_full_thread() {
        let pool = Pool::new("t", 1, 1).unwrap();
        let gate = Arc::new(Barrier::new(2));
        let g = Arc::clone(&gate);
        pool.run(move || {
            g.wait();
        })
        .unwrap();
        // The thread may not have taken the first job yet: then the queue holds it, and
        // the next is refused at once; otherwise one more fits.
        let mut refused = false;
        for _ in 0..3 {
            if pool.run(|| {}) == Err(Refused::Full) {
                refused = true;
                break;
            }
        }
        assert!(refused);
        gate.wait();
    }

    #[test]
    fn jobs_with_the_same_key_keep_their_order() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        {
            let pool = Pool::new("t", 4, 256).unwrap();
            for i in 0..200 {
                let s = Arc::clone(&seen);
                pool.run_keyed("player-7", move || s.lock().unwrap().push(i))
                    .unwrap();
            }
        }
        assert_eq!(*seen.lock().unwrap(), (0..200).collect::<Vec<_>>());
    }

    #[test]
    fn a_panicking_job_leaves_the_thread_working() {
        let count = Arc::new(AtomicUsize::new(0));
        {
            let pool = Pool::new("t", 1, 8).unwrap();
            pool.run(|| panic!("boom")).unwrap();
            let c = Arc::clone(&count);
            pool.run(move || {
                c.fetch_add(1, Ordering::Relaxed);
            })
            .unwrap();
        }
        assert_eq!(count.load(Ordering::Relaxed), 1);
    }
}
