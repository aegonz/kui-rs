//! Atomics, fences, `UnsafeCell`, `OnceLock` and thread primitives shared by
//! the lock-free ring and run-state protocol: `std`'s in normal builds, and
//! `loom`'s when `tests/loom_audio.rs` includes the protocol modules under
//! `cfg(all(test, loom))`.

#[cfg(not(all(test, loom)))]
#[allow(unused_imports)]
pub(crate) use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicU64, Ordering, fence},
};
#[cfg(not(all(test, loom)))]
pub(crate) use std::thread::Thread;

#[cfg(all(test, loom))]
#[allow(unused_imports)]
pub(crate) use loom::cell::UnsafeCell;
#[cfg(all(test, loom))]
#[allow(unused_imports)]
pub(crate) use loom::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicPtr, AtomicU8, AtomicU32, AtomicU64, Ordering, fence},
};
#[cfg(all(test, loom))]
#[allow(unused_imports)]
pub(crate) use loom::thread::Thread;

#[cfg(all(test, loom))]
pub(crate) use self::loom_once::OnceLock;
#[cfg(not(all(test, loom)))]
pub(crate) use self::plain::UnsafeCell;

/// Pads a cross-thread atomic to Apple Silicon's 128-byte cache line so
/// producers, the IO thread and the control thread never false-share lines.
#[repr(align(128))]
#[derive(Debug)]
pub(crate) struct CachePadded<T>(pub(crate) T);

impl<T> CachePadded<T> {
    #[inline]
    pub(crate) const fn new(value: T) -> Self {
        Self(value)
    }
}

/// Relaxed atomic maximum, implemented with a CAS loop so both `std` and
/// `loom` share one implementation.
#[inline]
pub(crate) fn atomic_fetch_max_u64(atom: &AtomicU64, value: u64) {
    let mut current = atom.load(Ordering::Relaxed);
    while value > current {
        match atom.compare_exchange_weak(current, value, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => current = actual,
        }
    }
}

#[cfg(not(all(test, loom)))]
mod plain {
    /// `std::cell::UnsafeCell` wrapped with `loom::cell::UnsafeCell`'s closure
    /// shape (`with` / `with_mut`).
    #[derive(Debug)]
    pub(crate) struct UnsafeCell<T>(std::cell::UnsafeCell<T>);

    impl<T> UnsafeCell<T> {
        #[inline]
        pub(crate) const fn new(value: T) -> Self {
            Self(std::cell::UnsafeCell::new(value))
        }

        #[inline]
        pub(crate) fn with<R>(&self, f: impl FnOnce(*const T) -> R) -> R {
            f(self.0.get())
        }

        #[inline]
        pub(crate) fn with_mut<R>(&self, f: impl FnOnce(*mut T) -> R) -> R {
            f(self.0.get())
        }
    }
}

#[cfg(all(test, loom))]
mod loom_once {
    use loom::sync::atomic::{AtomicBool, Ordering};

    /// Minimal single-initializer `OnceLock` backed by a loom `AtomicBool` so
    /// loom tracks release/acquire visibility of the control thread handle.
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

        pub(crate) fn set(&self, value: T) -> Result<(), T> {
            self.value.set(value)?;
            self.set.store(true, Ordering::Release);
            Ok(())
        }

        pub(crate) fn get(&self) -> Option<&T> {
            if self.set.load(Ordering::Acquire) {
                self.value.get()
            } else {
                None
            }
        }
    }
}
