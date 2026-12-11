//! The atomics, locks, `Arc`, `UnsafeCell` and thread calls the cells and
//! the inbox are built on: std's in every build, loom's when the loom
//! models compile these modules (`cfg(all(test, loom))`), as kui-frame's
//! `src/sync.rs` does.
//!
//! The models (`tests/loom_cells.rs`) include the cell and inbox sources by
//! path, so loom explores the shipped code. The library's own build, the one
//! the models' crate links against, gets std's types even with
//! `--cfg loom`; its unit tests are `cfg(not(loom))`.
//!
//! loom's `UnsafeCell` hands out `ConstPtr` and `MutPtr` guards and reports
//! a write that overlaps a live read (or another write) without a
//! happens-before edge, so a recycled slot written while it is still read
//! fails a model. std's build gets the same shape over a plain
//! `std::cell::UnsafeCell`, with no checking and no cost.
//!
//! [`Lock`] is the row table's lock: `kui_sync::Lock`, an
//! `os_unfair_lock` on Apple targets, which a blocked thread lends its
//! priority whichever path took it (std's pthread mutex there does not
//! always), and std's `Mutex` elsewhere. Under the models it is a wrapper
//! over loom's `Mutex` with the same shape (`kui-sync` has no loom build).
//!
//! [`Lock`] is also the inbox's lock (F-798a: blocking producers park
//! instead of waiting on a condition variable, which `Lock` has none of)
//! and the latest map's (F-798c).
//!
//! The `Mutex` exported here is std's: on Apple targets a pthread mutex in
//! first-fit mode, which lends a holder no priority while its owner hint is
//! unwritten. A lock a UI end can block on behind a lower-priority thread
//! belongs in [`Lock`]. `Changes::ids`, the marks' lock and the outbox's
//! are still std's (the UI-lock audit, F-798, ranks them).

#[cfg(not(all(test, loom)))]
pub(crate) use std::{
    hint::spin_loop,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    thread::{Thread, current, park, yield_now},
};

#[cfg(all(test, loom))]
pub(crate) use loom::{
    cell::{ConstPtr, UnsafeCell},
    hint::spin_loop,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    thread::{Thread, current, park, yield_now},
};

#[cfg(not(all(test, loom)))]
pub(crate) use self::plain::{ConstPtr, UnsafeCell};

#[cfg(not(all(test, loom)))]
pub(crate) use kui_sync::{Lock, LockGuard};

#[cfg(all(test, loom))]
pub(crate) use self::modelled::{Lock, LockGuard};

/// `kui_sync::Lock`'s shape over loom's `Mutex`, for the models. A panic
/// under it does not poison it, as with `kui_sync`'s lock.
#[cfg(all(test, loom))]
mod modelled {
    use loom::sync::{Mutex, MutexGuard};
    use std::marker::PhantomData;
    use std::ops::{Deref, DerefMut};
    use std::sync::{PoisonError, TryLockError};

    pub(crate) struct Lock<T>(Mutex<T>);

    impl<T> Lock<T> {
        pub(crate) fn new(data: T) -> Self {
            Self(Mutex::new(data))
        }

        pub(crate) fn lock(&self) -> LockGuard<'_, T> {
            LockGuard(
                self.0.lock().unwrap_or_else(PoisonError::into_inner),
                PhantomData,
            )
        }

        pub(crate) fn try_lock(&self) -> Option<LockGuard<'_, T>> {
            match self.0.try_lock() {
                Ok(guard) => Some(LockGuard(guard, PhantomData)),
                Err(TryLockError::Poisoned(guard)) => {
                    Some(LockGuard(guard.into_inner(), PhantomData))
                }
                Err(TryLockError::WouldBlock) => None,
            }
        }
    }

    /// The lock, held. Not `Send`, as `kui_sync`'s guard.
    #[must_use = "the lock is let go as soon as the guard drops"]
    pub(crate) struct LockGuard<'a, T>(MutexGuard<'a, T>, PhantomData<*const ()>);

    impl<T> Deref for LockGuard<'_, T> {
        type Target = T;

        fn deref(&self) -> &T {
            &self.0
        }
    }

    impl<T> DerefMut for LockGuard<'_, T> {
        fn deref_mut(&mut self) -> &mut T {
            &mut self.0
        }
    }
}

#[cfg(not(all(test, loom)))]
mod plain {
    /// std's `UnsafeCell` with loom's shape: [`Self::get`] and
    /// [`Self::get_mut`] return pointers that stand for one access.
    #[derive(Debug)]
    pub(crate) struct UnsafeCell<T>(std::cell::UnsafeCell<T>);

    impl<T> UnsafeCell<T> {
        pub(crate) const fn new(value: T) -> Self {
            Self(std::cell::UnsafeCell::new(value))
        }

        pub(crate) const fn get(&self) -> ConstPtr<T> {
            ConstPtr(self.0.get())
        }

        pub(crate) const fn get_mut(&self) -> MutPtr<T> {
            MutPtr(self.0.get())
        }
    }

    /// A read of an [`UnsafeCell`].
    pub(crate) struct ConstPtr<T>(*const T);

    impl<T> ConstPtr<T> {
        /// # Safety
        ///
        /// As dereferencing a `*const T`: no write may overlap the read.
        pub(crate) const unsafe fn deref(&self) -> &T {
            // SAFETY: the caller's contract.
            unsafe { &*self.0 }
        }

        /// The read as a reference that outlives the pointer: only this
        /// build has it, since loom's guard must live as long as the read.
        ///
        /// # Safety
        ///
        /// As [`Self::deref`], for all of `'a`.
        pub(crate) const unsafe fn into_ref<'a>(self) -> &'a T {
            // SAFETY: the caller's contract.
            unsafe { &*self.0 }
        }
    }

    /// A write of an [`UnsafeCell`].
    pub(crate) struct MutPtr<T>(*mut T);

    impl<T> MutPtr<T> {
        /// # Safety
        ///
        /// As dereferencing a `*mut T`: no other access may overlap it.
        // loom's `MutPtr::deref` has this shape.
        #[allow(clippy::mut_from_ref)]
        pub(crate) const unsafe fn deref(&self) -> &mut T {
            // SAFETY: the caller's contract.
            unsafe { &mut *self.0 }
        }
    }
}
