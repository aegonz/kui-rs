//! KUI's locks for data a UI thread shares with lower-priority threads.
//!
//! [`Lock`] is a mutual-exclusion lock whose holder a blocked thread lends
//! its priority. On Apple targets it is an `os_unfair_lock` (libSystem,
//! macOS 10.12 and later): its word holds the holder's thread port, so the
//! kernel always knows whom a waiter waits on and pushes the holder to the
//! waiter's priority, whichever path took the lock. std's `Mutex` there is
//! a pthread mutex in first-fit mode, which names its holder in a hint
//! written after the lock is taken and cleared before it is let go: a
//! waiter that blocks in between lends the holder nothing, and a UI thread
//! then waits on a preempted utility thread for as long as the scheduler
//! leaves it off the core (up to 16.8 ms in lane D's runs of 2026-12-10).
//! On other targets it is std's `Mutex`, which lends no priority (Linux's
//! futex, Windows' SRW lock): the bound on a UI thread's wait there is
//! still owed.
//!
//! The lock is not poisoned by a panic and is not re-entrant: a thread
//! that takes it twice deadlocks, or on Apple targets aborts. Its guard is
//! not `Send`, since an `os_unfair_lock` let go by a thread that does not
//! hold it aborts the process. There is no condition variable (an
//! `os_unfair_lock` has none): a thread that waits for a change records
//! its handle under the lock and parks, and whoever makes the change
//! unparks it past the lock.
//!
//! **No dependency**, KUI's or another's, so any KUI crate may use it, the
//! frame crate included; kui-core's dependency gate holds it to that. There
//! is no loom build here: a crate whose loom models take this lock swaps in
//! a wrapper over loom's `Mutex` with the same shape under its models'
//! cfg (kui-core's `cells::sync`).

#[cfg(target_vendor = "apple")]
mod unfair;
#[cfg(target_vendor = "apple")]
pub use unfair::{Lock, LockGuard};

#[cfg(not(target_vendor = "apple"))]
mod wrapped;
#[cfg(not(target_vendor = "apple"))]
pub use wrapped::{Lock, LockGuard};

#[cfg(test)]
mod tests {
    use super::Lock;
    use std::sync::Arc;
    use std::sync::mpsc::channel;

    /// Two threads that each add 100,000 under the lock end on 200,000.
    #[test]
    fn the_lock_hands_the_data_to_one_thread_at_a_time() {
        let lock = Arc::new(Lock::new(0_u64));
        let adders: Vec<_> = (0..2)
            .map(|_| {
                let lock = Arc::clone(&lock);
                std::thread::spawn(move || {
                    for _ in 0..100_000 {
                        *lock.lock() += 1;
                    }
                })
            })
            .collect();
        for adder in adders {
            adder.join().unwrap();
        }
        assert_eq!(*lock.lock(), 200_000);
    }

    /// A `try_lock` that finds the lock held by another thread returns
    /// `None` and leaves that thread's hold alone: a second try still
    /// fails, and once the holder lets go a try succeeds. (A guard made and
    /// dropped on the failed try would let the holder's lock go, which an
    /// `os_unfair_lock` answers by aborting the process.)
    #[test]
    fn a_failed_try_leaves_the_holders_lock_held() {
        let lock = Arc::new(Lock::new(7_u32));
        let (held_tx, held) = channel();
        let (release, released) = channel::<()>();
        let holder = {
            let lock = Arc::clone(&lock);
            std::thread::spawn(move || {
                let guard = lock.lock();
                held_tx.send(()).unwrap();
                released.recv().unwrap();
                drop(guard);
            })
        };
        held.recv().unwrap();
        assert!(lock.try_lock().is_none(), "the holder's lock was free");
        assert!(lock.try_lock().is_none(), "a failed try let the lock go");
        release.send(()).unwrap();
        holder.join().unwrap();
        assert_eq!(lock.try_lock().map(|value| *value), Some(7));
    }

    /// A panic under the lock does not poison it: the next taker gets the
    /// data as the panicking holder left it.
    #[test]
    fn a_panic_under_the_lock_leaves_it_usable() {
        let lock = Arc::new(Lock::new(1_u32));
        let panicked = {
            let lock = Arc::clone(&lock);
            std::thread::spawn(move || {
                let mut value = lock.lock();
                *value = 2;
                panic!("under the lock");
            })
            .join()
        };
        assert!(panicked.is_err());
        assert_eq!(*lock.lock(), 2);
        assert_eq!(lock.try_lock().map(|value| *value), Some(2));
    }
}
