//! T0: the scheduler's display-link lateness summary against scripted
//! callback times. Each tick's lateness is the next step's clock sample
//! minus the tick's vsync; a refresh the running link skipped counts as
//! skipped; a long stall lands in the overflow bucket and sets the max.

use std::time::{Duration, Instant};

use kui_frame::{
    ControlFlow, FrameScheduler, LATENESS_BUCKETS, LinkTick, SchedulerConfig, SchedulerEvent,
};

const T: Duration = Duration::from_nanos(8_333_333);

fn tick(scheduler: &mut FrameScheduler, v0: Instant, k: u32) {
    let at = v0 + T * k;
    scheduler.observe(SchedulerEvent::Link(LinkTick {
        timestamp: at,
        target: at + T,
        period: T,
        native_period: T,
    }));
}

const fn us(n: u64) -> Duration {
    Duration::from_micros(n)
}

#[test]
fn lateness_follows_scripted_callbacks_with_a_missed_one_and_a_stall() {
    let mut scheduler = FrameScheduler::new(SchedulerConfig::for_period(T));
    // A running animation keeps the link wanted throughout.
    scheduler.observe(SchedulerEvent::Registrations(ControlFlow::Continue));
    let v0 = Instant::now();
    // (tick index, how long after its vsync the loop stepped)
    let script = [
        (0, us(100)),
        (1, us(120)),
        // Refresh 2's callback never comes.
        (3, us(80)),
        (4, us(140)),
        // The UI thread stalls for 30 ms before it takes tick 5.
        (5, us(30_000)),
        (6, us(90)),
    ];
    for (k, late) in script {
        tick(&mut scheduler, v0, k);
        let now = v0 + T * k + late;
        let _ = scheduler.step(now);
        // A second step in the same slot takes no tick: no new sample.
        let _ = scheduler.step(now + us(10));
    }
    let lateness = scheduler.link_lateness();
    assert_eq!(lateness.samples(), 6, "one sample per tick taken");
    assert_eq!(lateness.skipped(), 1, "the missed refresh 2");
    assert_eq!(lateness.max(), Some(us(30_000)), "the stall");
    let buckets = lateness.buckets();
    assert_eq!(buckets[1], 3, "80, 90 and 100 µs: the (50, 100] µs bucket");
    assert_eq!(buckets[2], 2, "120 and 140 µs: the (100, 150] µs bucket");
    assert_eq!(buckets[LATENESS_BUCKETS - 1], 1, "the stall overflows");
    assert_eq!(lateness.percentile(500), Some(us(100)));
    assert_eq!(
        lateness.percentile(990),
        Some(us(30_000)),
        "with six samples p99 is the largest"
    );
}

#[test]
fn a_tick_from_a_stopped_link_is_not_counted() {
    let mut scheduler = FrameScheduler::new(SchedulerConfig::for_period(T));
    let v0 = Instant::now();
    // The initial frame, then nothing: the link idles out after its stop
    // count of empty slots.
    tick(&mut scheduler, v0, 0);
    let _ = scheduler.step(v0);
    scheduler.observe(SchedulerEvent::Completed { published: Some(1) });
    let mut k = 1;
    while scheduler.wants_link() {
        tick(&mut scheduler, v0, k);
        let _ = scheduler.step(v0 + T * k + us(100));
        k += 1;
        assert!(k < 10, "the link stops");
    }
    let counted = scheduler.link_lateness().samples();
    // A late tick the link sent before the host stopped it.
    tick(&mut scheduler, v0, k);
    let _ = scheduler.step(v0 + T * k + us(100));
    assert_eq!(scheduler.link_lateness().samples(), counted);
}
