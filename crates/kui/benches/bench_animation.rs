//! Animation-subsystem benchmarks (A15).
//!
//! Pins the per-frame cost of the four pieces the rest of the
//! framework calls every frame an animation is active:
//!
//! - `tween_lerp/f32` — canonical `Tween<f32>::lerp` interpolation.
//! - `animation_spec_sample/*` — compiled authored tween, sequence,
//!   100k-keyframe, and repeat-forever timelines.
//! - `animation_controller/retarget_spring` — spec compilation and
//!   persistent-controller spring retargeting.
//! - `tween_sample/run_to_completion` — `TweenSimulation::x(elapsed)`
//!   walked across a 200ms run at 60fps cadence.
//! - `spring_sample/settle` — `SpringSimulation::x(elapsed)` walked
//!   until the spring's settling estimate.
//! - `fire_tickers/active_N` (N ∈ {1, 10, 50}) — full
//!   `SchedulerBinding::handle_begin_frame` with N registered tickers
//!   so the registry sees realistic per-frame fanout.
//! - `animation_dirty_mark_fanout/listeners_N` — drive an
//!   `AnimationController` and measure value-listener fanout when N
//!   listeners are attached.

use std::sync::Arc;
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use kui::alloc_counter::SystemCountingAllocator;
use kui::animation::{
    AnimationChannel, AnimationClock, AnimationController, AnimationExt, AnimationPolicy,
    AnimationSpec, AnimationStep, CompiledTimeline, Curve, Keyframes, ResolvedAnimationSpec,
    Simulation, Spring, SpringSimulation, SystemAnimationClock, Tween, TweenSimulation,
};
use kui::scheduler::{SchedulerBinding, TickerProvider};
use tokio::sync::mpsc;

mod common;
use common::iter_custom_tracked;

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

/// Build a fresh `SchedulerBinding` shared via `Arc`. Mirrors the
/// helper in `bench_reactive.rs::signal_setup` but without the
/// `StateStorage` / `StateRef` plumbing — animation paths don't need
/// state-storage scaffolding.
fn fresh_scheduler() -> Arc<SchedulerBinding> {
    let (redraw_tx, _redraw_rx) = mpsc::channel(16);
    let clock = Arc::new(SystemAnimationClock) as Arc<dyn AnimationClock>;
    SchedulerBinding::new(clock, redraw_tx)
}

/// `Tween<f32>::lerp` — hot-path single-sample cost. Locks the begin
/// and end mutexes and interpolates through the canonical `Animatable`
/// representation.
fn bench_tween_lerp(c: &mut Criterion) {
    let mut group = c.benchmark_group("tween_lerp");

    group.bench_function("f32", |b| {
        let tween: Tween<f32> = Tween::new(0.0_f32, 100.0_f32);
        let mut t: f64 = 0.0;
        iter_custom_tracked(b, "tween_lerp/f32", || {
            t = (t + 0.001) % 1.0;
            tween.lerp(t)
        });
    });

    group.finish();
}

/// `TweenSimulation::x(elapsed)` — full curve sample walked across
/// a 200ms tween at 60fps (13 samples per iter). Captures the
/// `Curve::sample` cost on the default `EaseInOut` plus the per-call
/// `inc_simulation_eval` overhead.
fn bench_tween_sample(c: &mut Criterion) {
    let mut group = c.benchmark_group("tween_sample");

    group.bench_function("run_to_completion", |b| {
        let sim = TweenSimulation::new(0.0, 1.0, Duration::from_millis(200), Curve::EaseInOut);
        iter_custom_tracked(b, "tween_sample/run_to_completion", || {
            let mut last = 0.0;
            for frame in 0..13 {
                let t = Duration::from_millis(frame * 16);
                last = sim.sample(t).value;
            }
            last
        });
    });

    group.finish();
}

/// `SpringSimulation::x(elapsed)` — sample a damped spring walked
/// until its settling-duration estimate. Spring physics dominates
/// over the constant counter overhead; this catches regressions in
/// the underlying solver.
fn bench_spring_sample(c: &mut Criterion) {
    let mut group = c.benchmark_group("spring_sample");

    group.bench_function("settle", |b| {
        let spring = Spring::new(1.0, 100.0, 10.0).expect("valid benchmark spring");
        let sim = SpringSimulation::new(spring, 0.0, 100.0, 0.0);
        let settle = sim
            .settling_duration()
            .expect("damped benchmark spring settles");
        // Sample at 60fps across the settle window — clamp to at
        // least 1 sample so a near-instant spring still measures.
        let steps = ((settle.as_millis() / 16) as u64).max(1);
        iter_custom_tracked(b, "spring_sample/settle", || {
            let mut last = 0.0;
            for frame in 0..steps {
                let t = Duration::from_millis(frame * 16);
                last = sim.sample(t).value;
            }
            last
        });
    });

    group.finish();
}

fn resolve(spec: &AnimationSpec) -> ResolvedAnimationSpec {
    spec.resolve(AnimationPolicy::Normal, AnimationChannel::Motion)
        .expect("normal motion resolves")
}

#[allow(clippy::cast_precision_loss)]
fn bench_animation_spec_sample(c: &mut Criterion) {
    let mut group = c.benchmark_group("animation_spec_sample");

    let tween = CompiledTimeline::compile(
        &resolve(&AnimationSpec::ease_in_out(Duration::from_millis(200))),
        0.0,
        1.0,
        0.0,
    );
    let mut tween_tick = 0_u64;
    group.bench_function("tween", |b| {
        iter_custom_tracked(b, "animation_spec_sample/tween", || {
            tween_tick = tween_tick.wrapping_add(1);
            tween.sample(Duration::from_nanos(tween_tick % 200_000_001))
        });
    });

    let sequence = AnimationSpec::sequence((0_u32..64).map(|index| {
        AnimationStep::new(
            f64::from(index + 1) / 64.0,
            AnimationSpec::linear(Duration::from_millis(1)),
        )
        .expect("finite sequence destination")
    }))
    .expect("valid 64-step sequence");
    let sequence = CompiledTimeline::compile(&resolve(&sequence), 0.0, 1.0, 0.0);
    let mut sequence_tick = 0_u64;
    group.bench_function("sequence_64", |b| {
        iter_custom_tracked(b, "animation_spec_sample/sequence_64", || {
            sequence_tick = sequence_tick.wrapping_add(1);
            sequence.sample(Duration::from_nanos(sequence_tick % 64_000_001))
        });
    });

    const KEYFRAME_COUNT: u64 = 100_000;
    let keyframes = Keyframes::linear((0..KEYFRAME_COUNT).map(|index| {
        (
            Duration::from_nanos(index),
            index as f32 / (KEYFRAME_COUNT - 1) as f32,
        )
    }))
    .expect("valid 100k-keyframe track");
    let keyframes = CompiledTimeline::compile(
        &resolve(&AnimationSpec::keyframes(keyframes)),
        0.0,
        1.0,
        0.0,
    );
    let mut keyframe_tick = 0_u64;
    group.bench_function("keyframes_100k", |b| {
        iter_custom_tracked(b, "animation_spec_sample/keyframes_100k", || {
            keyframe_tick = keyframe_tick.wrapping_add(97);
            keyframes.sample(Duration::from_nanos(keyframe_tick % KEYFRAME_COUNT))
        });
    });

    let repeating = AnimationSpec::linear(Duration::from_millis(10))
        .repeat_forever(true)
        .expect("repeatable finite child");
    let repeating = CompiledTimeline::compile(&resolve(&repeating), 0.0, 1.0, 0.0);
    let mut repeat_tick = 0_u64;
    group.bench_function("repeat_forever", |b| {
        iter_custom_tracked(b, "animation_spec_sample/repeat_forever", || {
            repeat_tick = repeat_tick.wrapping_add(1);
            repeating.sample(Duration::from_nanos(repeat_tick))
        });
    });

    group.finish();
}

fn bench_animation_controller(c: &mut Criterion) {
    let mut group = c.benchmark_group("animation_controller");
    group.bench_function("retarget_spring", |b| {
        let scheduler = fresh_scheduler();
        let controller = AnimationController::new(
            &scheduler,
            kui::frame::Lane::Layout,
            kui::frame::Activity::Essential,
        );
        let spring = Spring::from_response_damping_ratio(0.35, 0.8).expect("valid retarget spring");
        let spec = resolve(&AnimationSpec::spring(spring));
        controller.set_value(0.5);
        drop(controller.animate_to(1.0, spec.clone()));
        let first_frame = scheduler.current_frame_time();
        scheduler.handle_begin_frame(first_frame);
        scheduler.handle_post_frame_callbacks();
        scheduler.handle_begin_frame(first_frame + Duration::from_millis(16));
        scheduler.handle_post_frame_callbacks();
        assert!(controller.is_animating());
        assert_ne!(controller.velocity(), 0.0);

        // The warmed sample lies strictly between both destinations and has
        // nonzero spring velocity. Because the measured loop does not tick the
        // controller, every iteration retargets that same active sample to the
        // opposite endpoint and therefore exercises compilation plus velocity
        // handoff; no alternating iteration can collapse into an immediate
        // current-value no-op.
        let mut target = 0.0;
        iter_custom_tracked(b, "animation_controller/retarget_spring", || {
            let future = controller.animate_to(target, spec.clone());
            target = 1.0 - target;
            future
        });
    });
    group.finish();
}

/// `SchedulerBinding::handle_begin_frame` with N registered tickers.
/// Drives the public per-frame entry point so the bench captures the
/// full `fire_tickers` + `fire_persistents` path, including the new
/// `inc_animator_tick` per controller and the post-pass
/// `set_active_controllers`.
fn bench_fire_tickers(c: &mut Criterion) {
    let mut group = c.benchmark_group("fire_tickers");

    for n in [1_usize, 10, 50] {
        group.bench_with_input(BenchmarkId::new("active", n), &n, |b, &n| {
            let scheduler = fresh_scheduler();
            // Register N tickers via the public TickerProvider API.
            // Each has a no-op callback so the bench isolates the
            // dispatch cost rather than per-callback work.
            let tickers: Vec<_> = (0..n)
                .map(|_| {
                    scheduler
                        .new_ticker(Box::new(|_elapsed| { /* no-op */ }))
                        .schedules_layout(false)
                        .min_interval(Duration::ZERO)
                        .start()
                })
                .collect();

            iter_custom_tracked(b, &format!("fire_tickers/active/{n}"), || {
                scheduler.handle_begin_frame(Instant::now());
            });

            // Keep tickers alive across the iter loop, then drop here
            // so unregistration doesn't pollute the measurement.
            drop(tickers);
        });
    }

    group.finish();
}

/// Listener fanout through `AnimationController::animate_to` → controller
/// tick → value-listener loop. With N listeners
/// attached, each tick fires N callbacks; the bench measures the
/// per-iter cost of one frame's tick pump with that fanout.
fn bench_animation_dirty_mark_fanout(c: &mut Criterion) {
    use std::sync::atomic::{AtomicU64, Ordering};

    let mut group = c.benchmark_group("animation_dirty_mark_fanout");

    for n in [1_usize, 4, 50] {
        group.bench_with_input(BenchmarkId::new("listeners", n), &n, |b, &n| {
            let scheduler = fresh_scheduler();
            // 24h duration so the simulation never completes inside
            // the bench window — every iter pump_s `tick_controller`
            // with the listeners attached, not the cold post-settle
            // "no simulation" early-return path.
            let controller = AnimationController::new(
                &scheduler,
                kui::frame::Lane::Layout,
                kui::frame::Activity::Essential,
            );
            // Attach N value listeners (kept alive by the handle Vec).
            // Each increments a shared atomic so the optimiser can't
            // strip them.
            let sink = Arc::new(AtomicU64::new(0));
            let _handles: Vec<_> = (0..n)
                .map(|_| {
                    let sink = Arc::clone(&sink);
                    controller.add_listener(move || {
                        sink.fetch_add(1, Ordering::Relaxed);
                    })
                })
                .collect();

            // Start the controller animating; each `handle_begin_frame`
            // ticks it once. Use min_interval = ZERO + tight cadence so
            // every iter drives one tick + N listener fires.
            let _fut = controller.animate_to(
                1.0,
                resolve(&AnimationSpec::linear(Duration::from_hours(24))),
            );

            iter_custom_tracked(
                b,
                &format!("animation_dirty_mark_fanout/listeners/{n}"),
                || {
                    scheduler.handle_begin_frame(Instant::now());
                    sink.load(Ordering::Relaxed)
                },
            );
        });
    }

    group.finish();
}

criterion_group!(
    benches,
    bench_tween_lerp,
    bench_tween_sample,
    bench_spring_sample,
    bench_animation_spec_sample,
    bench_animation_controller,
    bench_fire_tickers,
    bench_animation_dirty_mark_fanout,
);

criterion_main!(benches);
