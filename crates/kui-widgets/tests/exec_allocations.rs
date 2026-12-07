//! Zero-allocation steady-frame proofs for `MT-21` ([`ExecBay`], [`ExecPad`],
//! [`Hold`], [`Holds`], [`Button::staged`]/[`Button::blocked`], and
//! [`Toggle::blocked`]), counted by `kui-counters`' global allocator on this
//! thread.
//!
//! Positive controls: a planted `Box::new(7_u64)` counts `1` allocation, and
//! cold Frame 1 allocates `> 0`.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui_core::anim::MotionMode;
use kui_core::cells::Local;
use kui_core::layout::Flex;
use kui_core::phase::{
    Action, ActionCx, BUILD, Config, MEASURE, PAINT, PLACE, PROPS, Phases, Rd, StateId, TextConfig,
    lane,
};
use kui_core::time::FrameInstant;
use kui_core::visits::Visits;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextStyle};
use kui_widgets::exec::{ExecBay, ExecBayState, ExecPad, Hold, Holds, refuse};
use kui_widgets::{Button, Component, InlineText, Theme, Toggle, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const THEME: Theme = kui_widgets::probe::THEME;
const MS: Duration = Duration::from_millis(1);
const FLASH: Duration = Duration::from_millis(250);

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
    let before = phases.visits();
    let _ = phases.frame_sampled(full, at, delta);
    phases.visits().since(before)
}

fn inline12(s: &str) -> InlineText<12> {
    let mut t = InlineText::<12>::new();
    t.try_push_str(s).expect("fits InlineText<12>");
    t
}

kui_core::state! {
    struct AllocTicket {
        bay: ExecBayState,
        holds: Holds,
        buy_price: Local<InlineText<12>>,
        sell_price: Local<InlineText<12>>,
        staged: Local<bool>,
        blocked: Local<bool>,
        refused: Local<Option<FrameInstant>>,
        fires: Local<u32>,
    }
}

fn on_fire(cx: &mut ActionCx<'_>, st: StateId<AllocTicket>, (): (), _at: FrameInstant) {
    cx.update(st, |t, m| t.fires.edit(m, |n| *n += 1));
}

fn on_btn(t: &mut AllocTicket, m: &mut kui_core::phase::Marks) {
    t.fires.edit(m, |n| *n += 1);
}

#[inline(never)]
fn hold_at(t: &AllocTicket, slot: u32) -> &Local<Hold> {
    t.holds.at(slot)
}

#[derive(PartialEq)]
struct AllocView {
    st: StateId<AllocTicket>,
    l1: StyleId,
    l2: StyleId,
}

impl Component for AllocView {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let buy_hold = kui_core::phase::LensAt::new(self.st, hold_at, 0);
        let buy = ExecPad::positive()
            .line1("BUY", self.l1)
            .short("B")
            .line2_of(AllocTicket::buy_price(self.st), self.l2)
            .fixed_chars(8)
            .staged(AllocTicket::staged(self.st))
            .hold(buy_hold)
            .on_press(Action::new(self.st, (), on_fire));
        let sell_pad = ExecPad::negative()
            .line1("SELL", self.l1)
            .short("S")
            .line2_of(AllocTicket::sell_price(self.st), self.l2)
            .fixed_chars(8)
            .blocked(AllocTicket::blocked(self.st))
            .refused(AllocTicket::refused(self.st), FLASH)
            .on_press(Action::new(self.st, (), on_fire));
        ui.column(Flex::column().gap(8.0), |ui| {
            ui.add(
                ExecBay::new(AllocTicket::bay(self.st))
                    .pad(buy)
                    .pad(sell_pad),
            );
            ui.add(
                Button::labeled("SEND", self.l1, Action::on(self.st, on_btn))
                    .staged(AllocTicket::staged(self.st))
                    .blocked(AllocTicket::blocked(self.st)),
            );
            ui.add(
                Toggle::labeled(false, "LATCH", self.l1, Action::on(self.st, on_btn))
                    .blocked(AllocTicket::blocked(self.st)),
            );
        });
    }
}

#[test]
fn steady_price_stage_blocked_refused_and_hold_frames_allocate_zero() {
    // Positive control 1: Box counts 1 allocation.
    let (box_allocs, boxed) = allocations(|| Box::new(7_u64));
    assert_eq!(
        box_allocs, 1,
        "control: counting allocator must observe Box"
    );
    drop(boxed);

    let mut styles = DeclaredStyles::new();
    let l1 = styles.declare(&TextStyle::default().font_size(14.0));
    let l2 = styles.declare(&TextStyle::default().font_size(12.0));
    let config = Config {
        text: Some(TextConfig::new(library(), styles)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(300, 200, 1.0);
    let themes = THEME.install(&mut unrooted.lease());
    let st = unrooted.lease().insert_state(|cx| AllocTicket {
        bay: ExecBayState::new(cx),
        holds: Holds::new(cx, 2),
        buy_price: cx.local(inline12("101.25")),
        sell_price: cx.local(inline12("101.20")),
        staged: cx.local(false),
        blocked: cx.local(false),
        refused: cx.local(None),
        fires: cx.local(0),
    });
    let mut phases = unrooted.root(themes.root(AllocView { st, l1, l2 }));
    phases.lease().set_motion_mode(MotionMode::Off);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();

    // Positive control 2: cold frame allocates > 0.
    let (cold_allocs, _) = allocations(|| phases.frame_sampled(true, t0, &mut delta));
    assert!(cold_allocs > 0, "control: cold frame must allocate");

    // Pre-warm glyph cache with sample digits & states so steady ticks hit cache.
    for s in ["101.30", "101.35", "101.40"] {
        let _ = phases
            .lease()
            .update(st, |t, m| t.buy_price.set(m, inline12(s)));
        delta.reset();
        phases.frame_sampled(false, t0 + 16 * MS, &mut delta);
    }

    // 1. Warm price tick -> 0 allocs, 0 B/M/P/Props, 1 Paint, 0 over_reserve/chunk_moves.
    let (price_allocs, v_price) = allocations(|| {
        let _ = phases
            .lease()
            .update(st, |t, m| t.buy_price.set(m, inline12("101.35")));
        delta.reset();
        step_frame(&mut phases, false, t0 + 32 * MS, &mut delta)
    });
    assert_eq!(price_allocs, 0, "warm price tick must allocate 0");
    assert_eq!(v_price.lane(BUILD), 0);
    assert_eq!(v_price.lane(MEASURE), 0);
    assert_eq!(v_price.lane(PLACE), 0);
    assert_eq!(v_price.lane(PROPS), 0);
    assert_eq!(v_price.lane(PAINT), 1);
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);

    // 2. Warm stage flip -> 0 allocs, 0 B/M/P.
    let (stage_allocs, v_stage) = allocations(|| {
        let _ = phases.lease().update(st, |t, m| t.staged.set(m, true));
        delta.reset();
        step_frame(&mut phases, false, t0 + 48 * MS, &mut delta)
    });
    assert_eq!(stage_allocs, 0, "warm stage flip must allocate 0");
    assert_eq!(v_stage.lane(BUILD), 0);
    assert_eq!(v_stage.lane(MEASURE), 0);
    assert_eq!(v_stage.lane(PLACE), 0);
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);

    // 3. Warm blocked flip -> 0 allocs, 0 B/M/P.
    let (blk_allocs, v_blk) = allocations(|| {
        let _ = phases.lease().update(st, |t, m| t.blocked.set(m, true));
        delta.reset();
        step_frame(&mut phases, false, t0 + 64 * MS, &mut delta)
    });
    assert_eq!(blk_allocs, 0, "warm blocked flip must allocate 0");
    assert_eq!(v_blk.lane(BUILD), 0);
    assert_eq!(v_blk.lane(MEASURE), 0);
    assert_eq!(v_blk.lane(PLACE), 0);
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);

    // 4. Warm refusal show + wake-driven clear -> 0 allocs, 0 B/M/P, 1 Paint on + 1 Paint off.
    let t_ref = t0 + 80 * MS;
    let (ref_on_allocs, v_ref_on) = allocations(|| {
        let _ = phases.lease().update(st, |t, m| {
            refuse(&mut t.refused, m, FrameInstant::from_input(t_ref))
        });
        delta.reset();
        step_frame(&mut phases, false, t_ref, &mut delta)
    });
    assert_eq!(ref_on_allocs, 0, "warm refusal show must allocate 0");
    assert_eq!(v_ref_on.lane(BUILD), 0);
    assert_eq!(v_ref_on.lane(MEASURE), 0);
    assert_eq!(v_ref_on.lane(PLACE), 0);
    assert_eq!(v_ref_on.lane(PAINT), 1);
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);

    let (ref_off_allocs, v_ref_off) = allocations(|| {
        delta.reset();
        step_frame(&mut phases, false, t_ref + FLASH, &mut delta)
    });
    assert_eq!(ref_off_allocs, 0, "warm refusal wake clear must allocate 0");
    assert_eq!(v_ref_off.lane(BUILD), 0);
    assert_eq!(v_ref_off.lane(MEASURE), 0);
    assert_eq!(v_ref_off.lane(PLACE), 0);
    assert_eq!(v_ref_off.lane(PAINT), 1);

    // 5. Warm hold progress frames -> 0 allocs, 0 B/M/P, 0 over_reserve/chunk_moves.
    let t_hold = t_ref + FLASH + 16 * MS;
    let (hold_allocs, ()) = allocations(|| {
        let _ = phases.lease().update(st, |t, m| {
            t.holds
                .set(m, 0, Hold::active(FrameInstant::from_input(t_hold), 400));
        });
        for dt in [0_u32, 100, 200, 300, 400] {
            delta.reset();
            let v = step_frame(&mut phases, false, t_hold + dt * MS, &mut delta);
            assert_eq!(v.lane(BUILD), 0);
            assert_eq!(v.lane(MEASURE), 0);
            assert_eq!(v.lane(PLACE), 0);
            assert_eq!(phases.paint_stats().over_reserve, 0);
            assert_eq!(phases.paint_stats().chunk_moves, 0);
        }
    });
    assert_eq!(hold_allocs, 0, "warm hold progress frames must allocate 0");
}
