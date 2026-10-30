//! Thread QoS for KUI's frame threads (ADR-047 rule 6).
//!
//! The render thread (V1-D16) and the display-link threads (`kui-link`, the
//! run loop `kui-link-rl` and the CVDisplayLink control thread `kui-cv-ctl`)
//! run at user-interactive QoS, the class of the main thread and Core
//! Animation, so the scheduler does not park them behind background work
//! while a frame is due. macOS applies the class to the calling thread only,
//! so each thread calls [`set_current_thread_user_interactive`] as its first
//! action. A failure is counted ([`failure_count`]); `WindowTimings::qos_ok`
//! reports it.
//!
//! Worker threads whose work a user waits on, but which never run a frame
//! (the pipeline prewarm worker and its builder threads), run one class
//! lower, at user-initiated QoS ([`set_current_thread_user_initiated`]), so
//! the scheduler runs a frame thread ahead of them. A failure to set that
//! class is not a frame-thread failure and is not counted in
//! [`failure_count`].

use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};

/// Why the calling thread's QoS class was not set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QosError {
    /// This platform has no thread QoS classes.
    Unsupported,
    /// `pthread_set_qos_class_self_np` returned this error number.
    Os(i32),
}

impl fmt::Display for QosError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported => {
                f.write_str("thread QoS classes are not supported on this platform")
            }
            Self::Os(code) => write!(f, "pthread_set_qos_class_self_np failed with error {code}"),
        }
    }
}

impl std::error::Error for QosError {}

/// Failed [`set_current_thread_user_interactive`] calls in this process, on
/// any frame thread (DLH-j). `Unsupported` is not counted: a platform
/// without QoS classes has nothing to fail.
static FAILURES: AtomicU32 = AtomicU32::new(0);

/// How many [`set_current_thread_user_interactive`] calls have failed in
/// this process: the render threads, the link threads and the UI threads.
/// `kui::metrics::WindowTimings::qos_ok` reads it (DLH-j).
pub fn failure_count() -> u32 {
    FAILURES.load(Ordering::Relaxed)
}

/// `pthread_set_qos_class_self_np`'s status as a result, counting a failure.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn status_result(status: i32) -> Result<(), QosError> {
    if status == 0 {
        Ok(())
    } else {
        FAILURES.fetch_add(1, Ordering::Relaxed);
        Err(QosError::Os(status))
    }
}

/// Run the calling thread at user-interactive QoS.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)] // FFI; the crate root denies unsafe_code.
pub fn set_current_thread_user_interactive() -> Result<(), QosError> {
    // SAFETY: `pthread_set_qos_class_self_np` changes only the calling
    // thread's scheduling class. It receives a valid class and the
    // documented default relative priority (0) and reads no memory.
    let status = unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0)
    };
    status_result(status)
}

/// Run the calling thread at user-interactive QoS.
#[cfg(not(target_os = "macos"))]
pub fn set_current_thread_user_interactive() -> Result<(), QosError> {
    Err(QosError::Unsupported)
}

/// Whether the calling thread runs at user-interactive QoS.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)] // FFI; the crate root denies unsafe_code.
pub fn current_thread_is_user_interactive() -> bool {
    let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
    let mut relative_priority: libc::c_int = 0;
    // SAFETY: both out-pointers point at live locals of the declared types,
    // and `pthread_self()` names the calling thread, which is alive.
    let status = unsafe {
        libc::pthread_get_qos_class_np(
            libc::pthread_self(),
            &raw mut class,
            &raw mut relative_priority,
        )
    };
    status == 0 && matches!(class, libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE)
}

/// Whether the calling thread runs at user-interactive QoS (never, here).
#[cfg(not(target_os = "macos"))]
pub const fn current_thread_is_user_interactive() -> bool {
    false
}

/// Run the calling thread at user-initiated QoS.
///
/// For work a user is waiting on that is not a frame: below the frame
/// threads' user-interactive class, above the default one. Not counted in
/// [`failure_count`].
#[cfg(target_os = "macos")]
#[allow(unsafe_code)] // FFI; the crate root denies unsafe_code.
pub fn set_current_thread_user_initiated() -> Result<(), QosError> {
    // SAFETY: `pthread_set_qos_class_self_np` changes only the calling
    // thread's scheduling class. It receives a valid class and the
    // documented default relative priority (0) and reads no memory.
    let status = unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INITIATED, 0)
    };
    if status == 0 {
        Ok(())
    } else {
        Err(QosError::Os(status))
    }
}

/// Run the calling thread at user-initiated QoS.
#[cfg(not(target_os = "macos"))]
pub fn set_current_thread_user_initiated() -> Result<(), QosError> {
    Err(QosError::Unsupported)
}

/// Whether the calling thread runs at user-initiated QoS.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)] // FFI; the crate root denies unsafe_code.
pub fn current_thread_is_user_initiated() -> bool {
    let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
    let mut relative_priority: libc::c_int = 0;
    // SAFETY: both out-pointers point at live locals of the declared types,
    // and `pthread_self()` names the calling thread, which is alive.
    let status = unsafe {
        libc::pthread_get_qos_class_np(
            libc::pthread_self(),
            &raw mut class,
            &raw mut relative_priority,
        )
    };
    status == 0 && matches!(class, libc::qos_class_t::QOS_CLASS_USER_INITIATED)
}

/// Whether the calling thread runs at user-initiated QoS (never, here).
#[cfg(not(target_os = "macos"))]
pub const fn current_thread_is_user_initiated() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "macos")]
    fn a_thread_that_asks_for_user_interactive_qos_runs_at_it() {
        let observed = std::thread::spawn(|| {
            let set = set_current_thread_user_interactive();
            (set, current_thread_is_user_interactive())
        })
        .join()
        .expect("qos thread");
        assert_eq!(observed, (Ok(()), true));
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn qos_is_unsupported_off_macos() {
        assert_eq!(
            set_current_thread_user_interactive(),
            Err(QosError::Unsupported)
        );
        assert!(!current_thread_is_user_interactive());
    }

    /// The pipeline prewarm worker runs at user-initiated QoS, one class
    /// below the frame threads' user-interactive class. The thread starts at
    /// user-interactive QoS, so the reading must tell the two classes apart
    /// and the call must lower the class.
    #[test]
    #[cfg(target_os = "macos")]
    fn a_thread_that_asks_for_user_initiated_qos_runs_at_it() {
        let observed = std::thread::spawn(|| {
            let interactive = (
                set_current_thread_user_interactive(),
                current_thread_is_user_initiated(),
            );
            let set = set_current_thread_user_initiated();
            (
                interactive,
                set,
                current_thread_is_user_initiated(),
                current_thread_is_user_interactive(),
            )
        })
        .join()
        .expect("qos thread");
        assert_eq!(observed, ((Ok(()), false), Ok(()), true, false));
    }

    #[test]
    #[cfg(not(target_os = "macos"))]
    fn user_initiated_qos_is_unsupported_off_macos() {
        assert_eq!(
            set_current_thread_user_initiated(),
            Err(QosError::Unsupported)
        );
        assert!(!current_thread_is_user_initiated());
    }

    #[test]
    fn errors_name_their_cause() {
        assert_eq!(
            QosError::Os(22).to_string(),
            "pthread_set_qos_class_self_np failed with error 22"
        );
        assert_eq!(
            QosError::Unsupported.to_string(),
            "thread QoS classes are not supported on this platform"
        );
    }

    /// DLH-j: a failed call is counted for `WindowTimings::qos_ok`; a
    /// successful one is not. Other tests run alongside, so the count is
    /// read as a difference.
    #[test]
    fn a_failed_qos_call_is_counted() {
        let before = failure_count();
        assert_eq!(status_result(0), Ok(()));
        assert_eq!(failure_count(), before, "success is not a failure");
        assert_eq!(status_result(22), Err(QosError::Os(22)));
        assert!(failure_count() > before, "the failure is counted");
    }
}
