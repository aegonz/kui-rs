use std::sync::Weak;

use super::*;
use crate::scheduler::FrameRegistration;

fn register(registry: &FrameRegistry, capture: impl Send + 'static) -> FrameRegistration {
    FrameRegistration::new(
        registry.register(
            Lane::Paint,
            Activity::Essential,
            None,
            Box::new(move |_| {
                std::hint::black_box(&capture);
                ControlFlow::Continue
            }),
        ),
        Weak::new(),
    )
}

fn pump(wake: &WakeSlot, registry: &FrameRegistry, limit: usize) -> usize {
    let mut passes = 0;
    loop {
        let reasons = wake.take();
        if reasons.is_empty() {
            return passes;
        }
        assert_eq!(reasons, WakeReason::RECLAIM);
        assert!(
            passes < limit,
            "maintenance did not park within {limit} passes"
        );
        registry.reclaim();
        passes += 1;
    }
}

type LiveRegistrations = Arc<Mutex<Vec<FrameRegistration>>>;

struct OwnedNext {
    next: Option<FrameRegistration>,
    dropped: Arc<AtomicUsize>,
    create: Option<(Weak<FrameRegistry>, LiveRegistrations)>,
}

impl Drop for OwnedNext {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Ordering::SeqCst);
        if let Some((registry, live)) = &self.create
            && let Some(registry) = registry.upgrade()
        {
            live.lock().push(register(&registry, ()));
        }
        drop(self.next.take());
    }
}

fn finite_chains(chains: usize, depth: usize, create_at: &[usize]) -> usize {
    let wake = WakeSlot::new();
    let registry = Arc::new(FrameRegistry::new(Instant::now(), Arc::clone(&wake)));
    let dropped = Arc::new(AtomicUsize::new(0));
    let live = Arc::new(Mutex::new(Vec::new()));
    let mut heads = Vec::new();
    for _ in 0..chains {
        let mut next = None;
        for index in 0..depth {
            let capture = OwnedNext {
                next,
                dropped: Arc::clone(&dropped),
                create: create_at
                    .contains(&index)
                    .then(|| (Arc::downgrade(&registry), Arc::clone(&live))),
            };
            let handle = register(&registry, capture);
            handle.pause();
            next = Some(handle);
        }
        heads.push(next.unwrap());
    }
    assert!(wake.take().is_empty());
    drop(heads);
    let passes = pump(&wake, &registry, chains * depth + 1);
    assert_eq!(
        dropped.load(Ordering::SeqCst),
        chains * depth,
        "finite ownership chains must drain"
    );
    assert_eq!(registry.cell_count(), chains * create_at.len());
    assert_eq!(live.lock().len(), chains * create_at.len());
    assert!(live.lock().iter().all(FrameRegistration::is_active));
    assert!(wake.take().is_empty());
    assert_eq!(
        registry.reclaim_signal.state.load(Ordering::Acquire) & RECLAIM_PENDING,
        0
    );
    eprintln!(
        "K3F2 finite chains={chains} depth={depth} creating={} passes={passes}",
        create_at.len()
    );
    passes
}

#[test]
fn k3f2_forty_preexisting_registrations_drain_without_outside_activity() {
    assert!(finite_chains(1, 40, &[]) <= 41);
}

#[test]
fn k3f2_six_hundred_preexisting_chains_of_twenty_drain_completely() {
    assert_eq!(finite_chains(600, 20, &[]), 60);
}

#[test]
fn k3f2_forty_preexisting_registrations_with_three_finite_creations_drain() {
    assert_eq!(finite_chains(1, 40, &[5, 17, 29]), 40);
}

struct Alternate {
    registry: Weak<FrameRegistry>,
    creating: Arc<AtomicUsize>,
}

impl Drop for Alternate {
    fn drop(&mut self) {
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        if self.creating.fetch_add(1, Ordering::SeqCst) >= 80 {
            return;
        }
        let next = register(
            &registry,
            Self {
                registry: self.registry.clone(),
                creating: Arc::clone(&self.creating),
            },
        );
        // The bridge destroys only a pre-existing handle on its own pass.
        drop(register(&registry, next));
    }
}

#[test]
fn k3f2_noncreating_passes_preserve_the_creating_generation_count() {
    let wake = WakeSlot::new();
    let registry = Arc::new(FrameRegistry::new(Instant::now(), Arc::clone(&wake)));
    let creating = Arc::new(AtomicUsize::new(0));
    drop(register(
        &registry,
        Alternate {
            registry: Arc::downgrade(&registry),
            creating: Arc::clone(&creating),
        },
    ));
    let passes = pump(&wake, &registry, 200);
    let created = creating.load(Ordering::SeqCst);
    // Avoid generating work while unwinding a failed assertion.
    creating.store(100, Ordering::SeqCst);
    registry.clear();
    assert_eq!(passes, 31);
    assert_eq!(created, 16);
}

#[test]
fn k3f2_only_the_first_park_sets_the_warning_flag() {
    let wake = WakeSlot::new();
    let signal = ReclaimSignal::new(Arc::clone(&wake));
    for previous_warning in [0, RECLAIM_WARNED] {
        signal.state.store(
            RECLAIM_BUSY
                | RECLAIM_DIRTY
                | RECLAIM_CREATED
                | (15 * RECLAIM_GENERATION)
                | previous_warning,
            Ordering::Release,
        );
        signal.finish(false);
        assert_ne!(signal.state.load(Ordering::Acquire) & RECLAIM_WARNED, 0);
        assert!(wake.take().is_empty());
        assert!(
            !signal.claim_warning(),
            "the first park already claimed the warning"
        );
        signal.resume();
        assert_ne!(signal.state.load(Ordering::Acquire) & RECLAIM_WARNED, 0);
        wake.take();
    }
}

#[test]
fn k3f2_external_resets_preserve_current_pass_creation() {
    for request in [false, true] {
        let wake = WakeSlot::new();
        let signal = Arc::new(ReclaimSignal::new(Arc::clone(&wake)));
        signal.state.store(
            RECLAIM_BUSY | RECLAIM_DIRTY | RECLAIM_CREATED | (15 * RECLAIM_GENERATION),
            Ordering::Release,
        );
        let other = Arc::clone(&signal);
        std::thread::spawn(move || {
            if request {
                other.request();
            } else {
                other.resume();
            }
        })
        .join()
        .unwrap();
        assert_eq!(
            signal.state.load(Ordering::Acquire),
            RECLAIM_BUSY | RECLAIM_DIRTY | RECLAIM_CREATED
        );
        assert!(wake.take().is_empty(), "BUSY retains wake ownership");
        signal.finish(false);
        assert_eq!(
            signal.state.load(Ordering::Acquire),
            RECLAIM_DIRTY | RECLAIM_GENERATION
        );
        assert_eq!(wake.take(), WakeReason::RECLAIM);
    }
}

#[test]
fn k3f2_creation_without_pending_work_never_wakes_or_parks() {
    let wake = WakeSlot::new();
    let registry = Arc::new(FrameRegistry::new(Instant::now(), Arc::clone(&wake)));
    let dropped = Arc::new(AtomicUsize::new(0));
    let live = Arc::new(Mutex::new(Vec::new()));
    drop(register(
        &registry,
        OwnedNext {
            next: None,
            dropped,
            create: Some((Arc::downgrade(&registry), Arc::clone(&live))),
        },
    ));
    assert_eq!(pump(&wake, &registry, 2), 1);
    assert_eq!(
        registry.reclaim_signal.state.load(Ordering::Acquire),
        RECLAIM_GENERATION
    );
    assert_eq!(live.lock().len(), 1);
    assert!(live.lock()[0].is_active());
}

#[test]
fn a_registration_inside_a_full_frame_sets_no_created_bit() {
    let wake = WakeSlot::new();
    let registry = Arc::new(FrameRegistry::new(Instant::now(), Arc::clone(&wake)));
    let state = || registry.reclaim_signal.state.load(Ordering::Acquire);
    let frame = registry.defer_reclaim();
    assert_eq!(state() & RECLAIM_CREATED, 0);
    let live = register(&registry, ());
    assert_eq!(
        state() & RECLAIM_CREATED,
        0,
        "a full frame's own registration is not destructor creation; CREATED stays clear"
    );
    let churn: Vec<_> = (0..64).map(|_| register(&registry, ())).collect();
    assert_eq!(state() & RECLAIM_CREATED, 0);
    drop(churn);
    assert_eq!(
        state() & RECLAIM_CREATED,
        0,
        "cancellations inside the frame set DIRTY only"
    );
    drop(frame);
    assert_eq!(
        state() & (RECLAIM_CREATED | RECLAIM_GENERATIONS | RECLAIM_SUSPENDED),
        0
    );
    assert!(live.is_active());
    drop(live);
    wake.take();
    registry.clear();
}

#[test]
fn registrations_from_outside_the_pass_never_count_as_creation() {
    struct Link {
        next: Option<FrameRegistration>,
        dropped: Arc<AtomicUsize>,
        spawn: Option<(Weak<FrameRegistry>, LiveRegistrations)>,
    }
    impl Drop for Link {
        fn drop(&mut self) {
            self.dropped.fetch_add(1, Ordering::SeqCst);
            if let Some((registry, live)) = &self.spawn
                && let Some(registry) = registry.upgrade()
            {
                // Another thread registers while this pass runs its destructors.
                let live = Arc::clone(live);
                std::thread::spawn(move || live.lock().push(register(&registry, ())))
                    .join()
                    .expect("registering thread");
            }
            drop(self.next.take());
        }
    }
    const DEPTH: usize = 40;
    for during_pass in [false, true] {
        let wake = WakeSlot::new();
        let registry = Arc::new(FrameRegistry::new(Instant::now(), Arc::clone(&wake)));
        let dropped = Arc::new(AtomicUsize::new(0));
        let live: LiveRegistrations = Arc::new(Mutex::new(Vec::new()));
        let mut head = None;
        for _ in 0..DEPTH {
            let handle = register(
                &registry,
                Link {
                    next: head.take(),
                    dropped: Arc::clone(&dropped),
                    spawn: during_pass.then(|| (Arc::downgrade(&registry), Arc::clone(&live))),
                },
            );
            handle.pause();
            head = Some(handle);
        }
        assert!(wake.take().is_empty());
        drop(head);
        let mut passes = 0;
        loop {
            let reasons = wake.take();
            if reasons.is_empty() {
                break;
            }
            assert_eq!(reasons, WakeReason::RECLAIM, "during_pass={during_pass}");
            if !during_pass {
                // The host thread outside any region, then another thread.
                live.lock().push(register(&registry, ()));
                let (other, sink) = (Arc::clone(&registry), Arc::clone(&live));
                std::thread::spawn(move || sink.lock().push(register(&other, ())))
                    .join()
                    .expect("registering thread");
            }
            registry.reclaim();
            passes += 1;
            assert!(
                passes <= DEPTH + 1,
                "during_pass={during_pass}: the finite chain never parks"
            );
        }
        let state = registry.reclaim_signal.state.load(Ordering::Acquire);
        assert_eq!(
            dropped.load(Ordering::SeqCst),
            DEPTH,
            "during_pass={during_pass}: registrations from outside the pass counted as \
             destructor creation and parked a finite chain (state {state:#x}, {passes} passes)"
        );
        assert_eq!(
            state & (RECLAIM_SUSPENDED | RECLAIM_GENERATIONS | RECLAIM_CREATED),
            0,
            "during_pass={during_pass}: no generation was counted"
        );
        assert_eq!(
            live.lock().len(),
            if during_pass { DEPTH } else { 2 * passes }
        );
        assert!(live.lock().iter().all(FrameRegistration::is_active));
        assert!(wake.take().is_empty());
        drop(live.lock().drain(..).collect::<Vec<_>>());
        registry.clear();
    }
}

#[test]
fn a_fresh_registry_has_not_warned() {
    let wake = WakeSlot::new();
    let registry = FrameRegistry::new(Instant::now(), wake);
    assert_eq!(
        registry.reclaim_signal.state.load(Ordering::Acquire),
        0,
        "a new registry starts with every reclaim bit clear, WARNED included"
    );
    assert!(
        registry.reclaim_signal.claim_warning(),
        "the first park owns the warning"
    );
    assert!(!registry.reclaim_signal.claim_warning());
}

#[test]
fn external_resume_writes_only_when_suspension_or_generations_need_resetting() {
    for initial in [
        0,
        RECLAIM_BUSY | RECLAIM_DIRTY | RECLAIM_CREATED | RECLAIM_WARNED,
        RECLAIM_SUSPENDED,
        RECLAIM_GENERATION,
        RECLAIM_SUSPENDED | (16 * RECLAIM_GENERATION),
    ] {
        let wake = WakeSlot::new();
        let signal = Arc::new(ReclaimSignal::new(wake));
        signal.state.store(initial, Ordering::Release);
        let external = Arc::clone(&signal);
        std::thread::spawn(move || {
            assert!(!external.is_host_thread());
            external.resume();
        })
        .join()
        .unwrap();
        let expected_writes = usize::from(initial & (RECLAIM_SUSPENDED | RECLAIM_GENERATIONS) != 0);
        assert_eq!(
            signal.resume_writes.load(Ordering::Relaxed),
            expected_writes,
            "initial state {initial:#x}: resume writes only to reset suspension or generations"
        );
        assert_eq!(
            signal.state.load(Ordering::Acquire),
            initial & !(RECLAIM_SUSPENDED | RECLAIM_GENERATIONS)
        );
    }
}
