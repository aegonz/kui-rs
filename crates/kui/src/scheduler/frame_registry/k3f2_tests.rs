//! Reclaim mutation fences adopted from the K3 round-1 independent audit.

use std::sync::atomic::AtomicBool;
use std::sync::{Weak, mpsc};
use std::thread;

use super::*;
use crate::scheduler::FrameRegistration;

fn register(
    registry: &FrameRegistry,
    lane: Lane,
    activity: Activity,
    target: Option<ElementId>,
    f: impl FnMut(&FrameInfo) -> ControlFlow + Send + 'static,
) -> FrameRegistration {
    FrameRegistration::new(
        registry.register(lane, activity, target, Box::new(f)),
        Weak::new(),
    )
}

struct CountDrop(Arc<AtomicUsize>);
impl Drop for CountDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn registry() -> (Arc<WakeSlot>, Arc<FrameRegistry>) {
    let wake = WakeSlot::new();
    let registry = Arc::new(FrameRegistry::new(Instant::now(), Arc::clone(&wake)));
    (wake, registry)
}

fn counted(registry: &FrameRegistry, dropped: &Arc<AtomicUsize>) -> FrameRegistration {
    let capture = CountDrop(Arc::clone(dropped));
    register(
        registry,
        Lane::Paint,
        Activity::Essential,
        None,
        move |_| {
            std::hint::black_box(&capture);
            ControlFlow::Continue
        },
    )
}

fn pump(wake: &WakeSlot, registry: &FrameRegistry) -> usize {
    let mut passes = 0;
    while !wake.take().is_empty() {
        registry.reclaim();
        passes += 1;
        assert!(passes < 100_000, "the reclaim wake never settles");
    }
    passes
}

/// Mutant M31: `ReclaimSignal::resume` clears SUSPENDED but not the
/// generation count, so a chain restarted by external activity gets one
/// generation instead of sixteen. Pinned: a restart grants a fresh budget.
#[test]
fn k3r1_kill_a_restarted_destructor_chain_gets_a_fresh_generation_budget() {
    struct Reenter {
        registry: Weak<FrameRegistry>,
        count: Arc<AtomicUsize>,
    }
    impl Drop for Reenter {
        fn drop(&mut self) {
            if self.count.fetch_add(1, Ordering::SeqCst) < 511 {
                let Some(registry) = self.registry.upgrade() else {
                    return;
                };
                let capture = Self {
                    registry: self.registry.clone(),
                    count: Arc::clone(&self.count),
                };
                drop(register(
                    &registry,
                    Lane::Paint,
                    Activity::Essential,
                    None,
                    move |_| {
                        std::hint::black_box(&capture);
                        ControlFlow::Continue
                    },
                ));
            }
        }
    }
    let (wake, registry) = registry();
    let count = Arc::new(AtomicUsize::new(0));
    let capture = Reenter {
        registry: Arc::downgrade(&registry),
        count: Arc::clone(&count),
    };
    drop(register(
        &registry,
        Lane::Paint,
        Activity::Essential,
        None,
        move |_| {
            std::hint::black_box(&capture);
            ControlFlow::Continue
        },
    ));
    assert_eq!(
        pump(&wake, &registry),
        16,
        "the chain parks after 16 generations"
    );
    assert_eq!(count.load(Ordering::SeqCst), 16);
    // External loop activity restarts the chain.
    registry.resume_reclaim();
    assert_eq!(
        pump(&wake, &registry),
        16,
        "a restart grants sixteen generations, not one"
    );
    assert_eq!(count.load(Ordering::SeqCst), 32);
    assert!(wake.take().is_empty(), "the chain parks again");
    registry.clear();
}

/// Mutant M35: a cancellation that arrives after the chain was capped
/// clears SUSPENDED but sends no restart wake. In an idle window the
/// capture then stays retained until some unrelated wake. Pinned: the
/// first cancellation after the cap wakes the parked host.
#[test]
fn k3r1_kill_an_external_cancellation_after_the_cap_wakes_the_parked_host() {
    struct Reenter {
        registry: Weak<FrameRegistry>,
        count: Arc<AtomicUsize>,
    }
    impl Drop for Reenter {
        fn drop(&mut self) {
            if self.count.fetch_add(1, Ordering::SeqCst) < 511 {
                let Some(registry) = self.registry.upgrade() else {
                    return;
                };
                let capture = Self {
                    registry: self.registry.clone(),
                    count: Arc::clone(&self.count),
                };
                drop(register(
                    &registry,
                    Lane::Paint,
                    Activity::Essential,
                    None,
                    move |_| {
                        std::hint::black_box(&capture);
                        ControlFlow::Continue
                    },
                ));
            }
        }
    }
    let (wake, registry) = registry();
    let count = Arc::new(AtomicUsize::new(0));
    let capture = Reenter {
        registry: Arc::downgrade(&registry),
        count: Arc::clone(&count),
    };
    drop(register(
        &registry,
        Lane::Paint,
        Activity::Essential,
        None,
        move |_| {
            std::hint::black_box(&capture);
            ControlFlow::Continue
        },
    ));
    assert_eq!(pump(&wake, &registry), 16);
    assert!(wake.take().is_empty(), "the capped chain parks the host");
    // An ordinary registration is cancelled while the host is parked.
    let dropped = Arc::new(AtomicUsize::new(0));
    let handle = counted(&registry, &dropped);
    thread::spawn(move || drop(handle))
        .join()
        .expect("cancelling thread");
    assert_eq!(
        wake.take(),
        WakeReason::RECLAIM,
        "a cancellation after the cap must wake the parked host (lost wake otherwise)"
    );
    registry.reclaim();
    assert_eq!(
        dropped.load(Ordering::SeqCst),
        1,
        "the capture is freed by that wake"
    );
    registry.clear();
}

/// Mutants M23 and M25 (killed today only by a deadlock in
/// `fix_m4_sweep_retains_warmed_buffer_when_drop_stages_more_entries`):
/// the frame-end sweep's captures, on all three routes (slab, graveyard
/// pending, ready remainder of a partial maintenance pass), drop with
/// every registry lock free. A lock probe fails fast instead of hanging.
#[test]
fn k3r1_kill_sweep_captures_drop_outside_every_registry_lock_on_every_route() {
    struct Probe {
        registry: Weak<FrameRegistry>,
        route: &'static str,
        send: mpsc::Sender<(&'static str, [bool; 4])>,
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            let Some(registry) = self.registry.upgrade() else {
                return;
            };
            let free = [
                registry.cells.try_lock().is_some(),
                registry.scratch.try_lock().is_some(),
                registry.graveyard.try_lock().is_some(),
                registry.requested_layout.try_lock().is_some(),
            ];
            self.send.send((self.route, free)).unwrap();
        }
    }
    let (wake, registry) = registry();
    let (send, receive) = mpsc::channel();
    let probe = |route| Probe {
        registry: Arc::downgrade(&registry),
        route,
        send: send.clone(),
    };
    // Route "ready": a partial maintenance pass leaves this probe in the
    // ready remainder (pops take the newest first).
    let dropped = Arc::new(AtomicUsize::new(0));
    let ready_probe = probe("ready");
    let mut handles = vec![register(
        &registry,
        Lane::Paint,
        Activity::Essential,
        None,
        move |_| {
            std::hint::black_box(&ready_probe);
            ControlFlow::Continue
        },
    )];
    handles.extend((0..RECLAIM_BATCH + 43).map(|_| counted(&registry, &dropped)));
    drop(handles);
    assert_eq!(wake.take(), WakeReason::RECLAIM);
    registry.reclaim();
    assert_eq!(dropped.load(Ordering::SeqCst), RECLAIM_BATCH);
    assert_eq!(registry.graveyard.lock().ready.len(), 44);
    assert!(
        receive.try_recv().is_err(),
        "the ready probe is still retained"
    );
    // Route "graveyard": a register's cursor moves this dead cell out of
    // the slab into the pending buffer.
    let graveyard_probe = probe("graveyard");
    drop(register(
        &registry,
        Lane::Paint,
        Activity::Essential,
        None,
        move |_| {
            std::hint::black_box(&graveyard_probe);
            ControlFlow::Continue
        },
    ));
    let live = register(&registry, Lane::Paint, Activity::Essential, None, |_| {
        ControlFlow::Continue
    });
    live.pause();
    assert_eq!(registry.graveyard.lock().pending.len(), 1);
    // Route "slab": cancelled last, still in the slab when the sweep runs.
    let slab_probe = probe("slab");
    drop(register(
        &registry,
        Lane::Paint,
        Activity::Essential,
        None,
        move |_| {
            std::hint::black_box(&slab_probe);
            ControlFlow::Continue
        },
    ));
    assert_eq!(registry.cell_count(), 2);
    wake.take();
    drop(registry.defer_reclaim());
    let mut seen = Vec::new();
    for _ in 0..3 {
        let (route, free) = receive
            .recv_timeout(Duration::from_secs(2))
            .expect("the frame-end sweep destroys every retained capture");
        assert_eq!(
            free, [true; 4],
            "route {route}: locks free in the destructor: [slab, scratch, graveyard, layout targets]"
        );
        seen.push(route);
    }
    seen.sort_unstable();
    assert_eq!(seen, ["graveyard", "ready", "slab"]);
    assert_eq!(dropped.load(Ordering::SeqCst), RECLAIM_BATCH + 43);
    drop(live);
}

/// Mutant M49 (hardening only: M49 is already killed by
/// `k3f1_oversized_graveyards_expire_after_a_checked_quiet_window`, whose
/// "a gap alone must not forget the burst" check pins the hysteresis
/// indirectly). Without the 16x hysteresis an empty graveyard buffer
/// shrinks to the recorded peak on every idle check, so a steady
/// workload reallocates on the idle path. Pinned directly: a buffer
/// within 16x of the recorded peak keeps its capacity.
#[test]
fn k3r1_kill_a_warmed_graveyard_within_the_hysteresis_band_keeps_its_capacity() {
    let wake = WakeSlot::new();
    let epoch = Instant::now();
    let registry = FrameRegistry::new(epoch, Arc::clone(&wake));
    let dropped = Arc::new(AtomicUsize::new(0));
    for _ in 0..5_000 {
        drop(counted(&registry, &dropped));
    }
    pump(&wake, &registry);
    assert_eq!(dropped.load(Ordering::SeqCst), 5_000);
    let capacities = || {
        let buffers = registry.graveyard.lock();
        (buffers.pending.capacity(), buffers.ready.capacity())
    };
    let before = capacities();
    assert!(before.0 + before.1 >= 5_000);
    assert!(before.0 + before.1 <= 5_000 * 16, "{before:?}");
    registry.shrink_idle_capacity(epoch);
    assert_eq!(
        capacities(),
        before,
        "capacity within 16x of the recorded peak is kept (K1 hysteresis)"
    );
    registry.shrink_idle_capacity(epoch + Duration::from_secs(2));
    assert_eq!(capacities(), before, "the peak is checked over two windows");
}

/// Mutant M50: without the 256-entry floor, two quiet windows drive the
/// retained size to zero and every idle check frees a small warmed buffer,
/// which the next cancellation reallocates. Pinned: a buffer at or below
/// the floor is never released.
#[test]
fn k3r1_kill_a_graveyard_buffer_below_the_floor_survives_quiet_windows() {
    let wake = WakeSlot::new();
    let epoch = Instant::now();
    let registry = FrameRegistry::new(epoch, Arc::clone(&wake));
    let dropped = Arc::new(AtomicUsize::new(0));
    drop(counted(&registry, &dropped));
    pump(&wake, &registry);
    assert_eq!(dropped.load(Ordering::SeqCst), 1);
    let capacities = || {
        let buffers = registry.graveyard.lock();
        (buffers.pending.capacity(), buffers.ready.capacity())
    };
    let before = capacities();
    assert!(before.0 + before.1 > 0, "a warmed buffer exists");
    assert!(before.0 + before.1 <= RECLAIM_BATCH);
    for seconds in [2, 4, 6] {
        registry.shrink_idle_capacity(epoch + Duration::from_secs(seconds));
        assert_eq!(
            capacities(),
            before,
            "a buffer at or below the 256-entry floor is never released (t+{seconds}s)"
        );
    }
}

/// Mutant M14: teardown detaches every entry but does not mark it
/// dropped, so a handle that outlives the window still reports an active
/// registration. Pinned: after `clear`, every handle reports inactive.
#[test]
fn k3r1_kill_teardown_marks_every_registration_dropped() {
    let (_wake, registry) = registry();
    let live = register(&registry, Lane::Paint, Activity::Essential, None, |_| {
        ControlFlow::Continue
    });
    let parked = register(&registry, Lane::Paint, Activity::Essential, None, |_| {
        ControlFlow::Continue
    });
    parked.resume_at(Instant::now() + Duration::from_secs(1));
    registry.clear();
    assert!(!live.is_active(), "teardown marks the registration dropped");
    assert!(!parked.is_active());
    live.resume();
    assert!(
        !live.is_active(),
        "a dropped registration cannot be resumed"
    );
}

fn lens_register(
    registry: &FrameRegistry,
    f: impl FnMut(&FrameInfo) -> ControlFlow + Send + 'static,
) -> FrameRegistration {
    register(registry, Lane::Paint, Activity::Essential, None, f)
}

struct Chain {
    registry: Weak<FrameRegistry>,
    generations: Arc<AtomicUsize>,
    enabled: Arc<AtomicBool>,
}

impl Drop for Chain {
    fn drop(&mut self) {
        self.generations.fetch_add(1, Ordering::SeqCst);
        if !self.enabled.load(Ordering::SeqCst) {
            return;
        }
        let Some(registry) = self.registry.upgrade() else {
            return;
        };
        let next = Self {
            registry: self.registry.clone(),
            generations: Arc::clone(&self.generations),
            enabled: Arc::clone(&self.enabled),
        };
        drop(lens_register(&registry, move |_| {
            std::hint::black_box(&next);
            ControlFlow::Continue
        }));
    }
}

fn start_chain(
    registry: &Arc<FrameRegistry>,
    generations: &Arc<AtomicUsize>,
    enabled: &Arc<AtomicBool>,
) {
    let capture = Chain {
        registry: Arc::downgrade(registry),
        generations: Arc::clone(generations),
        enabled: Arc::clone(enabled),
    };
    drop(lens_register(registry, move |_| {
        std::hint::black_box(&capture);
        ControlFlow::Continue
    }));
}

/// Item 1 (cap): a parked destructor chain is re-armed by every external
/// source (a cancellation from another thread, a cancellation from the host
/// thread outside any region, `resume_reclaim`, a frame), each grants exactly
/// 16 more generations, and nothing else re-arms it. `reclaim()` alone and a
/// second `reclaim()` do not.
#[test]
fn k3f2_lens_parked_chain_rearm_sources() {
    for source in [
        "external_drop",
        "host_drop_outside_region",
        "resume",
        "frame",
    ] {
        let wake = WakeSlot::new();
        let registry = Arc::new(FrameRegistry::new(Instant::now(), Arc::clone(&wake)));
        let generations = Arc::new(AtomicUsize::new(0));
        let enabled = Arc::new(AtomicBool::new(true));
        start_chain(&registry, &generations, &enabled);
        assert_eq!(pump(&wake, &registry), 16, "{source}");
        assert_eq!(generations.load(Ordering::SeqCst), 16, "{source}");
        registry.reclaim();
        registry.reclaim();
        assert_eq!(generations.load(Ordering::SeqCst), 16, "{source}: parked");
        assert!(wake.take().is_empty(), "{source}: parked has no wake");
        let dropped = Arc::new(AtomicUsize::new(0));
        match source {
            "external_drop" => {
                let handle = counted(&registry, &dropped);
                wake.take();
                thread::spawn(move || drop(handle)).join().unwrap();
                assert_eq!(wake.take(), WakeReason::RECLAIM, "{source}: restart edge");
            }
            "host_drop_outside_region" => {
                let handle = counted(&registry, &dropped);
                wake.take();
                drop(handle);
                assert_eq!(wake.take(), WakeReason::RECLAIM, "{source}: restart edge");
            }
            "resume" => {
                registry.resume_reclaim();
                assert_eq!(wake.take(), WakeReason::RECLAIM, "{source}: restart edge");
            }
            "frame" => {
                drop(registry.defer_reclaim());
                // The frame's sweep destroyed the parked generation (17) and
                // its destructor's successor is DIRTY: finish(true) signals.
                assert_eq!(generations.load(Ordering::SeqCst), 17, "{source}");
                assert_eq!(
                    wake.take(),
                    WakeReason::RECLAIM,
                    "{source}: post-frame edge"
                );
            }
            _ => unreachable!(),
        }
        // The assertions above consumed the re-arm wake: act on it as the loop would, then pump.
        let before = generations.load(Ordering::SeqCst);
        registry.reclaim();
        let passes = 1 + pump(&wake, &registry);
        let after = generations.load(Ordering::SeqCst);
        eprintln!(
            "LENS rearm source={source} passes={passes} generations {before}->{after} external_dropped={}",
            dropped.load(Ordering::SeqCst)
        );
        assert_eq!(
            after - before,
            16,
            "{source}: a re-arm grants exactly 16 generations"
        );
        if source.ends_with("_drop") {
            assert_eq!(dropped.load(Ordering::SeqCst), 1, "{source}");
        }
        assert!(wake.take().is_empty(), "{source}: parked again");
        enabled.store(false, Ordering::SeqCst);
        registry.clear();
    }
}

/// Item 1 stress: three producer threads register and cancel captures whose
/// destructors may (a) register-and-cancel a successor (a chain of random
/// depth, some deeper than the 16-generation cap), (b) cancel a random live
/// handle from a shared pool (a cascade). Producers also pause/resume pooled
/// handles and raise `resume_reclaim` (as any STATE wake from another thread
/// does). The host acts only on wake bits, choosing a full frame or a
/// maintenance pass at random. At the end every capture ever created must be
/// destroyed exactly once, none before its handle died, and the slab empty.
#[test]
#[allow(clippy::too_many_lines)] // Keep the independent lens scenario together.
fn k3f2_lens_stress_chains_cascades_and_frames_never_strand() {
    use crate::frame::FOREGROUND;
    use std::sync::Mutex;
    const PERIOD: Duration = Duration::from_micros(8_333);
    type Pool = Arc<Mutex<Vec<Option<(FrameRegistration, Arc<AtomicBool>)>>>>;

    struct Capture {
        created: Arc<AtomicUsize>,
        destroyed: Arc<AtomicUsize>,
        handle_dead: Arc<AtomicBool>,
        registry: Weak<FrameRegistry>,
        pool: Pool,
        depth: u32,
        seed: u64,
    }
    fn next(seed: &mut u64) -> u64 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        *seed
    }
    fn make(
        registry: &Arc<FrameRegistry>,
        created: &Arc<AtomicUsize>,
        destroyed: &Arc<AtomicUsize>,
        pool: &Pool,
        depth: u32,
        seed: u64,
    ) -> (FrameRegistration, Arc<AtomicBool>) {
        created.fetch_add(1, Ordering::SeqCst);
        let handle_dead = Arc::new(AtomicBool::new(false));
        let capture = Capture {
            created: Arc::clone(created),
            destroyed: Arc::clone(destroyed),
            handle_dead: Arc::clone(&handle_dead),
            registry: Arc::downgrade(registry),
            pool: Arc::clone(pool),
            depth,
            seed,
        };
        let handle = lens_register(registry, move |_| {
            std::hint::black_box(&capture);
            ControlFlow::Continue
        });
        (handle, handle_dead)
    }
    impl Drop for Capture {
        fn drop(&mut self) {
            assert!(
                self.handle_dead.load(Ordering::SeqCst),
                "a live registration's capture was destroyed"
            );
            self.destroyed.fetch_add(1, Ordering::SeqCst);
            let Some(registry) = self.registry.upgrade() else {
                return;
            };
            let mut seed = self.seed;
            let r = next(&mut seed);
            if self.depth > 0 {
                let (h, dead) = make(
                    &registry,
                    &self.created,
                    &self.destroyed,
                    &self.pool,
                    self.depth - 1,
                    seed,
                );
                dead.store(true, Ordering::SeqCst);
                drop(h);
            }
            if r.is_multiple_of(3) {
                let victim = {
                    let mut pool = self.pool.lock().unwrap();
                    if pool.is_empty() {
                        None
                    } else {
                        let i = (r as usize / 3) % pool.len();
                        pool[i].take()
                    }
                };
                if let Some((handle, flag)) = victim {
                    flag.store(true, Ordering::SeqCst);
                    drop(handle);
                }
            }
        }
    }
    let wake = WakeSlot::new();
    let registry = Arc::new(FrameRegistry::new(Instant::now(), Arc::clone(&wake)));
    let created = Arc::new(AtomicUsize::new(0));
    let destroyed = Arc::new(AtomicUsize::new(0));
    let pool: Pool = Arc::new(Mutex::new(Vec::new()));
    let running = Arc::new(AtomicBool::new(true));
    const PER_PRODUCER: usize = 20_000;
    let producers: Vec<_> = (0..3)
        .map(|p| {
            let registry = Arc::clone(&registry);
            let created = Arc::clone(&created);
            let destroyed = Arc::clone(&destroyed);
            let pool = Arc::clone(&pool);
            thread::spawn(move || {
                let mut seed = 0x9E37_79B9_7F4A_7C15 ^ ((p as u64 + 1) * 0x1234_5678_9ABC_DEF1);
                for _ in 0..PER_PRODUCER {
                    let r = next(&mut seed);
                    let depth = if r.is_multiple_of(11) {
                        (r / 11 % 40) as u32
                    } else {
                        0
                    };
                    let (handle, dead) = make(
                        &registry,
                        &created,
                        &destroyed,
                        &pool,
                        depth,
                        next(&mut seed),
                    );
                    if r.is_multiple_of(2) {
                        dead.store(true, Ordering::SeqCst);
                        drop(handle);
                    } else {
                        pool.lock().unwrap().push(Some((handle, dead)));
                    }
                    if r.is_multiple_of(7) {
                        registry.resume_reclaim();
                    }
                    if r.is_multiple_of(5) {
                        let pool = pool.lock().unwrap();
                        if !pool.is_empty() {
                            let i = (r / 5) as usize % pool.len();
                            if let Some((h, _)) = &pool[i] {
                                if r.is_multiple_of(10) {
                                    h.pause()
                                } else {
                                    h.resume_at(Instant::now())
                                }
                            }
                        }
                    }
                }
            })
        })
        .collect();
    let host = {
        let wake = Arc::clone(&wake);
        let registry = Arc::clone(&registry);
        let running = Arc::clone(&running);
        thread::spawn(move || {
            let mut seed = 0xD1B5_4A32_D192_ED03u64;
            let mut frames = 0usize;
            let mut passes = 0usize;
            let mut idle_spins = 0usize;
            loop {
                let reasons = wake.take();
                if reasons.is_empty() && !running.load(Ordering::SeqCst) {
                    break;
                }
                if reasons.is_empty() {
                    idle_spins += 1;
                    thread::yield_now();
                    continue;
                }
                if next(&mut seed).is_multiple_of(5) {
                    let mut out = FiredDemand::default();
                    let guard = registry.defer_reclaim();
                    registry.fire(
                        &frame_info_at(frames as u64, Instant::now(), PERIOD, FrameKind::Animation),
                        &FOREGROUND,
                        &mut out,
                    );
                    drop(guard);
                    frames += 1;
                } else {
                    registry.reclaim();
                    passes += 1;
                }
            }
            (frames, passes, idle_spins)
        })
    };
    for producer in producers {
        producer.join().unwrap();
    }
    running.store(false, Ordering::SeqCst);
    let (frames, passes, idle_spins) = host.join().unwrap();
    // Quiescence: the host acts on bits; a parked chain needs external activity.
    let mut rearms = 0;
    let mut quiesce_passes = 0;
    loop {
        quiesce_passes += pump(&wake, &registry);
        registry.resume_reclaim();
        if wake.take().is_empty() {
            break;
        }
        rearms += 1;
        registry.reclaim();
        quiesce_passes += 1;
        assert!(rearms < 10_000);
    }
    // Drop the pool (external cancellations), then drain again.
    let pooled: Vec<_> = pool.lock().unwrap().drain(..).collect();
    for (handle, flag) in pooled.into_iter().flatten() {
        flag.store(true, Ordering::SeqCst);
        drop(handle);
    }
    let mut rearms2 = 0;
    loop {
        quiesce_passes += pump(&wake, &registry);
        registry.resume_reclaim();
        if wake.take().is_empty() {
            break;
        }
        rearms2 += 1;
        registry.reclaim();
        quiesce_passes += 1;
        assert!(rearms2 < 10_000);
    }
    eprintln!(
        "LENS stress created={} destroyed={} frames={frames} passes={passes} idle_spins={idle_spins} quiesce_passes={quiesce_passes} rearms={rearms}+{rearms2} cells={}",
        created.load(Ordering::SeqCst),
        destroyed.load(Ordering::SeqCst),
        registry.cell_count()
    );
    assert_eq!(
        destroyed.load(Ordering::SeqCst),
        created.load(Ordering::SeqCst),
        "every capture is destroyed exactly once"
    );
    assert_eq!(registry.cell_count(), 0);
    assert!(wake.take().is_empty());
}
