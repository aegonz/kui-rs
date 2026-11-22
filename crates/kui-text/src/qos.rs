//! The thread classes of this crate's threads. A window's first frame
//! waits on the `kui-fonts` thread
//! ([`PendingLibrary::wait`](crate::PendingLibrary::wait)), and work a
//! frame waits on runs at user-initiated QoS. No frame waits on the
//! numeric proof's thread ([`crate::NUMERIC_THREAD`]), which runs at
//! utility QoS.
//!
//! The workspace's QoS calls live in `kui_frame::qos`, but kui-text is a
//! leaf crate and may not depend on kui-frame (kui-core's `dependency_gate`),
//! so the two classes this crate's threads need are set here with the same
//! platform call, `pthread_set_qos_class_self_np`. macOS applies it to the
//! calling thread only. Elsewhere these calls do nothing.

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

/// Whether the calling thread runs at user-initiated QoS.
#[cfg(target_os = "macos")]
pub(crate) fn current_thread_is_user_initiated() -> bool {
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
pub(crate) const fn current_thread_is_user_initiated() -> bool {
    false
}

/// Run the calling thread at utility QoS: work done ahead of need, which
/// no frame waits on (the numeric proof's worker). Returns whether it was
/// set.
#[cfg(target_os = "macos")]
pub(crate) fn set_current_thread_utility() -> bool {
    // SAFETY: as in `set_current_thread_user_initiated`: the call changes
    // only the calling thread's class and reads no memory.
    let status =
        unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) };
    status == 0
}

/// Run the calling thread at utility QoS (no QoS classes here).
#[cfg(not(target_os = "macos"))]
pub(crate) const fn set_current_thread_utility() -> bool {
    false
}
