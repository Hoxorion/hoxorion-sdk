// SPDX-License-Identifier: Apache-2.0
// Copyright © 2026 NullSablex and the Hoxorion contributors

//! Timers on the script thread: once after a delay, or again and again, and cancellable.
//!
//! ```ignore
//! let autosave = timer::every(Duration::from_secs(60), || save_everything());
//! // …
//! autosave.cancel();
//! ```
//!
//! A timer runs at the first tick after it is due, never before, so it may run late by up to
//! a tick. Callable from any thread; the function always runs on the script thread, where
//! scripts are reachable ([`scripts::with`]).
//!
//! Dropping the [`Timer`] does not cancel it: a timer started and forgotten keeps running,
//! as a thread does. Only [`Timer::cancel`] stops it. A timer still waiting when the server
//! stops runs once then, as every task does, so what it holds is freed; it does not run
//! again after that.

use crate::safe::scripts;
use core::time::Duration;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// A timer started by [`after`] or [`every`]. Cloning it gives another handle to the same
/// timer.
#[derive(Debug, Clone)]
pub struct Timer {
    cancelled: Arc<AtomicBool>,
}

impl Timer {
    /// Stops the timer: it does not run again, nor at all if it has not run yet. Callable
    /// from any thread, and more than once.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Whether it was cancelled, or stopped because the server took no more tasks.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

/// Runs `f` once, `delay` from now. `None` if the server takes no tasks (not loaded yet,
/// or shutting down).
pub fn after(delay: Duration, f: impl FnOnce() + Send + 'static) -> Option<Timer> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&cancelled);
    scripts::post_after(delay, move || {
        if !flag.swap(true, Ordering::AcqRel) {
            f();
        }
    })
    .then_some(Timer { cancelled })
}

/// Runs `f` every `interval`, the first time `interval` from now, until cancelled. The next
/// run is counted from the end of the one before, so a slow `f` never piles runs up. An
/// interval under a millisecond is held to one. `None` if the server takes no tasks.
pub fn every(interval: Duration, f: impl FnMut() + Send + 'static) -> Option<Timer> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let interval = interval.max(Duration::from_millis(1));
    schedule(interval, Arc::clone(&cancelled), Box::new(f)).then_some(Timer { cancelled })
}

fn schedule(
    interval: Duration,
    cancelled: Arc<AtomicBool>,
    mut f: Box<dyn FnMut() + Send>,
) -> bool {
    let flag = Arc::clone(&cancelled);
    let posted = scripts::post_after(interval, move || {
        if flag.load(Ordering::Acquire) {
            return;
        }
        f();
        if !flag.load(Ordering::Acquire) && !schedule(interval, Arc::clone(&flag), f) {
            // The server takes no more tasks: the timer is over.
            flag.store(true, Ordering::Release);
        }
    });
    if !posted {
        cancelled.store(true, Ordering::Release);
    }
    posted
}
