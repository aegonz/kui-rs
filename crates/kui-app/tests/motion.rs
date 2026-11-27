//! Motion in a kui-core window (`F-414b`): every frame samples its
//! animations at its planned present time and stamps its delta with it, so
//! an ease and a palette fade play a step every refresh, a loop steps on
//! perceptible change only, the overlay band plays at the frames' time and
//! is fenced on every composite's submission, a covered window does no work,
//! and an idle one builds nothing and wakes for nothing.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use kui_app::testing::{CompositeHarness, Env, Harness, Step};
use kui_app::{RESYNC_ASKS, Viewport};
use kui_core::anim::{Activity, Curve, LoopSpec, LoopWave, PerceptualQuantum};
use kui_core::input::{Event, Handled};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{Body, Config, EventCx, PROPS, PropsCx, Rd, lane};
use kui_core::slots::At;
use kui_host::event::WindowEvent;
use kui_records::{
    EmitterBlend, EmitterCurve, EmitterRec, PaletteEntry, RingSpec, RowIndex, RowKind, RowLocal,
};
use kui_types::Color;

/// The channel a probe's ease runs on.
const EASE: u16 = 0;
/// The channel a probe's loop runs on.
const LOOP: u16 = 2;
/// The overlay band's palette slot.
const FX_SLOT: u16 = 3;
/// One 8-bit opacity step.
const STEP: f32 = 1.0 / 255.0;

/// A node whose Props writes its ease to its first row's translation and
/// its loop to its second row's opacity, keeping what it sampled.
#[derive(Default)]
struct Probe {
    /// Each Props run with a live ease: its sample time and the value.
    eases: Vec<(Option<std::time::Instant>, f32)>,
    /// The loop's value, as last written.
    looped: Option<f32>,
}

impl Body for Probe {
    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let parent = cx
            .origin_row()
            .and_then(|row| RowIndex::new(row.index()).ok());
        if let Some(value) = cx.anim_value(EASE) {
            self.eases.push((cx.sample_time(), value));
            if let Some(row) = cx.row(0) {
                let local = RowLocal::new(parent, RowKind::Affine).with_translation(value, 0.0);
                cx.delta().write_row(row, local);
            }
        }
        if let Some(value) = cx.loop_value(LOOP) {
            self.looped = Some(value);
            if let Some(row) = cx.row(1) {
                let mut local = RowLocal::new(parent, RowKind::Affine);
                local.opacity = value;
                cx.delta().write_row(row, local);
            }
        }
    }
}

struct Root;

impl Body for Root {}

fn probe_spec() -> MountSpec {
    MountSpec {
        rows: 2,
        ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: true,
        })
    }
}

/// A window of `env` holding `count` probes under its root.
fn probes(env: Env, count: usize) -> (Harness, Vec<NodeId>) {
    let mut nodes = Vec::with_capacity(count);
    let harness = Harness::with_root(env, Config::default(), |cx| {
        let root = cx.root();
        for _ in 0..count {
            let node = cx
                .mount(Some(root), At::End, probe_spec(), Probe::default())
                .expect("the probe mounts");
            nodes.push(node);
        }
        Root
    });
    (harness, nodes)
}

fn probe(harness: &Harness, node: NodeId) -> &Probe {
    harness.body::<Probe>(node).expect("a probe")
}

/// A 64 × 64 window at scale 1.
fn small(env: Env) -> Env {
    env.with_viewport(Viewport {
        width: 64,
        height: 64,
        scale: 1.0,
    })
    .with_max_drawable_px(Some((64, 64)))
}

/// A slow loop: 0.10 of opacity in a second, about 26 steps of 1/255.
const fn slow_loop() -> LoopSpec {
    LoopSpec::new(
        LoopWave::Cosine {
            from: 0.50,
            to: 0.60,
        },
        Duration::from_secs(2),
        PerceptualQuantum::Color8Bit,
    )
}

/// A fast loop: over 5 steps of 1/255 a refresh on its slopes.
const fn fast_loop() -> LoopSpec {
    LoopSpec::new(
        LoopWave::Cosine { from: 0.0, to: 1.0 },
        Duration::from_millis(500),
        PerceptualQuantum::Color8Bit,
    )
}

/// The window is idle: nothing builds, presents or stays armed.
fn assert_idle(harness: &mut Harness) {
    let _ = harness.steps(3);
    let idle = harness.steps(16);
    assert_eq!(
        (idle.builds, idle.frames),
        (0, 0),
        "an idle window builds nothing"
    );
    assert!(!harness.link_running(), "an idle window stops its link");
    assert_eq!(harness.armed(), None, "an idle window arms no wake");
}

/// An ease plays one step a refresh, each frame sampled at its planned
/// present time (a refresh after its clock sample), from its first step to
/// its exact end; then the window is idle. An unsampled frame snaps it to its
/// end in one frame.
#[test]
fn an_ease_plays_a_step_every_refresh_at_the_frames_planned_present_time() {
    let (mut harness, nodes) = probes(Env::PANEL, 1);
    let node = nodes[0];
    let period = harness.env().period;
    harness.edit(|lease| {
        assert!(lease.retarget_track(
            node,
            EASE,
            Activity::Decorative,
            0.0,
            120.0,
            period * 12,
            Curve::Linear,
        ));
    });
    let mut targets = Vec::new();
    while targets.len() < 30 {
        let step = harness.step();
        if step.builds == 0 {
            break;
        }
        assert_eq!(step.frames, 1, "one frame a refresh while the ease plays");
        let target = harness.core().planned_target();
        assert!(target > harness.now(), "a frame samples ahead of its clock");
        targets.push(target);
    }
    let eases = &probe(&harness, node).eases;
    assert!(
        eases.len() >= 11,
        "the ease plays a step a frame, not one jump: {eases:?}"
    );
    for (at, (sampled, _)) in targets.iter().zip(eases) {
        assert_eq!(
            *sampled,
            Some(*at),
            "each step sampled at its frame's target"
        );
    }
    assert!(
        eases.windows(2).all(|pair| pair[1].1 > pair[0].1),
        "each step moves on: {eases:?}"
    );
    let between = eases
        .iter()
        .filter(|(_, value)| *value > 0.0 && *value < 120.0)
        .count();
    assert!(between >= 10, "the ease shows its steps: {eases:?}");
    assert_eq!(eases.last().map(|(_, value)| *value), Some(120.0));
    assert_idle(&mut harness);
}

/// A palette cross-fade writes its slot every refresh, each write stamped
/// with a later planned present time, rising to its exact target; then the
/// window is idle.
#[test]
fn a_palette_fade_writes_a_step_every_refresh_and_ends_on_its_target() {
    const SLOT: u16 = 7;
    let (from, to) = (Color::rgb(0, 0, 0), Color::rgb(255, 255, 255));
    let writes: Arc<Mutex<Vec<(u64, f32)>>> = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&writes);
    let mut harness = Harness::tapped_with_root(
        Env::PANEL,
        Config::default(),
        |cx| {
            cx.set_palette(SLOT, &[PaletteEntry::from_color(from)])
                .expect("the slot is in range");
            Root
        },
        move |delta| {
            for write in delta.palette_writes() {
                let slot = u32::from(SLOT);
                if (write.first..write.first + write.count).contains(&slot) {
                    let entry = delta.palette_entries(write)[(slot - write.first) as usize];
                    let mut log = log.lock().expect("the tap's log");
                    log.push((delta.target.host_ns, entry.rgba[0]));
                }
            }
        },
    );
    writes.lock().expect("the log").clear();
    let period = harness.env().period;
    harness.edit(|lease| {
        lease
            .fade_palette(
                SLOT,
                &[PaletteEntry::from_color(to)],
                period * 12,
                Curve::Linear,
            )
            .expect("the slot is in range");
    });
    let fade = harness.steps(20);
    let writes = writes.lock().expect("the log").clone();
    assert!(
        writes.len() >= 11,
        "the fade writes a step a frame, not one jump: {writes:?}"
    );
    assert_eq!(fade.frames, writes.len() as u64, "each step presents");
    assert!(writes.iter().all(|(host_ns, _)| *host_ns != 0));
    assert!(
        writes
            .windows(2)
            .all(|pair| pair[1].0 > pair[0].0 && pair[1].1 > pair[0].1),
        "each step later and lighter: {writes:?}"
    );
    let target = PaletteEntry::from_color(to).rgba[0];
    let between = writes
        .iter()
        .filter(|(_, red)| *red > 0.0 && *red < target)
        .count();
    assert!(between >= 10, "the fade shows its steps: {writes:?}");
    assert_eq!(writes.last().map(|(_, red)| *red), Some(target));
    assert_idle(&mut harness);
}

/// A slow loop presents only its perceptible changes, each the full-rate
/// value at its frame's planned time, and builds no frame that shows nothing
/// (a wake a lead before its step, between two refreshes, would build one
/// that presents a refresh early); a fast one presents every refresh; Low
/// Power Mode changes neither; a cancelled loop leaves the window idle.
#[test]
fn a_slow_loop_presents_its_steps_only_and_a_fast_one_every_refresh() {
    for low_power in [false, true] {
        let (mut harness, nodes) = probes(Env::PANEL.with_low_power(low_power), 1);
        let node = nodes[0];
        let t0 = harness.now();
        harness.edit(|lease| assert!(lease.register_loop(node, LOOP, t0, slow_loop())));
        let mut last: Option<f32> = None;
        let (mut shown, mut builds) = (0, 0);
        for _ in 0..120 {
            let step = harness.step();
            builds += step.builds;
            if step.frames == 0 {
                continue;
            }
            shown += 1;
            let value = probe(&harness, node).looped.expect("the loop ran");
            let at = harness.core().planned_target() - t0;
            assert_eq!(
                value.to_bits(),
                slow_loop().sample_quantized(at, 2.0).to_bits(),
                "the full-rate value at the frame's time"
            );
            if let Some(prev) = last {
                assert!(
                    (value - prev).abs() >= STEP - 1e-5,
                    "a frame shows a perceptible step: {prev} -> {value}"
                );
            }
            last = Some(value);
        }
        assert!(
            (15..=40).contains(&shown),
            "a slow loop presents about 26 steps in a second, not 120 (low power {low_power}): {shown}"
        );
        assert_eq!(builds, shown, "every frame it builds shows a step");

        let period = harness.env().period;
        harness.edit(|lease| {
            assert!(lease.cancel_animation(node, LOOP));
            let origin = t0 + period * 120 - Duration::from_millis(40);
            assert!(lease.register_loop(node, LOOP, origin, fast_loop()));
        });
        let _ = harness.step();
        let fast = harness.steps(20);
        assert_eq!(
            fast.frames, 20,
            "a fast loop presents every refresh (low power {low_power})"
        );
        harness.edit(|lease| assert!(lease.cancel_animation(node, LOOP)));
        assert_idle(&mut harness);
    }
}

/// A frame drawn for something else (another node's ease, every refresh)
/// shows the loop's full-rate value at that frame's planned time: the
/// loop steps with the frames drawn anyway, never on a cadence of its own.
#[test]
fn a_loop_shows_its_full_rate_value_on_every_frame_drawn_anyway() {
    let (mut harness, nodes) = probes(Env::PANEL, 2);
    let (looping, easing) = (nodes[0], nodes[1]);
    let t0 = harness.now();
    let period = harness.env().period;
    harness.edit(|lease| {
        assert!(lease.register_loop(looping, LOOP, t0, slow_loop()));
        assert!(lease.retarget_track(
            easing,
            EASE,
            Activity::Essential,
            0.0,
            1000.0,
            period * 60,
            Curve::Linear,
        ));
    });
    for refresh in 0..50 {
        let step = harness.step();
        assert_eq!(step.frames, 1, "the ease draws every refresh ({refresh})");
        let at = harness.core().planned_target() - t0;
        assert_eq!(
            probe(&harness, looping).looped.map(f32::to_bits),
            Some(slow_loop().sample_quantized(at, 2.0).to_bits()),
            "frame {refresh} shows the loop at its time"
        );
    }
}

/// A wake reads no device flag. Only a built frame reads the lost flag,
/// once; the loop's wakes read the flag the frame kept.
#[test]
fn only_a_built_frame_reads_the_devices_lost_flag() {
    let (mut harness, nodes) = probes(small(Env::PANEL).with_pixels(), 1);
    let node = nodes[0];
    let t0 = harness.now();
    harness.edit(|lease| assert!(lease.register_loop(node, LOOP, t0, slow_loop())));
    let reads = |harness: &Harness| {
        harness
            .core()
            .drawing()
            .expect("the window draws")
            .lost_reads()
    };
    let before = reads(&harness);
    let run = harness.steps(120);
    assert!(run.builds > 10, "the loop builds its steps: {run:?}");
    assert!(run.builds < 60, "and waits between them: {run:?}");
    assert_eq!(
        reads(&harness) - before,
        run.builds,
        "one read a build, none a wake"
    );
}

/// Past its resync asks a window stops asking, a live loop or not, a
/// stepped loop or an opaque one (due at every frame): its frames would
/// each overflow again.
#[test]
fn a_window_past_its_resync_asks_stops_asking_with_a_loop_live() {
    for opaque in [false, true] {
        let (mut harness, nodes) = probes(small(Env::PANEL).with_pixels(), 1);
        let node = nodes[0];
        let t0 = harness.now();
        harness.edit(|lease| {
            let live = if opaque {
                lease.register_ambient(node, LOOP, t0)
            } else {
                lease.register_loop(node, LOOP, t0, fast_loop())
            };
            assert!(live);
        });
        let _ = harness.steps(2);
        harness.core_mut().ask_full();
        harness.core_mut().plant_overflows(u32::MAX);
        let capped = harness.steps(12);
        assert_eq!(
            capped.builds,
            1 + u64::from(RESYNC_ASKS),
            "opaque {opaque}: the asks end after {RESYNC_ASKS}: {capped:?}"
        );
        let after = harness.steps(12);
        assert_eq!(
            (after.builds, after.frames),
            (0, 0),
            "opaque {opaque}: past the cap"
        );
        // A larger screen reallocates the target: past the cap its redraw
        // waits for input too, as its frames would overflow.
        harness.send(WindowEvent::DisplayChanged {
            display: kui_frame::PaceDisplay {
                id: 2,
                period_ns: 8_333_333,
                kind: kui_frame::RefreshKind::Adaptive,
            },
            max_drawable_px: Some((128, 128)),
        });
        let moved = harness.steps(12);
        assert!(
            moved.builds <= 1,
            "opaque {opaque}: a reallocated target past the cap: {moved:?}"
        );
    }
}

/// Past its resync asks a window asks for no frame, a loop live or not, but
/// the input's next deadline still wakes it: a press held under a
/// `GESTURES` node keeps its long press's deadline armed, its frame fires
/// it, and the window is quiet after. A lost device takes the same branch;
/// the harness has no device-loss seam, so the cap stands in for it.
#[test]
fn past_its_resync_asks_a_held_press_keeps_its_long_press_deadline() {
    let (mut harness, nodes) = probes(small(Env::PANEL).with_pixels(), 1);
    let (root, node) = (harness.root(), nodes[0]);
    let t0 = harness.now();
    harness.edit(|lease| {
        lease
            .set_flags(root, NodeFlags::POINTER | NodeFlags::GESTURES)
            .expect("the root's flags");
        assert!(lease.register_loop(node, LOOP, t0, fast_loop()));
    });
    let _ = harness.steps(2);
    harness.core_mut().ask_full();
    harness.core_mut().plant_overflows(u32::MAX);
    let capped = harness.steps(12);
    assert_eq!(capped.builds, 1 + u64::from(RESYNC_ASKS), "{capped:?}");
    harness.pointer_button(true, 10.0, 10.0);
    let _ = harness.steps(2);
    let deadline = harness
        .core()
        .phases()
        .next_deadline()
        .expect("the long press's timer");
    assert_eq!(
        harness.armed(),
        Some(deadline),
        "the long press's deadline stays armed"
    );
    let builds = harness.core().builds();
    let _ = harness.run_until(deadline + Duration::from_millis(20));
    assert!(
        harness.core().builds() > builds,
        "its frame runs at the deadline"
    );
    assert_eq!(
        harness.core().phases().next_deadline(),
        None,
        "and fires the long press"
    );
    let quiet = harness.steps(12);
    assert_eq!(quiet.builds, 0, "then nothing builds: {quiet:?}");
}

fn ring(life_ms: u16) -> EmitterRec {
    EmitterRec::ring(RingSpec {
        anchor: [32.0, 32.0],
        from_r: 4.0,
        to_r: 26.0,
        width: [4.0, 4.0],
        ease: EmitterCurve::Linear,
        fade: EmitterCurve::Linear,
        palette_slot: FX_SLOT,
        blend: EmitterBlend::Over,
        start_ns: 0,
        life_ms,
        row: RowIndex::ZERO,
    })
}

/// A band loop that moves half a pixel and 8 alpha steps a cycle: about 2
/// perceptible steps a second.
fn slow_ring() -> EmitterRec {
    EmitterRec::ring(RingSpec {
        to_r: 4.5,
        ..ring_spec()
    })
    .with_alpha(8)
    .looping()
    .with_ambient_period_s(4.0)
}

fn ring_spec() -> RingSpec {
    RingSpec {
        anchor: [32.0, 32.0],
        from_r: 4.0,
        to_r: 26.0,
        width: [4.0, 4.0],
        ease: EmitterCurve::Linear,
        fade: EmitterCurve::Linear,
        palette_slot: FX_SLOT,
        blend: EmitterBlend::Over,
        start_ns: 0,
        life_ms: 0,
        row: RowIndex::ZERO,
    }
}

fn band_window() -> CompositeHarness {
    band_window_with(Root)
}

/// [`band_window`] with `root` as its root's body.
fn band_window_with<B: Body>(root: B) -> CompositeHarness {
    CompositeHarness::with_root(
        small(Env::PANEL).with_background(Color::rgb(16, 20, 28)),
        Config::default(),
        move |cx| {
            cx.set_palette(
                FX_SLOT,
                &[PaletteEntry::from_color(Color::rgb(255, 190, 40))],
            )
            .expect("the slot is in range");
            root
        },
    )
}

/// A root that takes the pointer and, on each move, asks for a Props pass
/// that writes nothing: phase work whose frame shows no change.
struct Marker;

impl Body for Marker {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if matches!(event, Event::Move { .. }) {
            let node = cx.node();
            cx.lease().dirty(node, LaneBits::from_bits(1 << PROPS));
        }
        Handled::No
    }
}

fn retained_passes(harness: &CompositeHarness) -> u64 {
    harness
        .core()
        .drawing()
        .expect("the window draws")
        .renderer()
        .counters()
        .frames
}

/// A band one-shot draws a step every refresh at the frames' time, with no
/// Props run and no retained pass, each composite's submission fenced; at
/// its end one composite restores the picture, and the window is idle.
#[test]
fn a_band_one_shot_plays_every_refresh_is_fenced_and_leaves_nothing_behind() {
    let mut harness = band_window();
    let baseline = harness.composited_pixels();
    let root = harness.root();
    let (passes, fenced) = (retained_passes(&harness), harness.core().band_submissions());
    harness.edit(|lease| assert!(lease.band().play(root, 0, ring(40))));
    let mut last = baseline.clone();
    for tick in 0..4 {
        let step = harness.step();
        assert_eq!(step.frames, 1, "the ring draws every refresh ({tick})");
        if tick > 0 {
            assert_eq!(step.visits.lane(PROPS), 0, "a band step runs no Props");
        }
        let pixels = harness.composited_pixels();
        assert_ne!(pixels, last, "the ring moves on ({tick})");
        last = pixels;
    }
    assert!(
        harness.core().band_submissions() - fenced >= 4,
        "each composite that drew the band is fenced"
    );
    let mut cleared = false;
    for _ in 0..4 {
        let _ = harness.step();
        if harness.core().phases().band_stats().live_emitters == 0
            && harness.composited_pixels() == baseline
        {
            cleared = true;
            break;
        }
    }
    assert!(cleared, "the ended ring is erased");
    assert_eq!(
        retained_passes(&harness),
        passes,
        "the band draws no retained pass"
    );
    let _ = harness.steps(3);
    let idle = harness.steps(16);
    assert_eq!(
        (idle.builds, idle.frames),
        (0, 0),
        "an idle window builds nothing"
    );
    assert!(!harness.link_running());
    assert_eq!(harness.armed(), None);
    let upload = harness
        .core()
        .drawing()
        .expect("the window draws")
        .renderer()
        .counters()
        .upload;
    assert_eq!(upload.unnoted_band_waits, 0, "every composite was noted");
}

/// Input between a slow band loop's steps builds frames that present
/// nothing: the band draws on an empty delta only when its emitter is due,
/// so the moves add no present to the loop's own steps. That holds when a
/// pointer handler leaves phase work whose pass writes nothing, too: the
/// band asks for its frame on its own demand, not on other work's.
#[test]
fn clean_input_frames_between_a_slow_band_loops_steps_present_nothing() {
    for marking in [false, true] {
        let mut harness = if marking {
            band_window_with(Marker)
        } else {
            band_window()
        };
        let root = harness.root();
        harness.edit(|lease| {
            if marking {
                lease
                    .set_flags(root, NodeFlags::POINTER)
                    .expect("the root's flags");
            }
            assert!(lease.band().play(root, 0, slow_ring()));
        });
        let alone = harness.steps(120);
        let mut moved = Step::default();
        for tick in 0..120_u8 {
            harness.pointer_move(8.0 + f32::from(tick % 4), 8.0);
            moved.add(harness.step());
        }
        assert!(
            moved.builds > moved.frames + 60,
            "marking {marking}: the moves build frames: {moved:?}"
        );
        if marking {
            assert!(
                moved.visits.lane(PROPS) >= 60,
                "the handler's Props passes ran: {moved:?}"
            );
        }
        assert!(
            moved.frames <= alone.frames + 1,
            "marking {marking}: only the loop's steps present: {moved:?}, alone {alone:?}"
        );
    }
}

/// A slow band loop presents its few perceptible steps, a fast one every
/// refresh. A covered window stops it whole: its core knows the
/// cover, refuses a band one-shot and builds nothing; uncovered, the loop
/// plays again from the first refresh.
#[test]
fn a_band_loop_steps_on_perceptible_change_and_a_covered_window_stops_it() {
    let mut harness = band_window();
    let root = harness.root();
    harness.edit(|lease| assert!(lease.band().play(root, 0, slow_ring())));
    let slow = harness.steps(120);
    assert!(
        (1..=8).contains(&slow.frames),
        "a slow loop presents its steps only, not 120: {slow:?}"
    );
    assert_eq!(
        slow.builds, slow.frames,
        "every frame it builds shows a step"
    );

    harness.edit(|lease| {
        assert!(lease.band().retire(root, 0));
        assert!(lease.band().play(root, 0, ring(0).looping()));
    });
    let _ = harness.step();
    let fast = harness.steps(24);
    assert_eq!(fast.frames, 24, "a fast loop presents every refresh");

    harness.send(WindowEvent::Occluded { occluded: true });
    let _ = harness.step();
    assert!(harness.activity().occluded);
    assert!(
        harness.core().phases().is_occluded(),
        "the core knows the cover"
    );
    assert!(
        !harness.core_mut().lease().band().play(root, 1, ring(200)),
        "a covered band refuses a one-shot"
    );
    let covered = harness.steps(16);
    assert_eq!(
        (covered.builds, covered.frames),
        (0, 0),
        "a covered window builds nothing"
    );
    assert!(!harness.link_running());
    assert_eq!(harness.armed(), None);

    harness.send(WindowEvent::Occluded { occluded: false });
    assert_eq!(harness.step().frames, 1, "uncovered, it draws at once");
    assert!(!harness.core().phases().is_occluded());
    assert_eq!(harness.steps(8).frames, 8, "and the loop plays on");
}
