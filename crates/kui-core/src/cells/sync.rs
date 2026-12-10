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

#[cfg(not(all(test, loom)))]
pub(crate) use std::{
    hint::spin_loop,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    thread::yield_now,
};

#[cfg(all(test, loom))]
pub(crate) use loom::{
    cell::{ConstPtr, UnsafeCell},
    hint::spin_loop,
    sync::{
        Arc, Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
    thread::yield_now,
};

#[cfg(not(all(test, loom)))]
pub(crate) use self::plain::{ConstPtr, UnsafeCell};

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
