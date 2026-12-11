//! Other targets' [`Lock`]: std's `Mutex`, which lends a holder no
//! priority (Linux's futex, Windows' SRW lock). A panic under it does not
//! poison it, as with the Apple targets' lock.

use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};

/// Data behind a lock.
///
/// std's `Mutex` here, which lends a holder no priority. Not poisoned by a
/// panic, not re-entrant.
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
pub struct Lock<T>(Mutex<T>);

impl<T> Lock<T> {
    /// A free lock over `data`.
    pub const fn new(data: T) -> Self {
        Self(Mutex::new(data))
    }

    /// Block until the lock is this thread's.
    pub fn lock(&self) -> LockGuard<'_, T> {
        LockGuard(
            self.0.lock().unwrap_or_else(PoisonError::into_inner),
            PhantomData,
        )
    }

    /// The lock if it is free now; `None` if any thread holds it.
    pub fn try_lock(&self) -> Option<LockGuard<'_, T>> {
        match self.0.try_lock() {
            Ok(guard) => Some(LockGuard(guard, PhantomData)),
            Err(TryLockError::Poisoned(guard)) => Some(LockGuard(guard.into_inner(), PhantomData)),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    /// No word names a holder here, for the tests.
    #[cfg(test)]
    #[allow(clippy::unused_self, reason = "the same shape as the Apple lock's")]
    pub(crate) const fn owner_word(&self) -> Option<u32> {
        None
    }
}

/// The lock, held: its drop lets it go. Not `Send`, as on Apple targets.
///
/// ```compile_fail,E0277
/// fn send<T: Send>() {}
/// send::<kui_sync::LockGuard<'static, u32>>();
/// ```
#[must_use = "the lock is let go as soon as the guard drops"]
pub struct LockGuard<'a, T>(MutexGuard<'a, T>, PhantomData<*const ()>);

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
