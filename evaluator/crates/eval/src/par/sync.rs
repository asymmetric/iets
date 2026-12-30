//! The threads, atomics and locks of the code that several threads run. With the feature `interleave` they are those of
//! Shuttle, which runs all threads on one thread of the system and chooses who goes on at each of these operations.

#[cfg(feature = "interleave")]
pub(crate) use shuttle::sync::{Mutex, atomic};
#[cfg(feature = "interleave")]
pub(crate) use shuttle::thread;
#[cfg(not(feature = "interleave"))]
pub(crate) use std::sync::{Mutex, atomic};
#[cfg(not(feature = "interleave"))]
pub(crate) use std::thread;

/// Before a read or a write of a word that is no atomic of Shuttle: another thread can run here.
#[inline(always)]
pub(crate) fn point() {
    #[cfg(feature = "interleave")]
    if super::is_on() && watch::step() {
        shuttle::thread::sleep(std::time::Duration::ZERO);
    }
}

/// During a collection, the threads of the collector read each word of the old part. Only one such read in 256 is a place
/// where another thread can run, or a schedule would have millions of steps.
pub(crate) fn collecting(is_on: bool) {
    #[cfg(feature = "interleave")]
    watch::COLLECTING.store(is_on, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "interleave"))]
    let _ = is_on;
}

/// In a loop that waits for another thread.
#[inline(always)]
pub(crate) fn spin() {
    #[cfg(feature = "interleave")]
    {
        watch::step();
        shuttle::thread::yield_now();
    }
    #[cfg(not(feature = "interleave"))]
    std::hint::spin_loop();
}

/// A static that several threads write. Shuttle keeps what it knows of an atomic from one schedule to the next, so a static is
/// an atomic of the library, and each of its operations is a place for another thread.
pub(crate) struct Shared(std::sync::atomic::AtomicUsize);

impl Shared {
    pub(crate) const fn new(value: usize) -> Shared {
        Shared(std::sync::atomic::AtomicUsize::new(value))
    }

    pub(crate) fn load(&self, order: atomic::Ordering) -> usize {
        point();
        self.0.load(order)
    }

    pub(crate) fn store(&self, value: usize, order: atomic::Ordering) {
        point();
        self.0.store(value, order)
    }

    pub(crate) fn swap(&self, value: usize, order: atomic::Ordering) -> usize {
        point();
        self.0.swap(value, order)
    }

    pub(crate) fn fetch_max(&self, value: usize, order: atomic::Ordering) -> usize {
        point();
        self.0.fetch_max(value, order)
    }

    pub(crate) fn compare_exchange(
        &self,
        old: usize,
        new: usize,
        success: atomic::Ordering,
        failure: atomic::Ordering,
    ) -> Result<usize, usize> {
        point();
        self.0.compare_exchange(old, new, success, failure)
    }
}

/// For a schedule that does not end: after `NIXEVAL_INTERLEAVE_SHOW` steps, where the next ones are.
#[cfg(feature = "interleave")]
pub(crate) mod watch {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    static STEPS: AtomicU64 = AtomicU64::new(0);
    pub(super) static COLLECTING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    pub(crate) fn start() {
        STEPS.store(0, Ordering::Relaxed);
    }

    /// False if this is no place for another thread.
    pub(crate) fn step() -> bool {
        static SHOWN: OnceLock<u64> = OnceLock::new();
        let shown = *SHOWN.get_or_init(|| {
            std::env::var("NIXEVAL_INTERLEAVE_SHOW").ok().and_then(|text| text.parse().ok()).unwrap_or(u64::MAX)
        });
        let step = STEPS.fetch_add(1, Ordering::Relaxed);
        if step >= shown && step < shown + 60 {
            let trace = std::backtrace::Backtrace::force_capture().to_string();
            let lines: Vec<&str> = trace.lines().filter(|line| line.contains("nixeval::") && !line.contains("sync::")).take(9).collect();
            eprintln!("step {step} of {:?}:\n{}", shuttle::thread::current().id(), lines.join("\n"));
        }
        !COLLECTING.load(Ordering::Relaxed) || step.is_multiple_of(256)
    }
}
