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
//! - `frame_registry_fire/active/N` (N ∈ {1, 10, 50}):
//!   `SchedulerBinding::fire` with N due, targeted registrations and an
//!   attached dirty registry. It takes one body lock per registration and
//!   allocates nothing in steady state, including clean-to-dirty insertions,
//!   the redraw wake edge and draining into a retained paint buffer (PERF-41).

use std::sync::Arc;
use std::time::{Duration, Instant};

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use kui::alloc_counter::SystemCountingAllocator;
use kui::animation::{
    AnimationChannel, AnimationClock, AnimationController, AnimationPolicy, AnimationSpec,
    AnimationStep, CompiledTimeline, Curve, Keyframes, ResolvedAnimationSpec, Simulation, Spring,
    SpringSimulation, SystemAnimationClock, Tween, TweenSimulation,
};
use kui::frame::{Activity, ControlFlow, FOREGROUND, FrameInfo, FrameKind, Lane, SlotIndex};
use kui::interaction::ElementId;
use kui::scheduler::SchedulerBinding;

mod common;
use common::iter_custom_tracked;

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

/// Build a fresh `SchedulerBinding` shared via `Arc`. Mirrors the
/// helper in `bench_reactive.rs::signal_setup` but without the
/// `StateStorage` / `StateRef` plumbing — animation paths don't need
/// state-storage scaffolding.
fn fresh_scheduler() -> Arc<SchedulerBinding> {
    let wake = kui::app::wake::WakeSlot::new();
    let clock = Arc::new(SystemAnimationClock) as Arc<dyn AnimationClock>;
    SchedulerBinding::new(clock, wake)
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
        let fire = |begin: Instant| {
            let period = Duration::from_micros(16_667);
            let fired = scheduler.fire(
                &FrameInfo {
                    slot: SlotIndex(0),
                    begin,
                    now: begin,
                    target: begin + period,
                    deadline: begin + period,
                    period,
                    native_period: period,
                    kind: FrameKind::Animation,
                },
                &FOREGROUND,
            );
            scheduler.recycle(fired);
        };
        fire(first_frame);
        fire(first_frame + Duration::from_millis(16));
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

/// `SchedulerBinding::fire` with N due registrations (KUI v2 V1). It
/// replaces `fire_tickers/*` and `animation_dirty_mark_fanout/*`.
fn bench_frame_registry_fire(c: &mut Criterion) {
    let mut group = c.benchmark_group("frame_registry_fire");
    for n in [1_usize, 10, 50] {
        group.bench_with_input(BenchmarkId::new("active", n), &n, |b, &n| {
            // The public host constructor attaches and retains the registry.
            // All fixture construction and mounting stays outside the sample.
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let wake = kui::app::wake::WakeSlot::new();
            let mut container = kui::ViewContainer::new(
                Box::new(|| Box::new(kui::component::Empty)),
                runtime.handle().clone(),
                Arc::clone(&wake),
            );
            container.resize(kui::layout::Size::new(200.0, 200.0));
            container.rebuild();
            container.layout();
            let scheduler = Arc::clone(container.scheduler());
            let dirty = container.dirty_registry();
            // Both halves of the retained drain must be warm before the
            // allocation sample; its helper performs just one warm-up fire.
            let mut paint_ids = rustc_hash::FxHashSet::default();
            paint_ids.reserve(n);
            let registrations: Vec<_> = (0..n)
                .map(|_| {
                    scheduler.on_frame(
                        Lane::Paint,
                        Activity::Essential,
                        Some(ElementId::new()),
                        |_: &FrameInfo| ControlFlow::Continue,
                    )
                })
                .collect();
            let period = Duration::from_micros(8_333);
            let mut begin = scheduler.current_frame_time();
            iter_custom_tracked(b, &format!("frame_registry_fire/active/{n}"), || {
                begin += period;
                let fired = scheduler.fire(
                    &FrameInfo {
                        slot: SlotIndex(0),
                        begin,
                        now: begin,
                        target: begin + period,
                        deadline: begin + period,
                        period,
                        native_period: period,
                        kind: FrameKind::Animation,
                    },
                    &FOREGROUND,
                );
                scheduler.recycle(fired);
                dirty.drain_paint_only_into(&mut paint_ids);
                let _ = wake.take();
            });
            drop(registrations);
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
    bench_frame_registry_fire,
);

criterion_main!(benches);
