//! Per-node loop counts and scoped `sync_loop_visibility` /
//! `sync_loop_visibility_after_props` tests (F-631): exact count upkeep on
//! registration, replacement, cancel, retire and unmount; scoped scroll, move,
//! clip-resize and single-registration walks; walk-budget fallback preserving
//! prior flips; and a seeded random differential test against the whole sync.

use std::time::{Duration, Instant};

use kui_records::{
    BurstSpec, DeltaCapacity, EmitterBlend, EmitterCurve, EmitterRec, EmitterShape, RowIndex,
    RowKind, RowLocal,
};

use super::*;
use crate::anim::{Activity, Curve, LoopSpec, LoopWave, PerceptualQuantum};

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 128,
    edits: 512,
    ids: 512,
};

const FRAME_DT: Duration = Duration::from_millis(16);

fn test_loop_spec() -> LoopSpec {
    LoopSpec::new(
        LoopWave::Triangle { from: 0.0, to: 1.0 },
        Duration::from_hours(1),
        PerceptualQuantum::Custom(0.5),
    )
}

fn band_emitter(looping: bool, seed: u32, anchor_x: f32) -> EmitterRec {
    let rec = EmitterRec::burst(BurstSpec {
        anchor: [anchor_x, 12.0],
        count: 2,
        speed: [10.0, 20.0],
        cone: [0.0, std::f32::consts::TAU],
        gravity: 0.0,
        drag: 1.0,
        size: [2.0, 1.0],
        fade: EmitterCurve::Linear,
        seed,
        palette_slot: 1,
        blend: EmitterBlend::Add,
        shape: EmitterShape::Spark,
        start_ns: 0,
        life_ms: if looping { 0 } else { 200 },
        row: RowIndex::ZERO,
    });
    if looping { rec.looping() } else { rec }
}

/// Configurable container: optional clip (`child_row`), optional hide gate,
/// configurable size, child placement offset `(cx, cy)`, and scroll offset `scroll_y`.
struct FlexBox {
    w: f32,
    h: f32,
    cx: f32,
    cy: f32,
    scroll_y: f32,
    show: bool,
    clip: bool,
}

impl FlexBox {
    const fn new(w: f32, h: f32, clip: bool) -> Self {
        Self {
            w,
            h,
            cx: 0.0,
            cy: 0.0,
            scroll_y: 0.0,
            show: true,
            clip,
        }
    }
}

impl Body for FlexBox {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if self.show {
            let mut child = cx.first_child();
            while let Some(id) = child {
                let _ = cx.measure(id, Constraints::loose(Size::new(self.w, self.h)));
                child = cx.next_sibling(id);
            }
        }
        Size::new(self.w, self.h)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if !self.show {
            return;
        }
        let mut child = cx.first_child();
        let mut y = self.cy;
        while let Some(id) = child {
            cx.place(id, self.cx, y);
            y += 20.0;
            child = cx.next_sibling(id);
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        if self.clip {
            cx.set_child_offset(0.0, -self.scroll_y);
            if let Some(row) = cx.row(0) {
                let mut local =
                    RowLocal::new(None, RowKind::Scroll).with_translation(0.0, -self.scroll_y);
                local.params = [0.0, 0.0, self.w, self.h];
                cx.delta().write_row(row, local);
            }
        }
    }
}

/// Action executed by [`LoopLeaf::props`] on the next Props pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PropsBandOp {
    None,
    PlayLoop(u8, u32),
    Retire(u8),
}

/// Leaf without `NodeFlags::PAINTS` (proving `layout.moved`, not `paint_moved`,
/// scopes loops). Records last sampled `loop_value(0)` and `ambient_phase(1)`.
struct LoopLeaf {
    w: f32,
    h: f32,
    last_loop: Option<f32>,
    last_phase: Option<f32>,
    props_op: PropsBandOp,
}

impl LoopLeaf {
    const fn new() -> Self {
        Self {
            w: 16.0,
            h: 16.0,
            last_loop: None,
            last_phase: None,
            props_op: PropsBandOp::None,
        }
    }
}

impl Body for LoopLeaf {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(self.w, self.h)
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        self.last_loop = cx.loop_value(0);
        self.last_phase = cx.ambient_phase(1, Duration::from_secs(1));
        match std::mem::replace(&mut self.props_op, PropsBandOp::None) {
            PropsBandOp::None => {}
            PropsBandOp::PlayLoop(slot, seed) => {
                let _ = cx.play_band(slot, band_emitter(true, seed, 8.0));
            }
            PropsBandOp::Retire(slot) => {
                let _ = cx.retire_band(slot);
            }
        }
    }
}

fn clip_spec() -> MountSpec {
    MountSpec {
        rows: 1,
        ..MountSpec::new(NodeKind::new(2))
            .segment(SegmentSpec {
                overlay: false,
                root: true,
            })
            .child_row(0)
    }
}

fn plain_spec() -> MountSpec {
    MountSpec::new(NodeKind::new(1))
}

fn leaf_spec(paints: bool) -> MountSpec {
    let base = MountSpec::new(NodeKind::new(3));
    if paints {
        base.segment(SegmentSpec {
            overlay: false,
            root: true,
        })
    } else {
        base
    }
}

fn step_frame(phases: &mut Phases, at: Instant, full: bool) -> FrameDelta {
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame_sampled(full, at, &mut delta);
    delta
}

struct LoopScene {
    port_a: NodeId,
    port_b: NodeId,
    loop_in_a: NodeId,
    band_in_a: NodeId,
    mover: NodeId,
    moved_leaf: NodeId,
    extra_leaf: NodeId,
}

fn mount_loop_scene(phases: &mut Phases, t0: Instant) -> LoopScene {
    let mut lease = phases.lease();
    let root = lease.root();
    let port_a = lease
        .mount(
            Some(root),
            At::End,
            clip_spec(),
            FlexBox::new(100.0, 60.0, true),
        )
        .unwrap();
    let loop_in_a = lease
        .mount(Some(port_a), At::End, leaf_spec(false), LoopLeaf::new())
        .unwrap();
    let band_in_a = lease
        .mount(Some(port_a), At::End, leaf_spec(false), LoopLeaf::new())
        .unwrap();
    let port_b = lease
        .mount(
            Some(root),
            At::End,
            clip_spec(),
            FlexBox::new(100.0, 60.0, true),
        )
        .unwrap();
    for _ in 0..8 {
        lease
            .mount(Some(port_b), At::End, leaf_spec(false), LoopLeaf::new())
            .unwrap();
    }
    let mover = lease
        .mount(
            Some(root),
            At::End,
            plain_spec(),
            FlexBox::new(100.0, 60.0, false),
        )
        .unwrap();
    // No NodeFlags::PAINTS: its move is listed in layout.moved, not paint_moved.
    let moved_leaf = lease
        .mount(Some(mover), At::End, leaf_spec(false), LoopLeaf::new())
        .unwrap();
    let group = lease
        .mount(
            Some(root),
            At::End,
            plain_spec(),
            FlexBox::new(200.0, 200.0, false),
        )
        .unwrap();
    let mut extra_leaf = root;
    for i in 0..32u32 {
        let leaf = lease
            .mount(Some(group), At::End, leaf_spec(false), LoopLeaf::new())
            .unwrap();
        assert!(lease.register_loop(leaf, 0, t0, test_loop_spec()));
        if i == 0 {
            extra_leaf = leaf;
        }
    }
    assert!(lease.register_loop(loop_in_a, 0, t0, test_loop_spec()));
    assert!(lease.band().play(band_in_a, 0, band_emitter(true, 1, 10.0)));
    assert!(lease.register_loop(moved_leaf, 0, t0, test_loop_spec()));
    LoopScene {
        port_a,
        port_b,
        loop_in_a,
        band_in_a,
        mover,
        moved_leaf,
        extra_leaf,
    }
}

#[test]
fn scoped_loop_visibility_handles_scroll_move_clip_resize_and_registration() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(400, 300, 1.0);
    let t0 = Instant::now();
    let LoopScene {
        port_a,
        port_b,
        loop_in_a,
        band_in_a,
        mover,
        moved_leaf,
        extra_leaf,
    } = mount_loop_scene(&mut phases, t0);

    let mut t = t0;
    let _ = step_frame(&mut phases, t, true);

    // 1. Scroll unrelated port_b: 0 climbs, 0 walks, 0 whole syncs.
    let before = phases.loop_vis_stats();
    {
        let mut lease = phases.lease();
        lease.body_mut::<FlexBox>(port_b).unwrap().scroll_y = 15.0;
        lease.dirty(port_b, LaneBits::from_bits(1 << PROPS));
    }
    t += FRAME_DT;
    let _ = step_frame(&mut phases, t, false);
    assert_eq!(
        phases.loop_vis_stats(),
        before,
        "unrelated scroll skips all loops"
    );

    // 2. Scroll port_a past its two loops -> culls ONLY port_a's 2 loops (not the 33 outside).
    let before = phases.loop_vis_stats();
    {
        let mut lease = phases.lease();
        lease.body_mut::<FlexBox>(port_a).unwrap().scroll_y = 400.0;
        lease.dirty(port_a, LaneBits::from_bits(1 << PROPS));
    }
    t += FRAME_DT;
    let delta = step_frame(&mut phases, t, false);
    let after = phases.loop_vis_stats();
    assert_eq!(after.0 - before.0, 2, "only port_a's 2 loops climbed");
    assert_eq!(after.2, before.2, "no whole sync on scoped scroll");
    assert!(
        !delta.removed().is_empty(),
        "band culling removed band segment in same frame"
    );

    // 3. Move the non-PAINTS leaf out of the viewport via mover: layout.moved lists it.
    let before = phases.loop_vis_stats();
    {
        let mut lease = phases.lease();
        lease.body_mut::<FlexBox>(mover).unwrap().cx = 1000.0;
        lease.dirty(mover, LaneBits::from_bits(1 << PLACE));
    }
    t += FRAME_DT;
    let _ = step_frame(&mut phases, t, false);
    let after = phases.loop_vis_stats();
    assert_eq!(after.0 - before.0, 1, "only moved_leaf climbed");
    assert_eq!(after.2, before.2, "no whole sync on scoped move");

    // 4. Resize clipping port_a from 60 -> 18 height (keeps loop_in_a at y=0..16
    //    visible, culls band_in_a at y=20..36 without resizing either child).
    {
        let mut lease = phases.lease();
        lease.body_mut::<FlexBox>(port_a).unwrap().scroll_y = 0.0;
        lease.dirty(port_a, LaneBits::from_bits(1 << PROPS));
    }
    t += FRAME_DT;
    let _ = step_frame(&mut phases, t, false);
    let before = phases.loop_vis_stats();
    {
        let mut lease = phases.lease();
        lease.body_mut::<FlexBox>(port_a).unwrap().h = 18.0;
        lease.dirty(port_a, LaneBits::from_bits(1 << MEASURE));
    }
    t += FRAME_DT;
    let delta = step_frame(&mut phases, t, false);
    let after = phases.loop_vis_stats();
    assert_eq!(after.0 - before.0, 2, "clip resize walked port_a's 2 loops");
    assert_eq!(after.2, before.2, "no whole sync on clip resize");
    assert!(
        !delta.removed().is_empty(),
        "clip resize culling band_in_a removed band segment"
    );

    // 5. Register 1 loop (scoped: 1 climb, 0 whole syncs), replace ambient with one-shot,
    //    replace band loop with finite one-shot, move_loop, and unmount + reuse slot.
    let before = phases.loop_vis_stats();
    {
        let mut lease = phases.lease();
        assert!(lease.register_ambient(extra_leaf, 1, t));
    }
    t += FRAME_DT;
    let _ = step_frame(&mut phases, t, false);
    let after = phases.loop_vis_stats();
    assert_eq!(
        after.0 - before.0,
        1,
        "single loop registration climbed only itself"
    );
    assert_eq!(after.2, before.2, "no whole sync on single registration");

    // Replace ambient with one-shot & band loop with moved loop then finite one-shot.
    {
        let mut lease = phases.lease();
        assert!(lease.retarget_track(
            extra_leaf,
            1,
            Activity::Decorative,
            0.0,
            1.0,
            Duration::from_millis(100),
            Curve::Linear,
        ));
        assert!(lease.band().play(band_in_a, 0, band_emitter(true, 1, 14.0)));
        assert!(
            lease
                .band()
                .play(band_in_a, 0, band_emitter(false, 2, 10.0))
        );
        assert!(lease.cancel_animation(loop_in_a, 0));
        assert!(lease.cancel_node_animations(moved_leaf) == 1);
        assert!(lease.unmount(port_a).is_ok());
        // Reuse slot by mounting a fresh leaf under root.
        let root = lease.root();
        let reused = lease
            .mount(Some(root), At::End, leaf_spec(false), LoopLeaf::new())
            .unwrap();
        assert!(lease.register_loop(reused, 0, t, test_loop_spec()));
    }
    t += FRAME_DT;
    let _ = step_frame(&mut phases, t, false);
    // The 32 group loops and the reused slot's loop are left (the frame's
    // debug checks also compared every count, and every loop's culling,
    // against a whole pass).
    let root = phases.lease().root();
    assert_eq!(phases.tree.anim.loops.below(root), 33);
}

/// A scoped walk that flips both an `AnimTable` loop and a `BandTable` loop
/// and then exhausts its walk budget must still recompute caches and publish
/// the band delta when falling back to `sync_loops_whole` (F-631).
#[test]
fn scoped_loop_walk_budget_exhaustion_preserves_prior_flips() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(400, 300, 1.0);
    let t0 = Instant::now();

    let (holder, leaf_a) = {
        let mut lease = phases.lease();
        let root = lease.root();
        // `holder` places `box_a` first, then `box_b`, so `layout.moved` always
        // lists `box_a` before `box_b`.
        let holder = lease
            .mount(
                Some(root),
                At::End,
                plain_spec(),
                FlexBox::new(200.0, 200.0, false),
            )
            .unwrap();
        let box_a = lease
            .mount(
                Some(holder),
                At::End,
                plain_spec(),
                FlexBox::new(100.0, 60.0, false),
            )
            .unwrap();
        let leaf_a = lease
            .mount(Some(box_a), At::End, leaf_spec(false), LoopLeaf::new())
            .unwrap();
        assert!(lease.register_loop(leaf_a, 0, t0, test_loop_spec()));
        assert!(lease.band().play(leaf_a, 0, band_emitter(true, 9, 10.0)));

        // `box_b` buries 1 loop 10 nodes deep so walking `box_b` after `box_a`
        // exceeds budget `(total - reach) * 1 = (7 - 3) * 1 = 4`.
        let box_b = lease
            .mount(
                Some(holder),
                At::End,
                plain_spec(),
                FlexBox::new(100.0, 60.0, false),
            )
            .unwrap();
        let mut chain = box_b;
        for _ in 0..10 {
            chain = lease
                .mount(
                    Some(chain),
                    At::End,
                    plain_spec(),
                    FlexBox::new(100.0, 60.0, false),
                )
                .unwrap();
        }
        let leaf_b = lease
            .mount(Some(chain), At::End, leaf_spec(false), LoopLeaf::new())
            .unwrap();
        assert!(lease.register_loop(leaf_b, 0, t0, test_loop_spec()));

        // 4 outside loops so `total = 7`, `reach = 3 < 7`, `budget = 4`.
        // `box_a` visits 2 nodes (`budget 4 -> 2`) and flips `leaf_a`'s anim
        // and band loop out of view; `box_b` then exhausts the remaining 2.
        for _ in 0..4 {
            let out = lease
                .mount(Some(root), At::End, leaf_spec(false), LoopLeaf::new())
                .unwrap();
            assert!(lease.register_loop(out, 0, t0, test_loop_spec()));
        }
        (holder, leaf_a)
    };

    let mut t = t0;
    let _ = step_frame(&mut phases, t, true);
    assert!(phases.wants_frame_at(t + FRAME_DT));

    // Move both `box_a` and `box_b` past viewport width (x = 500): `box_a`
    // flips `leaf_a` out of view, then `box_b` exhausts the budget and the
    // sync falls back to `sync_loops_whole`.
    let whole_before = phases.loop_vis_stats().2;
    {
        let mut lease = phases.lease();
        lease.body_mut::<FlexBox>(holder).unwrap().cx = 500.0;
        lease.dirty(holder, LaneBits::from_bits(1 << PLACE));
    }
    t += FRAME_DT;
    let delta = step_frame(&mut phases, t, false);
    let _ = leaf_a;
    assert_eq!(
        phases.loop_vis_stats().2,
        whole_before + 1,
        "deep box_b must exhaust budget and fall back to whole sync"
    );
    assert!(
        !delta.removed().is_empty(),
        "prior band flip on box_a must still remove band segment after budget fallback"
    );
    assert!(
        !phases.wants_frame_at(t + FRAME_DT),
        "anim + band caches must reflect box_a's cull after budget fallback"
    );
}

/// Deterministic PRNG for F-631 differential testing (prints seed on failure).
struct Rng(u64);

impl Rng {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    const fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range(&mut self, n: usize) -> usize {
        (self.next() as usize) % n
    }
}

struct DiffPair {
    scoped: Phases,
    whole: Phases,
    ports: Vec<(NodeId, NodeId)>,
    containers: Vec<(NodeId, NodeId)>,
    leaves: Vec<(NodeId, NodeId)>,
    start: Instant,
    step_ns: u64,
}

impl DiffPair {
    fn new(rng: &mut Rng) -> Self {
        let mut scoped = Phases::new(Config::default(), || {}, ());
        let mut whole = Phases::new(Config::default(), || {}, ());
        whole.set_force_whole_loop_vis(true);
        scoped.set_viewport(320, 240, 1.0);
        whole.set_viewport(320, 240, 1.0);
        let mut pair = Self {
            scoped,
            whole,
            ports: Vec::new(),
            containers: Vec::new(),
            leaves: Vec::new(),
            start: Instant::now(),
            step_ns: 0,
        };
        pair.build_tree(rng);
        let t = pair.start;
        let _ = step_frame(&mut pair.scoped, t, true);
        let _ = step_frame(&mut pair.whole, t, true);
        pair
    }

    fn mount_both<B: Body + 'static>(
        &mut self,
        parent: (NodeId, NodeId),
        spec: MountSpec,
        make: impl Fn() -> B,
    ) -> (NodeId, NodeId) {
        let a = self
            .scoped
            .lease()
            .mount(Some(parent.0), At::End, spec, make())
            .unwrap();
        let b = self
            .whole
            .lease()
            .mount(Some(parent.1), At::End, spec, make())
            .unwrap();
        assert_eq!(a.index(), b.index());
        (a, b)
    }

    fn build_tree(&mut self, rng: &mut Rng) {
        let root = (self.scoped.root(), self.whole.root());
        for _ in 0..4 {
            let p = self.mount_both(root, clip_spec(), || FlexBox::new(140.0, 90.0, true));
            self.ports.push(p);
            let nested = self.mount_both(p, clip_spec(), || FlexBox::new(120.0, 60.0, true));
            self.ports.push(nested);
            let c = self.mount_both(p, plain_spec(), || FlexBox::new(120.0, 80.0, false));
            self.containers.push(c);
        }
        for _ in 0..3 {
            let c = self.mount_both(root, plain_spec(), || FlexBox::new(160.0, 100.0, false));
            self.containers.push(c);
        }
        for _ in 0..24 {
            let parent = self.pick_parent(rng);
            let paints = rng.range(2) == 0;
            let leaf = self.mount_both(parent, leaf_spec(paints), LoopLeaf::new);
            self.leaves.push(leaf);
        }
        for i in 0..self.leaves.len() {
            let (ls, lw) = self.leaves[i];
            match i % 4 {
                0 => {
                    let s = test_loop_spec();
                    assert!(self.scoped.lease().register_loop(ls, 0, self.start, s));
                    assert!(self.whole.lease().register_loop(lw, 0, self.start, s));
                }
                1 => {
                    assert!(self.scoped.lease().register_ambient(ls, 1, self.start));
                    assert!(self.whole.lease().register_ambient(lw, 1, self.start));
                }
                2 => {
                    let rec = band_emitter(true, i as u32 + 1, 10.0);
                    assert!(self.scoped.lease().band().play(ls, 0, rec));
                    assert!(self.whole.lease().band().play(lw, 0, rec));
                }
                _ => {}
            }
        }
    }

    fn pick_parent(&self, rng: &mut Rng) -> (NodeId, NodeId) {
        let total = self.ports.len() + self.containers.len();
        let i = rng.range(total);
        if i < self.ports.len() {
            self.ports[i]
        } else {
            self.containers[i - self.ports.len()]
        }
    }

    fn apply_op(&mut self, rng: &mut Rng, now: Instant) {
        match rng.range(13) {
            0..=2 => self.op_scroll(rng),
            3 | 4 => self.op_move_or_resize_container(rng),
            5 => self.op_toggle_hide(rng),
            6 => self.op_register_anim(rng, now),
            7 => self.op_register_band(rng),
            8 => self.op_cancel_or_retire(rng),
            9 => self.op_replace_with_oneshot(rng),
            10 => self.op_props_band(rng),
            11 => self.op_unmount_and_remount(rng, now),
            _ => self.op_viewport(rng),
        }
    }

    fn op_scroll(&mut self, rng: &mut Rng) {
        let count = 1 + rng.range(3);
        for _ in 0..count {
            let (ps, pw) = self.ports[rng.range(self.ports.len())];
            let y = (rng.range(20) as f32) * 20.0;
            for (p, port) in [(&mut self.scoped, ps), (&mut self.whole, pw)] {
                let mut l = p.lease();
                if let Some(b) = l.body_mut::<FlexBox>(port) {
                    b.scroll_y = y;
                    l.dirty(port, LaneBits::from_bits(1 << PROPS));
                }
            }
        }
    }

    fn op_move_or_resize_container(&mut self, rng: &mut Rng) {
        let (ts, tw) = self.pick_parent(rng);
        let cx = if rng.range(3) == 0 {
            500.0
        } else {
            (rng.range(5) as f32) * 15.0
        };
        let cy = (rng.range(6) as f32) * 25.0;
        let resize = rng.range(2) == 0;
        let h = [0.0, 40.0, 90.0, 200.0][rng.range(4)];
        for (p, target) in [(&mut self.scoped, ts), (&mut self.whole, tw)] {
            let mut l = p.lease();
            if let Some(b) = l.body_mut::<FlexBox>(target) {
                b.cx = cx;
                b.cy = cy;
                if resize {
                    b.h = h;
                    l.dirty(target, LaneBits::from_bits(1 << MEASURE));
                } else {
                    l.dirty(target, LaneBits::from_bits(1 << PLACE));
                }
            }
        }
    }

    fn op_toggle_hide(&mut self, rng: &mut Rng) {
        let (ts, tw) = self.pick_parent(rng);
        for (p, target) in [(&mut self.scoped, ts), (&mut self.whole, tw)] {
            let mut l = p.lease();
            if let Some(b) = l.body_mut::<FlexBox>(target) {
                b.show = !b.show;
                l.dirty(target, LaneBits::from_bits(1 << MEASURE));
            }
        }
    }

    fn op_register_anim(&mut self, rng: &mut Rng, now: Instant) {
        let count = 1 + rng.range(3);
        let spec = test_loop_spec();
        for _ in 0..count {
            let (ls, lw) = self.leaves[rng.range(self.leaves.len())];
            let ch = (rng.range(2)) as u16;
            for (p, leaf) in [(&mut self.scoped, ls), (&mut self.whole, lw)] {
                if ch == 0 {
                    let _ = p.lease().register_loop(leaf, 0, now, spec);
                } else {
                    let _ = p.lease().register_ambient(leaf, 1, now);
                }
            }
        }
    }

    fn op_register_band(&mut self, rng: &mut Rng) {
        let (ls, lw) = self.leaves[rng.range(self.leaves.len())];
        let slot = (rng.range(2)) as u8;
        let looping = rng.range(4) != 0;
        let seed = (rng.next() as u32) | 1;
        let ax = (rng.range(5) as f32) * 4.0;
        let rec = band_emitter(looping, seed, ax);
        for (p, leaf) in [(&mut self.scoped, ls), (&mut self.whole, lw)] {
            let _ = p.lease().band().play(leaf, slot, rec);
        }
    }

    fn op_cancel_or_retire(&mut self, rng: &mut Rng) {
        let (ls, lw) = self.leaves[rng.range(self.leaves.len())];
        let mode = rng.range(4);
        for (p, leaf) in [(&mut self.scoped, ls), (&mut self.whole, lw)] {
            match mode {
                0 => {
                    let _ = p.lease().cancel_animation(leaf, 0);
                }
                1 => {
                    let _ = p.lease().cancel_node_animations(leaf);
                }
                2 => {
                    let _ = p.lease().band().retire(leaf, 0);
                }
                _ => {
                    let _ = p.lease().band().retire_owner(leaf);
                }
            }
        }
    }

    fn op_replace_with_oneshot(&mut self, rng: &mut Rng) {
        let (ls, lw) = self.leaves[rng.range(self.leaves.len())];
        for (p, leaf) in [(&mut self.scoped, ls), (&mut self.whole, lw)] {
            let _ = p.lease().retarget_track(
                leaf,
                0,
                Activity::Decorative,
                0.0,
                1.0,
                Duration::from_millis(80),
                Curve::Linear,
            );
        }
    }

    fn op_props_band(&mut self, rng: &mut Rng) {
        let (ls, lw) = self.leaves[rng.range(self.leaves.len())];
        let op = if rng.range(2) == 0 {
            PropsBandOp::PlayLoop(1, (rng.next() as u32) | 1)
        } else {
            PropsBandOp::Retire(1)
        };
        for (p, leaf) in [(&mut self.scoped, ls), (&mut self.whole, lw)] {
            let mut l = p.lease();
            if let Some(b) = l.body_mut::<LoopLeaf>(leaf) {
                b.props_op = op;
                l.dirty(leaf, LaneBits::from_bits(1 << PROPS));
            }
        }
    }

    fn op_unmount_and_remount(&mut self, rng: &mut Rng, now: Instant) {
        let idx = rng.range(self.leaves.len());
        let (old_s, old_w) = self.leaves[idx];
        let _ = self.scoped.lease().unmount(old_s);
        let _ = self.whole.lease().unmount(old_w);
        let parent = self.pick_parent(rng);
        let paints = rng.range(2) == 0;
        let fresh = self.mount_both(parent, leaf_spec(paints), LoopLeaf::new);
        self.leaves[idx] = fresh;
        if rng.range(2) == 0 {
            let spec = test_loop_spec();
            assert!(self.scoped.lease().register_loop(fresh.0, 0, now, spec));
            assert!(self.whole.lease().register_loop(fresh.1, 0, now, spec));
        }
    }

    fn op_viewport(&mut self, rng: &mut Rng) {
        let (w, h) = [(320, 240), (160, 120), (400, 300)][rng.range(3)];
        self.scoped.set_viewport(w, h, 1.0);
        self.whole.set_viewport(w, h, 1.0);
    }

    fn assert_equal(&mut self, seed: u64, step: usize, now: Instant) {
        let ds = step_frame(&mut self.scoped, now, false);
        let dw = step_frame(&mut self.whole, now, false);
        let probe = now + FRAME_DT;
        assert_eq!(
            self.scoped.wants_frame_at(probe),
            self.whole.wants_frame_at(probe),
            "seed={seed:#x} step={step}: wants_frame_at diverged"
        );
        assert_eq!(
            self.scoped.next_anim_deadline(probe),
            self.whole.next_anim_deadline(probe),
            "seed={seed:#x} step={step}: next_anim_deadline diverged"
        );
        assert_eq!(
            self.scoped.active_animations(),
            self.whole.active_animations(),
            "seed={seed:#x} step={step}: active_animations diverged"
        );
        assert_eq!(
            self.scoped.band_stats(),
            self.whole.band_stats(),
            "seed={seed:#x} step={step}: band_stats diverged"
        );
        assert_eq!(
            (ds.segments().len(), ds.removed().len(), ds.rows().len()),
            (dw.segments().len(), dw.removed().len(), dw.rows().len()),
            "seed={seed:#x} step={step}: delta counts diverged"
        );
        for &(ls, lw) in &self.leaves {
            let a = self
                .scoped
                .lease()
                .body::<LoopLeaf>(ls)
                .map(|b| (b.last_loop, b.last_phase));
            let b = self
                .whole
                .lease()
                .body::<LoopLeaf>(lw)
                .map(|b| (b.last_loop, b.last_phase));
            assert_eq!(
                a, b,
                "seed={seed:#x} step={step} leaf={ls:?}: sampled values diverged"
            );
        }
    }
}

#[test]
fn seeded_random_differential_scoped_vs_whole_loop_visibility() {
    let mut total_scoped_climbs = 0u64;
    let mut total_whole_climbs = 0u64;
    for seed in [0xF631_0001u64, 0xF631_0002, 0xF631_0003, 0xF631_0004] {
        let mut rng = Rng::new(seed);
        let mut pair = DiffPair::new(&mut rng);
        for step in 0..160 {
            pair.step_ns += 16_000_000;
            let now = pair.start + Duration::from_nanos(pair.step_ns);
            pair.apply_op(&mut rng, now);
            pair.assert_equal(seed, step, now);
        }
        total_scoped_climbs += pair.scoped.loop_vis_stats().0;
        total_whole_climbs += pair.whole.loop_vis_stats().0;
    }
    assert!(
        total_scoped_climbs < total_whole_climbs / 2,
        "scoped climbs ({total_scoped_climbs}) should be under half of whole ({total_whole_climbs})"
    );
}

/// Cancelling through a stale id whose slot a live node took again does
/// nothing (F-642): the live node keeps its loop, and its own and its
/// ancestors' loop counts stay exact.
#[test]
fn cancel_node_animations_ignores_a_stale_id_on_a_reused_slot() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(400, 300, 1.0);
    let t0 = Instant::now();
    let (root, group, stale, live) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let group = lease
            .mount(
                Some(root),
                At::End,
                plain_spec(),
                FlexBox::new(200.0, 200.0, false),
            )
            .unwrap();
        let stale = lease
            .mount(Some(group), At::End, leaf_spec(false), LoopLeaf::new())
            .unwrap();
        assert!(lease.register_loop(stale, 0, t0, test_loop_spec()));
        assert!(lease.unmount(stale).is_ok());
        let live = lease
            .mount(Some(group), At::End, leaf_spec(false), LoopLeaf::new())
            .unwrap();
        assert_eq!(live.index(), stale.index(), "the slot is taken again");
        assert_ne!(live, stale);
        assert!(lease.register_loop(live, 0, t0, test_loop_spec()));
        (root, group, stale, live)
    };
    let _ = step_frame(&mut phases, t0, true);
    let counts = |phases: &Phases| {
        let loops = &phases.tree.anim.loops;
        (
            phases.active_animations(),
            loops.own_total(live),
            loops.below(live),
            loops.below(group),
            loops.below(root),
        )
    };
    assert_eq!(counts(&phases), (1, 1, 1, 1, 1));

    assert_eq!(phases.lease().cancel_node_animations(stale), 0);
    // The table's own unmount, below the lease's guard, also leaves the
    // live node's entries alone.
    assert_eq!(phases.tree.anim.table.unmount_tracked(stale), (0, 0));
    assert_eq!(
        counts(&phases),
        (1, 1, 1, 1, 1),
        "the stale id touched nothing"
    );
    let _ = step_frame(&mut phases, t0 + FRAME_DT, false);

    assert_eq!(phases.lease().cancel_node_animations(live), 1);
    assert_eq!(
        counts(&phases),
        (0, 0, 0, 0, 0),
        "the live id cancels its loop"
    );
}

/// Unmounting a container whose descendants still hold table and band
/// loops drops them from every ancestor's count and clears each slot it
/// frees, so the nodes mounted into those slots start at zero (F-631).
#[test]
fn unmounting_a_subtree_with_loops_clears_every_slot_it_frees() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    phases.set_viewport(400, 300, 1.0);
    let t0 = Instant::now();
    let (root, outer, inner, freed) = {
        let mut lease = phases.lease();
        let root = lease.root();
        let outer = lease
            .mount(
                Some(root),
                At::End,
                plain_spec(),
                FlexBox::new(200.0, 200.0, false),
            )
            .unwrap();
        let inner = lease
            .mount(
                Some(outer),
                At::End,
                plain_spec(),
                FlexBox::new(200.0, 200.0, false),
            )
            .unwrap();
        let leaves: Vec<NodeId> = (0..3)
            .map(|_| {
                lease
                    .mount(Some(inner), At::End, leaf_spec(false), LoopLeaf::new())
                    .unwrap()
            })
            .collect();
        assert!(lease.register_loop(leaves[0], 0, t0, test_loop_spec()));
        assert!(lease.register_ambient(leaves[0], 1, t0));
        assert!(lease.band().play(leaves[1], 0, band_emitter(true, 1, 4.0)));
        assert!(lease.register_loop(leaves[2], 0, t0, test_loop_spec()));
        assert!(lease.band().play(leaves[2], 1, band_emitter(true, 2, 8.0)));
        let sibling = lease
            .mount(Some(root), At::End, leaf_spec(false), LoopLeaf::new())
            .unwrap();
        assert!(lease.register_loop(sibling, 0, t0, test_loop_spec()));
        let mut freed = vec![inner.index()];
        freed.extend(leaves.iter().map(|leaf| leaf.index()));
        (root, outer, inner, freed)
    };
    let _ = step_frame(&mut phases, t0, true);
    let below = |phases: &Phases, node: NodeId| phases.tree.anim.loops.below(node);
    assert_eq!(
        (
            below(&phases, root),
            below(&phases, outer),
            below(&phases, inner)
        ),
        (6, 5, 5)
    );

    assert!(phases.lease().unmount(inner).is_ok());
    assert_eq!((below(&phases, root), below(&phases, outer)), (1, 0));
    for &slot in &freed {
        assert_eq!(phases.tree.anim.loops.below_at(slot), 0, "slot {slot}");
        assert!(!phases.tree.anim.loops.owns_any_at(slot), "slot {slot}");
    }

    let mut taken: Vec<u32> = {
        let mut lease = phases.lease();
        (0..freed.len())
            .map(|_| {
                lease
                    .mount(Some(outer), At::End, leaf_spec(false), LoopLeaf::new())
                    .unwrap()
                    .index()
            })
            .collect()
    };
    taken.sort_unstable();
    let mut freed = freed;
    freed.sort_unstable();
    assert_eq!(taken, freed, "the new leaves take the freed slots");
    let _ = step_frame(&mut phases, t0 + FRAME_DT, false);
    assert_eq!((below(&phases, root), below(&phases, outer)), (1, 0));
}
