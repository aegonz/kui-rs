//! The app's tokio workers' QoS class (k-design R0, R11 Q4).
//!
//! The workspace's QoS calls live in `kui_frame::qos`, but kui-frame's macOS
//! block brings objc2, which this crate may not reach (kui-core's
//! `dependency_gate`), so the one class it needs is set here with the same
//! platform call, as kui-text sets its threads'. macOS applies it to the
//! calling thread only. Elsewhere it does nothing.

/// Run the calling thread at user-initiated QoS. Returns whether it was
/// set.
#[cfg(target_os = "macos")]
pub(crate) fn set_current_thread_user_initiated() -> bool {
    // SAFETY: `pthread_set_qos_class_self_np` changes only the calling
    // thread's scheduling class. It receives a valid class and the
    // documented default relative priority (0) and reads no memory.
    let status = unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INITIATED, 0)
    };
    status == 0
}

/// Run the calling thread at user-initiated QoS (no QoS classes here).
#[cfg(not(target_os = "macos"))]
pub(crate) const fn set_current_thread_user_initiated() -> bool {
    false
}
