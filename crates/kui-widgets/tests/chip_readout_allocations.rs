//! Zero-allocation steady-frame proofs for `MT-22a` ([`Chip`], [`Led`],
//! [`ChipValue`], [`Readout`], [`ReadoutRow`], blocker, finish switch, and
//! `State::Refused` show/clear), counted by `kui-counters`' global allocator on
//! this thread.
//!
//! Positive controls: a planted `Box::new(7_u64)` counts `1` allocation, and
//! cold Frame 1 allocates `> 0`.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::anim::MotionMode;
use kui_core::cells::Local;
use kui_core::numeric::Fixed;
use kui_core::phase::{BUILD, Config, MEASURE, PAINT, PLACE, PROPS, Phases, StateId, TextConfig};
use kui_core::time::FrameInstant;
use kui_core::visits::Visits;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::{
    Chip, ChipValue, Component, Finish, InlineText, Led, Readout, ReadoutRow, Theme, Tone, Ui,
    refuse,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const THEME: Theme = kui_widgets::probe::THEME;
const MS: Duration = Duration::from_millis(1);
const FLASH: Duration = Duration::from_millis(240);

const LINK_WORDS: &[&str] = &["LIVE", "STALE", "RECONNECTING", "DOWN"];
const STATUS_WORDS: &[&str] = &["SENDING", "ACCEPTED", "REJECTED"];

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 128 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 128,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

fn step_frame(phases: &mut Phases, full: bool, at: Instant, delta: &mut FrameDelta) -> Visits {
    delta.reset();
    let before = phases.visits();
    let _ = phases.frame_sampled(full, at, delta);
    phases.visits().since(before)
}

fn inline24(s: &str) -> InlineText<24> {
    let mut t = InlineText::<24>::new();
    t.try_push_str(s).expect("fits InlineText<24>");
    t
}

kui_core::state! {
    struct AllocStatusDesk {
        link: Local<ChipValue>,
        led: Local<Tone>,
        finish: Local<Finish>,
        blocker: Local<Option<InlineText<24>>>,
        cost: Local<Fixed>,
        change: Local<Fixed>,
        change_tone: Local<Tone>,
        progress: Local<ChipValue>,
        refused: Local<Option<FrameInstant>>,
    }
}

#[derive(PartialEq)]
struct AllocStatusView {
    st: StateId<AllocStatusDesk>,
    head_style: StyleId,
    num_style: StyleId,
    chip_style: StyleId,
}

impl Component for AllocStatusView {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().gap(8.0).show(|ui| {
            ui.row().gap(6.0).show(|ui| {
                ui.add(
                    Chip::of(AllocStatusDesk::link(self.st), LINK_WORDS, self.chip_style).led(true),
                );
                ui.add(Led::of(AllocStatusDesk::led(self.st)));
            });
            ui.add(
                Readout::new(3, self.num_style)
                    .head("FINAL REVIEW", self.head_style)
                    .finish_of(AllocStatusDesk::finish(self.st))
                    .blocker_of(AllocStatusDesk::blocker(self.st))
                    .refused(AllocStatusDesk::refused(self.st), FLASH)
                    .row(
                        ReadoutRow::values(
                            "Est. Cost",
                            AllocStatusDesk::cost(self.st),
                            AllocStatusDesk::change(self.st),
                        )
                        .figure_chars(10)
                        .change_chars(8)
                        .change_tone(AllocStatusDesk::change_tone(self.st)),
                    )
                    .row(ReadoutRow::chip(
                        "Status",
                        Chip::of(
                            AllocStatusDesk::progress(self.st),
                            STATUS_WORDS,
                            self.chip_style,
                        )
                        .led(true),
                    )),
            );
        });
    }
}

fn verify_chip_and_led_zero_allocs(
    phases: &mut Phases,
    st: StateId<AllocStatusDesk>,
    now: &mut Instant,
    delta: &mut FrameDelta,
) {
    let shapes_before = phases.text().expect("text").shape_invocations();
    for (word, tone) in [
        (1, Tone::Warning),
        (2, Tone::Accent),
        (3, Tone::Negative),
        (0, Tone::Muted),
        (0, Tone::Plain),
    ] {
        *now += MS;
        let (allocs, v) = allocations(|| {
            phases.lease().update(st, |s, m| {
                s.link.set(m, ChipValue::new(word, tone));
            });
            step_frame(phases, false, *now, delta)
        });
        assert_eq!(allocs, 0, "chip flip ({word}, {tone:?}) must allocate 0");
        assert_eq!(v.lane(BUILD), 0);
        assert_eq!(v.lane(MEASURE), 0);
        assert_eq!(v.lane(PLACE), 0);
        assert_eq!(v.lane(PROPS), 0);
        assert_eq!(v.lane(PAINT), 1);
    }
    assert_eq!(
        phases.text().expect("text").shape_invocations(),
        shapes_before,
        "pre-shaped chip words must invoke 0 shapes on first paint"
    );

    for tone in Tone::ALL {
        *now += MS;
        let (allocs, v) = allocations(|| {
            phases.lease().update(st, |s, m| s.led.set(m, tone));
            step_frame(phases, false, *now, delta)
        });
        assert_eq!(allocs, 0, "led flip ({tone:?}) must allocate 0");
        assert_eq!(v.lane(BUILD), 0);
        assert_eq!(v.lane(MEASURE), 0);
        assert_eq!(v.lane(PLACE), 0);
        assert_eq!(v.lane(PROPS), 0);
    }
}

fn verify_readout_zero_allocs(
    phases: &mut Phases,
    st: StateId<AllocStatusDesk>,
    now: &mut Instant,
    delta: &mut FrameDelta,
) {
    for (cost_val, chg_val, tone) in [
        (453_120_i64, 240_i64, Tone::Positive),
        (451_875, -185, Tone::Negative),
        (459_999, 995, Tone::Positive),
    ] {
        *now += MS;
        let (allocs, v) = allocations(|| {
            phases.lease().update(st, |s, m| {
                s.cost.set(m, Fixed::new(cost_val, 2));
                s.change.set(m, Fixed::new(chg_val, 2));
                s.change_tone.set(m, tone);
            });
            step_frame(phases, false, *now, delta)
        });
        assert_eq!(allocs, 0, "readout numeric tick must allocate 0");
        assert_eq!(v.lane(BUILD), 0);
        assert_eq!(v.lane(MEASURE), 0);
        assert_eq!(v.lane(PLACE), 0);
        assert_eq!(v.lane(PROPS), 0);
        assert_eq!(v.lane(PAINT), 1);
    }

    for next in [Some(inline24("STORAGE FULL")), None] {
        *now += MS;
        let (allocs, v) = allocations(|| {
            phases.lease().update(st, |s, m| s.blocker.set(m, next));
            step_frame(phases, false, *now, delta)
        });
        assert_eq!(allocs, 0, "readout blocker toggle must allocate 0");
        assert_eq!(v.lane(BUILD), 0);
        assert_eq!(v.lane(MEASURE), 0);
        assert_eq!(v.lane(PLACE), 0);
        assert_eq!(v.lane(PAINT), 1);
    }

    for fin in [Finish::Negative, Finish::Neutral, Finish::Positive] {
        *now += MS;
        let (allocs, v) = allocations(|| {
            phases.lease().update(st, |s, m| s.finish.set(m, fin));
            step_frame(phases, false, *now, delta)
        });
        assert_eq!(allocs, 0, "readout finish flip must allocate 0");
        assert_eq!(v.lane(BUILD), 0);
        assert_eq!(v.lane(MEASURE), 0);
        assert_eq!(v.lane(PLACE), 0);
        assert_eq!(v.lane(PAINT), 1);
    }

    *now += MS;
    let fi = FrameInstant::from_input(*now);
    let (allocs_on, v_on) = allocations(|| {
        phases
            .lease()
            .update(st, |s, m| refuse(&mut s.refused, m, fi));
        step_frame(phases, false, *now, delta)
    });
    assert_eq!(allocs_on, 0, "readout refusal show must allocate 0");
    assert_eq!(v_on.lane(BUILD), 0);
    assert_eq!(v_on.lane(MEASURE), 0);
    assert_eq!(v_on.lane(PLACE), 0);
    assert_eq!(v_on.lane(PAINT), 1);

    let clear_at = *now + FLASH;
    let (allocs_off, v_off) = allocations(|| step_frame(phases, false, clear_at, delta));
    assert_eq!(allocs_off, 0, "readout refusal clear must allocate 0");
    assert_eq!(v_off.lane(BUILD), 0);
    assert_eq!(v_off.lane(MEASURE), 0);
    assert_eq!(v_off.lane(PLACE), 0);
    assert_eq!(v_off.lane(PAINT), 1);
}

#[test]
fn chip_led_and_readout_steady_updates_allocate_zero() {
    // Positive control 1: allocator counts a real heap allocation.
    let (boxed_allocs, boxed) = allocations(|| Box::new(7_u64));
    assert_eq!(boxed_allocs, 1, "counting allocator positive control");
    drop(boxed);

    let mut styles = DeclaredStyles::new();
    let head_style = styles.declare(&TextStyle::default().font_size(14.0));
    let num_style = styles.declare(&TextStyle::default().font_size(12.0).max_lines(1).numeric());
    let chip_style = styles.declare(&TextStyle::default().font_size(11.0));
    let cfg = Config {
        text: Some(TextConfig::new(library(), styles)),
        ..Config::default()
    };

    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(360, 260, 1.0);
    let themes = THEME.install(&mut unrooted.lease());
    let st = unrooted.lease().insert_state(|cx| AllocStatusDesk {
        link: cx.local(ChipValue::new(0, Tone::Positive)),
        led: cx.local(Tone::Positive),
        finish: cx.local(Finish::Positive),
        blocker: cx.local(None),
        cost: cx.local(Fixed::new(452_050, 2)),
        change: cx.local(Fixed::new(125, 2)),
        change_tone: cx.local(Tone::Positive),
        progress: cx.local(ChipValue::new(0, Tone::Warning)),
        refused: cx.local(None),
    });
    let mut phases = unrooted.root(themes.root(AllocStatusView {
        st,
        head_style,
        num_style,
        chip_style,
    }));
    phases.set_motion_mode(MotionMode::Off);

    let t0 = Instant::now();
    let mut delta = FrameDelta::with_capacity(CAP);

    // Positive control 2: cold mount frame allocates > 0.
    let (cold_allocs, _) = allocations(|| step_frame(&mut phases, true, t0, &mut delta));
    assert!(cold_allocs > 0, "cold mount frame must allocate > 0");

    // Warm the blocker text shape + FrameDelta buffers once before steady check.
    phases.lease().update(st, |s, m| {
        s.blocker.set(m, Some(inline24("STORAGE FULL")));
        s.progress.set(m, ChipValue::new(1, Tone::Positive));
    });
    let _ = step_frame(&mut phases, false, t0 + MS, &mut delta);
    phases.lease().update(st, |s, m| {
        s.blocker.set(m, None);
        s.progress.set(m, ChipValue::new(0, Tone::Warning));
    });
    let _ = step_frame(&mut phases, false, t0 + MS * 2, &mut delta);

    // Ensure numeric table has landed before asserting 0 allocs on unseen
    // ticks. The shared wait counts active ticks, so a numeric worker that
    // build load starves does not fail the test by wall clock (F-419).
    let mut tick = 3_u32;
    kui_text::testing::wait_for_numeric_worker(
        &library(),
        || {
            if phases.text().and_then(|t| t.numeric(num_style)).is_some() {
                return Some(());
            }
            let _ = step_frame(&mut phases, false, t0 + MS * tick, &mut delta);
            tick += 1;
            None
        },
        "numeric table must land for single-line numeric style",
    );
    let settle = tick.max(250);
    let _ = step_frame(&mut phases, false, t0 + MS * settle, &mut delta);

    let stats_before = phases.paint_stats();
    let mut now = t0 + MS * (settle + 10);
    verify_chip_and_led_zero_allocs(&mut phases, st, &mut now, &mut delta);
    verify_readout_zero_allocs(&mut phases, st, &mut now, &mut delta);

    let stats_after = phases.paint_stats();
    assert_eq!(
        stats_after.over_reserve - stats_before.over_reserve,
        0,
        "0 over_reserve on steady frames"
    );
    assert_eq!(
        stats_after.chunk_moves - stats_before.chunk_moves,
        0,
        "0 chunk_moves on steady frames"
    );
}
