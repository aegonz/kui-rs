//! The atomics, fence and parker the lock-free hand-offs
//! ([`crate::handoff`]) are built on: std's in every build, loom's when the
//! loom models compile this module (`cfg(all(test, loom))`), as tokio's
//! `src/loom` does.
//!
//! The models (`tests/loom_handoffs.rs`) include this file and
//! `handoff.rs` by path, so loom explores the shipped source. loom is a
//! dev-dependency under `cfg(loom)`, which only test targets see. The
//! library's non-test build, the one the models' crate links against, gets
//! std's types even with `--cfg loom`. The library's own unit-test target
//! under `--cfg loom` gets loom's, because `all(test, loom)` holds there
//! too: a unit test of the hand-offs must therefore be `cfg(not(loom))` or
//! run inside `loom::model`. Every name has the same shape in both builds,
//! so the hand-offs compile to std's atomics with the orderings they spell,
//! and nothing else.

#[cfg(not(all(test, loom)))]
pub(crate) use std::{
    hint::spin_loop,
    sync::{
        OnceLock,
        atomic::{AtomicU32, AtomicU64, Ordering, fence},
    },
    thread::{Thread, current, park},
};

#[cfg(all(test, loom))]
pub(crate) use loom::{
    hint::spin_loop,
    sync::atomic::{AtomicU32, AtomicU64, Ordering, fence},
    thread::{Thread, current, park},
};

#[cfg(all(test, loom))]
pub(crate) use self::loom_once::OnceLock;

/// `N` atomic words, all zero.
#[cfg(not(all(test, loom)))]
pub(crate) const fn zeroed_words<const N: usize>() -> [AtomicU64; N] {
    [const { AtomicU64::new(0) }; N]
}

/// `N` atomic words, all zero. loom's atomics have no `const` constructor.
#[cfg(all(test, loom))]
pub(crate) fn zeroed_words<const N: usize>() -> [AtomicU64; N] {
    std::array::from_fn(|_| AtomicU64::new(0))
}

#[cfg(all(test, loom))]
mod loom_once {
    use loom::sync::atomic::{AtomicBool, Ordering};

    /// std's `OnceLock` as loom sees it, for one initializing thread.
    ///
    /// loom has no `OnceLock`. std's publishes its value with a `Release`
    /// store of its state once the value is written, and `get` reads that
    /// state with `Acquire`. Here `set` is that state, a loom atomic, so
    /// loom explores a `get` that has not yet seen the registration. The
    /// value lives in a std `OnceLock`, which loom does not see: loom runs
    /// one thread at a time, so it is plain storage, and it adds no
    /// synchronization that would hide a missing fence.
    pub(crate) struct OnceLock<T> {
        value: std::sync::OnceLock<T>,
        set: AtomicBool,
    }

    impl<T> OnceLock<T> {
        pub(crate) fn new() -> Self {
            Self {
                value: std::sync::OnceLock::new(),
                set: AtomicBool::new(false),
            }
        }

        pub(crate) fn get(&self) -> Option<&T> {
            if self.set.load(Ordering::Acquire) {
                self.value.get()
            } else {
                None
            }
        }

        pub(crate) fn get_or_init(&self, init: impl FnOnce() -> T) -> &T {
            if self.set.load(Ordering::Acquire) {
                return self.value.get().expect("set after the value");
            }
            let value = self.value.get_or_init(init);
            self.set.store(true, Ordering::Release);
            value
        }
    }

    impl<T: std::fmt::Debug> std::fmt::Debug for OnceLock<T> {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_tuple("OnceLock").field(&self.value.get()).finish()
        }
    }
}
