//! The Apple targets' [`Lock`]: an `os_unfair_lock` beside the data.

use std::cell::UnsafeCell;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
#[cfg(test)]
use std::sync::atomic::{AtomicU32, Ordering};

// SAFETY: libSystem's lock calls (macOS 10.12, iOS 10 and later), which
// every process on these targets links; `os_unfair_lock_t` is a pointer to
// one `uint32_t`.
unsafe extern "C" {
    fn os_unfair_lock_lock(lock: *mut u32);
    fn os_unfair_lock_trylock(lock: *mut u32) -> bool;
    fn os_unfair_lock_unlock(lock: *mut u32);
}

/// Data behind a lock whose holder a blocked thread lends its priority.
///
/// An `os_unfair_lock` here. Unfair: a thread letting it go can take it
/// straight back. Not poisoned by a panic, not re-entrant (a thread that
/// takes it twice aborts).
///
/// ```
/// use kui_sync::Lock;
///
/// let lock = Lock::new(0_u32);
/// *lock.lock() += 1;
/// let held = lock.lock();
/// assert!(lock.try_lock().is_none());
/// drop(held);
/// assert_eq!(lock.try_lock().map(|value| *value), Some(1));
/// ```
#[repr(C)]
pub struct Lock<T> {
    /// `OS_UNFAIR_LOCK_INIT` (0) while free, the holder's thread port while
    /// held. A guard borrows the lock, so the word does not move while it
    /// is held.
    word: UnsafeCell<u32>,
    data: UnsafeCell<T>,
}

// SAFETY: the lock hands the data to one thread at a time, as std's
// `Mutex<T>` does, which is `Sync` for `T: Send`.
unsafe impl<T: Send> Sync for Lock<T> {}

impl<T> Lock<T> {
    /// A free lock over `data`.
    pub const fn new(data: T) -> Self {
        Self {
            word: UnsafeCell::new(0),
            data: UnsafeCell::new(data),
        }
    }

    /// Block until the lock is this thread's. A thread blocked here lends
    /// the holder its priority.
    pub fn lock(&self) -> LockGuard<'_, T> {
        // SAFETY: `word` is an initialized `os_unfair_lock`, borrowed for as
        // long as the guard holds it.
        unsafe { os_unfair_lock_lock(self.word.get()) };
        LockGuard {
            lock: self,
            _here: PhantomData,
        }
    }

    /// The lock if it is free now; `None` if any thread holds it.
    pub fn try_lock(&self) -> Option<LockGuard<'_, T>> {
        // SAFETY: as `lock`.
        let taken = unsafe { os_unfair_lock_trylock(self.word.get()) };
        // A guard only once taken: its drop lets the lock go, and a guard
        // made and dropped on a failed try would let another thread's lock
        // go, which aborts.
        if taken {
            Some(LockGuard {
                lock: self,
                _here: PhantomData,
            })
        } else {
            None
        }
    }

    /// The lock's word now (0 free, the holder's port and two flag bits
    /// held), for the tests.
    #[cfg(test)]
    #[allow(
        clippy::unnecessary_wraps,
        reason = "the fallback's has the same shape and no word"
    )]
    pub(crate) fn owner_word(&self) -> Option<u32> {
        // SAFETY: the word is a valid, aligned `u32` that libSystem only
        // reaches atomically; a load here is one more atomic access.
        Some(unsafe { AtomicU32::from_ptr(self.word.get()) }.load(Ordering::Relaxed))
    }
}

/// The lock, held: its drop lets it go, on unwind too.
///
/// It stays on the thread that took the lock (not `Send`): an
/// `os_unfair_lock` let go by another thread aborts the process.
///
/// ```compile_fail,E0277
/// fn send<T: Send>() {}
/// send::<kui_sync::LockGuard<'static, u32>>();
/// ```
#[must_use = "the lock is let go as soon as the guard drops"]
pub struct LockGuard<'a, T> {
    lock: &'a Lock<T>,
    _here: PhantomData<*const ()>,
}

impl<T> Deref for LockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: this thread holds the lock, so no other access to the data
        // overlaps the borrow.
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for LockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as `deref`, and the guard is borrowed mutably.
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for LockGuard<'_, T> {
    fn drop(&mut self) {
        // SAFETY: this thread took the lock (the guard is not `Send`) and
        // lets it go once.
        unsafe { os_unfair_lock_unlock(self.lock.word.get()) };
    }
}
