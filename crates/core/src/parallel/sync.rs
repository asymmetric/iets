//! The primitives the scheduler and the claim protocol are built on: std's,
//! or with the `interleave` feature Shuttle's, whose scheduler decides at
//! every operation which worker runs next (`super::interleave`).

#[cfg(not(feature = "interleave"))]
mod imp {
    pub use crate::sys::{futex_wait, futex_wake};
    pub use std::sync::Mutex;
    pub use std::sync::atomic::{
        AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, fence,
    };
    pub use std::{hint, thread};

    /// Where a thunk cell is read or written. `Cell` stays a plain atomic in
    /// both builds, so Shuttle needs to be told.
    #[inline(always)]
    pub fn point() {}

    /// Where a worker looks for work again. Shuttle's PCT scheduler would
    /// otherwise run that loop for ever and never the worker it waits for.
    #[inline(always)]
    pub fn idle() {}
}

#[cfg(feature = "interleave")]
mod imp {
    use std::sync::atomic::Ordering;

    use shuttle::sync::Condvar;
    pub use shuttle::sync::Mutex;
    pub use shuttle::sync::atomic::{
        AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, fence,
    };
    pub use shuttle::{hint, thread};

    shuttle::lazy_static! {
        static ref SLEEP: (Mutex<()>, Condvar) = (Mutex::new(()), Condvar::new());
        static ref POINT: AtomicBool = AtomicBool::new(false);
    }

    pub fn point() {
        POINT.load(Ordering::SeqCst);
    }

    pub fn idle() {
        hint::spin_loop();
    }

    /// As `sys::futex_wait`. A worker nobody wakes stays blocked, and Shuttle
    /// reports a deadlock.
    pub fn futex_wait(word: &AtomicU32, expected: u32) {
        let g = SLEEP.0.lock().unwrap();
        if word.load(Ordering::Acquire) == expected {
            drop(SLEEP.1.wait(g));
        }
    }

    pub fn futex_wake(_word: &AtomicU32, n: u32) {
        let _g = SLEEP.0.lock().unwrap();
        if n == 1 {
            SLEEP.1.notify_one();
        } else {
            SLEEP.1.notify_all();
        }
    }
}

pub use imp::{
    AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Mutex, fence, futex_wait,
    futex_wake, hint, idle, point, thread,
};
