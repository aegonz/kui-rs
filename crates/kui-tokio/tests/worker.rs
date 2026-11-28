//! `worker_start` (k-design R10, Q4): the runtime's threads, its workers
//! and its blocking pool, run at user-initiated QoS on macOS. The control
//! builds the same runtime without the hook, from a thread at utility QoS:
//! its threads are not user-initiated, so the reading is the hook's.

#![cfg(target_os = "macos")]

/// The calling thread's QoS class.
fn class() -> libc::qos_class_t {
    let mut class = libc::qos_class_t::QOS_CLASS_UNSPECIFIED;
    let mut relative: libc::c_int = 0;
    // SAFETY: both out-pointers point at live locals of the declared types,
    // and `pthread_self()` names the calling thread, which is alive.
    let status = unsafe {
        libc::pthread_get_qos_class_np(libc::pthread_self(), &raw mut class, &raw mut relative)
    };
    assert_eq!(status, 0);
    class
}

/// The classes a worker and a blocking-pool thread report, for a runtime
/// built on a utility thread, with or without the hook.
fn classes(hook: bool) -> (libc::qos_class_t, libc::qos_class_t) {
    std::thread::spawn(move || {
        // SAFETY: changes only the calling thread's class; reads no memory.
        let status =
            unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0) };
        assert_eq!(status, 0);
        let mut builder = tokio::runtime::Builder::new_multi_thread();
        builder.worker_threads(1).enable_all();
        if hook {
            builder.on_thread_start(kui_tokio::worker_start);
        }
        let runtime = builder.build().expect("a runtime");
        let worker = runtime
            .block_on(runtime.spawn(async { class() }))
            .expect("the worker's task");
        let blocking = runtime
            .block_on(runtime.spawn_blocking(class))
            .expect("the blocking job");
        (worker, blocking)
    })
    .join()
    .expect("the building thread")
}

#[test]
fn the_runtimes_threads_run_at_user_initiated() {
    let user_initiated = libc::qos_class_t::QOS_CLASS_USER_INITIATED as u32;
    let (worker, blocking) = classes(true);
    assert_eq!(
        (worker as u32, blocking as u32),
        (user_initiated, user_initiated)
    );
    let (worker, blocking) = classes(false);
    assert!(
        worker as u32 != user_initiated && blocking as u32 != user_initiated,
        "control: without the hook, the classes are {:#x} and {:#x}",
        worker as u32,
        blocking as u32
    );
}
