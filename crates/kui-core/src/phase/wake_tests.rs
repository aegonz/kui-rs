//! Paint wakes on the phases: one wake per node, the
//! earliest ask of its latest Paint, stored on the kept path and the
//! climbed one; the earliest kept exact through raises, clears and
//! unmounts; a recheck's asks dropped; pending entries out of view culled
//! and taken back in the frame that scrolls them in.

use std::time::{Duration, Instant};

use kui_records::{DeltaCapacity, RowKind, RowLocal};

use super::*;
use crate::time::FrameInstant;

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 128,
    edits: 512,
    ids: 512,
};

const MS: Duration = Duration::from_millis(1);

/// What a waker asks in each Paint, as offsets from the test's start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    Nothing,
    NextFrame,
    At(Duration),
    /// Two asks in one Paint, in this order.
    Two(Duration, Duration),
    /// The next whole second after the sample (a seconds clock).
    NextSecond,
}

/// A node that draws the whole seconds of its sample time and asks
/// `ask`, counting its Paints. With `props_paint`, its next Props asks
/// for a Paint after Props.
struct Waker {
    start: Instant,
    ask: Ask,
    paints: u32,
    props_paint: bool,
}

impl Waker {
    const fn new(start: Instant, ask: Ask) -> Self {
        Self {
            start,
            ask,
            paints: 0,
            props_paint: false,
        }
    }
}

impl Body for Waker {
    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        if std::mem::take(&mut self.props_paint) {
            cx.request_paint();
        }
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        self.paints += 1;
        let start = FrameInstant::from_input(self.start);
        let seconds = (cx.sample_time() - start).as_secs();
        // Saturating: `Ask::At(Duration::MAX)` is a far wake.
        let at = |offset| start + offset;
        match self.ask {
            Ask::Nothing => {}
            Ask::NextFrame => cx.repaint_next_frame(),
            Ask::At(offset) => cx.repaint_at(at(offset)),
            Ask::Two(first, second) => {
                cx.repaint_at(at(first));
                cx.repaint_at(at(second));
            }
            Ask::NextSecond => cx.repaint_at(at(Duration::from_secs(seconds + 1))),
        }
        #[allow(clippy::cast_precision_loss)]
        let width = 1.0 + seconds as f32;
        cx.fill_rect([0.0, 0.0, width, 4.0], kui_records::Paint::slot(1));
    }
}

/// A 200 × 100 port at the top left whose Props scrolls its child by
/// `y` and which places its child at `child_y`.
struct Port {
    y: f32,
    child_y: f32,
}

impl Body for Port {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(child) = cx.first_child() {
            let _ = cx.measure(child, cx.constraints());
        }
        Size::new(200.0, 100.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, 10.0, self.child_y);
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        cx.set_child_offset(0.0, -self.y);
        if let Some(row0) = cx.row(0) {
            let mut row = RowLocal::new(None, RowKind::Scroll).with_translation(0.0, -self.y);
            row.params = [0.0, 0.0, 200.0, 100.0];
            cx.delta().write_row(row0, row);
        }
    }
}

/// A parent that measures its first child only while `show` is set: how
/// KUI hides a child (its parent's run skips it, so it is unmeasured, its
/// offset kept). Every child stays at its origin.
struct Gate {
    show: bool,
}

impl Body for Gate {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if self.show
            && let Some(child) = cx.first_child()
        {
            let _ = cx.measure(child, cx.constraints());
        }
        Size::new(200.0, 100.0)
    }
}

/// A plain container: it measures and places its children (the defaults).
struct Plain;

impl Body for Plain {}

/// A `WAKES` segment root, or, without `root`, a segment drawn in its
/// parent's (its Paint climbs its base, then keeps it).
fn waking_as(root: bool) -> MountSpec {
    MountSpec {
        flags: NodeFlags::WAKES,
        ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root,
        })
    }
}

fn waking() -> MountSpec {
    waking_as(true)
}

/// A window of phases on a test clock started at `start`.
struct W {
    phases: Phases,
    delta: FrameDelta,
    start: Instant,
}

impl W {
    fn new() -> Self {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(320, 240, 1.0);
        Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            start: Instant::now(),
        }
    }

    fn mount_under(&mut self, parent: Option<NodeId>, ask: Ask) -> NodeId {
        self.mount_spec(parent, waking(), ask)
    }

    fn mount_spec(&mut self, parent: Option<NodeId>, spec: MountSpec, ask: Ask) -> NodeId {
        let mut lease = self.phases.lease();
        let parent = parent.unwrap_or_else(|| lease.root());
        lease
            .mount(Some(parent), At::End, spec, Waker::new(self.start, ask))
            .expect("the waker mounts")
    }

    fn mount(&mut self, ask: Ask) -> NodeId {
        self.mount_under(None, ask)
    }

    /// A port under the root with its child placed at `child_y`.
    fn port(&mut self, child_y: f32) -> NodeId {
        let spec = MountSpec {
            rows: 1,
            ..MountSpec::new(NodeKind::new(2))
                .segment(SegmentSpec {
                    overlay: false,
                    root: true,
                })
                .child_row(0)
        };
        let mut lease = self.phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, spec, Port { y: 0.0, child_y })
            .expect("the port mounts")
    }

    /// A shown gate under the root.
    fn gate(&mut self) -> NodeId {
        let root = self.phases.lease().root();
        self.gate_under(root)
    }

    /// A shown gate under `parent`.
    fn gate_under(&mut self, parent: NodeId) -> NodeId {
        let mut lease = self.phases.lease();
        lease
            .mount(
                Some(parent),
                At::End,
                MountSpec::new(NodeKind::new(4)),
                Gate { show: true },
            )
            .expect("the gate mounts")
    }

    /// A plain container under `parent`.
    fn plain(&mut self, parent: NodeId) -> NodeId {
        let mut lease = self.phases.lease();
        lease
            .mount(
                Some(parent),
                At::End,
                MountSpec::new(NodeKind::new(5)),
                Plain,
            )
            .expect("the container mounts")
    }

    /// Show or hide `gate`'s child.
    fn show(&mut self, gate: NodeId, show: bool) {
        let mut lease = self.phases.lease();
        lease.body_mut::<Gate>(gate).expect("a gate").show = show;
        lease.dirty(gate, LaneBits::from_bits(1 << MEASURE));
    }

    /// One frame sampling `at` after the start: whether it was shown.
    fn frame(&mut self, at: Duration) -> bool {
        self.delta.reset();
        self.phases
            .frame_sampled(false, self.start + at, &mut self.delta)
            .shown
    }

    /// The next Paint wake, after the start.
    fn next(&self) -> Option<Duration> {
        self.phases
            .next_paint_wake()
            .map(|at| at.saturating_duration_since(self.start))
    }

    fn paints(&self, node: NodeId) -> u32 {
        self.phases.body::<Waker>(node).expect("a waker").paints
    }

    /// `node`'s stored wake, after the start.
    fn wake(&self, node: NodeId) -> Option<Duration> {
        let wakes = &self.phases.tree.wakes;
        let at = wakes.at[wakes.slot(node) as usize];
        (at != wake::NONE).then(|| {
            (self.phases.tree.paint.scratch.time.at(at)).saturating_duration_since(self.start)
        })
    }

    /// Run `node`'s Props, which asks for its Paint after Props.
    fn props(&mut self, node: NodeId) {
        let mut lease = self.phases.lease();
        lease.body_mut::<Waker>(node).expect("a waker").props_paint = true;
        lease.dirty(node, LaneBits::from_bits(1 << PROPS));
    }

    fn set_ask(&mut self, node: NodeId, ask: Ask, repaint: bool) {
        let mut lease = self.phases.lease();
        lease.body_mut::<Waker>(node).expect("a waker").ask = ask;
        if repaint {
            lease.dirty(node, LaneBits::from_bits(1 << PAINT));
        }
    }

    /// Place `port`'s child at `child_y`.
    fn place_child(&mut self, port: NodeId, child_y: f32) {
        let mut lease = self.phases.lease();
        lease.body_mut::<Port>(port).expect("a port").child_y = child_y;
        lease.dirty(port, LaneBits::from_bits(1 << PLACE));
    }

    fn scroll(&mut self, port: NodeId, y: f32) {
        let mut lease = self.phases.lease();
        lease.body_mut::<Port>(port).expect("a port").y = y;
        lease.dirty(port, LaneBits::from_bits(1 << PROPS));
    }
}

/// The frame instant `offset` after `w`'s start.
fn at(w: &W, offset: Duration) -> FrameInstant {
    FrameInstant::from_input(w.start + offset)
}

/// The earliest ask of a Paint, in either order, is its wake: the frame
/// that samples it paints the node, none before.
#[test]
fn a_paints_earliest_ask_is_its_wake() {
    for ask in [Ask::Two(10 * MS, 20 * MS), Ask::Two(20 * MS, 10 * MS)] {
        let mut w = W::new();
        let node = w.mount(ask);
        w.frame(Duration::ZERO);
        assert_eq!(w.next(), Some(10 * MS), "{ask:?}");
        w.frame(9 * MS);
        assert_eq!(w.paints(node), 1, "{ask:?}: not due at 9 ms");
        w.set_ask(node, Ask::Nothing, false);
        w.frame(10 * MS);
        assert_eq!(w.paints(node), 2, "{ask:?}: due at 10 ms");
        assert_eq!(w.next(), None, "{ask:?}: its Paint asked nothing");
        w.frame(20 * MS);
        assert_eq!(w.paints(node), 2, "{ask:?}: the later ask is gone");
    }
}

/// One wake per node: a later Paint's ask replaces the wake, raised or
/// lowered; a Paint with no ask clears it; a node that is not the minimum
/// lowers its wake below it and fires at its new time.
#[test]
fn a_later_paint_replaces_or_clears_the_wake() {
    let mut w = W::new();
    let node = w.mount(Ask::At(Duration::from_secs(5)));
    let other = w.mount(Ask::At(Duration::from_secs(7)));
    w.frame(Duration::ZERO);
    assert_eq!(w.next(), Some(Duration::from_secs(5)));
    // Raised from 5 s to 10 s: the minimum is owed, and exact after the
    // frame.
    w.set_ask(node, Ask::At(Duration::from_secs(10)), true);
    w.frame(MS);
    assert_eq!(w.next(), Some(Duration::from_secs(7)), "the other's now");
    w.frame(Duration::from_secs(5));
    assert_eq!((w.paints(node), w.paints(other)), (2, 1), "none at 5 s");
    // The other, not the minimum, lowers its wake below the node's.
    w.set_ask(other, Ask::At(Duration::from_secs(6)), true);
    w.frame(Duration::from_secs(5) + MS);
    assert_eq!(w.next(), Some(Duration::from_secs(6)));
    w.set_ask(other, Ask::Nothing, false);
    w.frame(Duration::from_secs(6));
    assert_eq!(w.paints(other), 3, "fired at its new time");
    assert_eq!(w.next(), Some(Duration::from_secs(10)));
    // A Paint that asks nothing clears the wake: no wake at 10 s.
    w.set_ask(node, Ask::Nothing, true);
    w.frame(Duration::from_secs(6) + MS);
    assert_eq!(w.next(), None);
    let paints = w.paints(node);
    w.frame(Duration::from_secs(10));
    assert_eq!(w.paints(node), paints, "cleared: nothing at 10 s");
}

/// A Paint that restates a past wake asks for the next frame: the fired
/// value, kept, lowers the earliest again, so the node paints in every
/// frame until it asks something else.
#[test]
fn a_restated_past_wake_paints_every_frame() {
    let mut w = W::new();
    let node = w.mount(Ask::At(5 * MS));
    w.frame(Duration::ZERO);
    for frame in 1..=4 {
        w.frame(frame * 8 * MS);
        assert_eq!(w.paints(node), 1 + frame);
        assert_eq!(w.next(), Some(5 * MS), "still due, frame {frame}");
    }
    assert_eq!(w.phases.every_frame_wakers(8 * MS), [node]);
    w.set_ask(node, Ask::Nothing, false);
    w.frame(40 * MS);
    assert_eq!(
        (w.paints(node), w.next()),
        (6, None),
        "cleared by its Paint"
    );
    w.frame(48 * MS);
    assert_eq!(w.paints(node), 6);
}

/// A stored raise of the earliest leaves it owed outside a frame too: the
/// window reads the exact one before the next frame.
#[test]
fn the_earliest_is_exact_between_frames() {
    let mut w = W::new();
    let a = w.mount(Ask::At(Duration::from_secs(1)));
    w.mount(Ask::At(Duration::from_secs(2)));
    w.frame(Duration::ZERO);
    w.phases.lease().unmount(a).expect("unmounts");
    assert_eq!(w.next(), Some(Duration::from_secs(2)), "owed, read exact");
}

/// Unmount takes the node's wake with it; the entry swapped into its slot
/// keeps its own time.
#[test]
fn unmount_removes_the_wake_and_the_swapped_entry_keeps_its_time() {
    let mut w = W::new();
    let a = w.mount(Ask::At(Duration::from_secs(1)));
    let b = w.mount(Ask::At(Duration::from_secs(2)));
    let c = w.mount(Ask::At(Duration::from_secs(3)));
    w.frame(Duration::ZERO);
    w.phases.lease().unmount(a).expect("unmounts");
    w.frame(MS);
    assert_eq!(w.next(), Some(Duration::from_secs(2)));
    w.set_ask(b, Ask::Nothing, false);
    w.frame(Duration::from_secs(2));
    assert_eq!((w.paints(b), w.paints(c)), (2, 1));
    // `c` moved into `a`'s slot: its time is its own.
    assert_eq!(w.next(), Some(Duration::from_secs(3)));
    w.phases.lease().unmount(b).expect("unmounts");
    w.frame(Duration::from_secs(2) + MS);
    w.set_ask(c, Ask::Nothing, false);
    w.frame(Duration::from_secs(3));
    assert_eq!(w.paints(c), 2, "fires at its own time");
    w.phases.lease().unmount(c).expect("unmounts");
    w.frame(Duration::from_secs(3) + MS);
    assert_eq!(w.next(), None);
    assert_eq!(w.phases.tree.wakes.pending, 0);
    assert!(w.phases.tree.wakes.nodes.is_empty());
}

/// Each Paint of a `WAKES` node stores once, on the kept path as on the
/// climbed one; a node with no entry stores nothing.
#[test]
fn stores_run_on_the_kept_path_once_a_paint() {
    let mut w = W::new();
    let node = w.mount(Ask::NextFrame);
    let plain = {
        let mut lease = w.phases.lease();
        let root = lease.root();
        let spec = MountSpec::new(NodeKind::new(3)).segment(SegmentSpec {
            overlay: false,
            root: true,
        });
        lease
            .mount(Some(root), At::End, spec, Waker::new(w.start, Ask::Nothing))
            .expect("mounts")
    };
    w.frame(Duration::ZERO);
    let (stats, kept) = (w.phases.wake_stats(), w.phases.paint_stats().kept);
    for frame in 1..=10 {
        w.frame(frame * 8 * MS);
    }
    let after = w.phases.wake_stats();
    assert_eq!(w.paints(node), 11);
    assert_eq!(w.paints(plain), 1, "the plain node is not woken");
    assert_eq!(after.stores - stats.stores, 10, "one store a Paint");
    assert_eq!(after.fired - stats.fired, 10);
    assert_eq!(after.climbs, 1, "only the first turned it pending");
    assert_eq!(
        w.phases.paint_stats().kept - kept,
        10,
        "every Paint on the kept path"
    );
    assert_eq!(w.phases.every_frame_wakers(8 * MS), [node]);
}

/// A `WAKES` node that is not a segment root paints climbed at its mount,
/// kept after, and climbed again after a move: each Paint stores its ask,
/// and none is left for the next `WAKES` node's store.
#[test]
fn a_non_root_wake_stores_on_the_climbed_and_kept_paths() {
    let mut w = W::new();
    let port = w.port(20.0);
    let node = w.mount_spec(
        Some(port),
        waking_as(false),
        Ask::At(Duration::from_secs(1)),
    );
    let other = w.mount(Ask::At(Duration::from_secs(5)));
    w.frame(Duration::ZERO);
    let wakes = |w: &W| (w.wake(node), w.wake(other));
    let (one, five) = (Duration::from_secs(1), Duration::from_secs(5));
    assert_eq!(wakes(&w), (Some(one), Some(five)), "climbed at its mount");
    let kept = w.phases.paint_stats().kept;
    w.set_ask(node, Ask::At(2 * one), true);
    w.set_ask(other, Ask::At(five), true);
    w.frame(MS);
    assert_eq!(w.phases.paint_stats().kept - kept, 2, "both kept");
    assert_eq!(wakes(&w), (Some(2 * one), Some(five)));
    let kept = w.phases.paint_stats().kept;
    w.place_child(port, 30.0);
    w.set_ask(node, Ask::At(3 * one), true);
    w.set_ask(other, Ask::At(five), true);
    w.frame(2 * MS);
    assert_eq!(w.phases.paint_stats().kept - kept, 1, "moved: it climbs");
    assert_eq!(wakes(&w), (Some(3 * one), Some(five)));
    assert_eq!(w.phases.tree.paint.scratch.ask, wake::NONE);
}

/// A recheck's ask changes nothing; `recheck_paint_at` gives Paint its
/// sample. A seconds clock is not reported before its wake; one that asks
/// too late is.
#[test]
fn a_recheck_asks_nothing_and_reads_its_sample() {
    let mut w = W::new();
    let clock = w.mount(Ask::NextSecond);
    w.frame(200 * MS);
    assert_eq!(w.next(), Some(Duration::from_secs(1)));
    let stats = w.phases.wake_stats();
    let start = w.start;
    let at = move |offset: Duration| FrameInstant::from_input(start + offset);
    let left = |w: &W| w.phases.tree.paint.scratch.ask;
    assert!(w.phases.recheck_paint_at(at(999 * MS)).is_empty());
    assert_eq!(left(&w), wake::NONE, "a recheck's ask is dropped");
    assert_eq!(
        w.phases.recheck_paint_at(at(Duration::from_millis(1_200))),
        [clock],
        "its records differ past its wake"
    );
    assert_eq!(left(&w), wake::NONE, "a recheck's ask is dropped");
    assert_eq!(w.phases.wake_stats(), stats, "a recheck stores nothing");
    assert_eq!(w.next(), Some(Duration::from_secs(1)));
    // Asked too late: the next second's records differ before its wake.
    // The recheck's ask (the next second, 2 s at 1.2 s) leaks into no
    // store: the Paint after it stores its own 2 s only.
    w.set_ask(clock, Ask::At(Duration::from_secs(2)), true);
    w.frame(300 * MS);
    assert_eq!(w.wake(clock), Some(Duration::from_secs(2)));
    assert_eq!(
        w.phases.recheck_paint_at(at(Duration::from_millis(1_200))),
        [clock]
    );
    assert_eq!(left(&w), wake::NONE, "a recheck's ask is dropped");
    w.set_ask(clock, Ask::At(Duration::from_secs(3)), true);
    w.frame(400 * MS);
    assert_eq!(w.wake(clock), Some(Duration::from_secs(3)), "none leaked");
}

/// Out of view, a pending wake asks for no frame and no fire marks it; a
/// write paints it once and its restated wake stays culled; scrolled back
/// after its time, it paints in that frame.
#[test]
fn a_wake_out_of_view_waits_and_paints_when_scrolled_back() {
    let mut w = W::new();
    let port = w.port(20.0);
    let node = w.mount_under(Some(port), Ask::At(Duration::from_secs(1)));
    w.frame(Duration::ZERO);
    assert_eq!(w.next(), Some(Duration::from_secs(1)));
    w.scroll(port, 200.0);
    w.frame(100 * MS);
    assert_eq!(w.next(), None, "culled");
    w.frame(Duration::from_millis(1_500));
    assert_eq!(w.paints(node), 1, "a frame past its time does not fire it");
    // A write paints it once; its restated wake stays culled.
    let climbs = w.phases.wake_stats().climbs;
    w.set_ask(node, Ask::At(Duration::from_secs(1)), true);
    w.frame(Duration::from_millis(1_600));
    assert_eq!(w.paints(node), 2);
    assert_eq!(w.next(), None);
    assert_eq!(w.phases.wake_stats().climbs, climbs, "a restate climbs not");
    // Back in view after its time: painted in the frame that scrolls it.
    w.set_ask(node, Ask::Nothing, false);
    w.scroll(port, 0.0);
    w.frame(Duration::from_secs(2));
    assert_eq!(w.paints(node), 3, "painted in the scrolling frame");
    assert_eq!(w.next(), None);
}

/// A pending wake moved out of view by its parent's Place is culled in
/// that frame (no scroll); moved back after its time, it paints in that
/// frame.
#[test]
fn a_wake_moved_out_of_view_waits_and_paints_when_moved_back() {
    let mut w = W::new();
    let port = w.port(20.0);
    let node = w.mount_under(Some(port), Ask::At(Duration::from_secs(1)));
    w.frame(Duration::ZERO);
    assert_eq!(w.next(), Some(Duration::from_secs(1)));
    w.place_child(port, 200.0);
    w.frame(100 * MS);
    assert_eq!(w.next(), None, "culled by the move");
    w.frame(Duration::from_millis(1_500));
    assert_eq!(w.paints(node), 1, "out of view past its time");
    w.set_ask(node, Ask::Nothing, false);
    w.place_child(port, 20.0);
    w.frame(Duration::from_millis(1_600));
    assert_eq!(w.paints(node), 2, "moved back past its time: painted");
    assert_eq!(w.next(), None, "its Paint asked nothing");
}

/// A pending wake hidden by its parent's Measure (unmeasured: size 0, its
/// kept origin still in view), directly or with its parent, is culled: no
/// frame comes for it and no fire paints it, an every-frame waker's
/// included. Measured again past its time, it paints in that
/// frame, once.
#[test]
fn a_hidden_wake_asks_no_frame_and_paints_when_shown() {
    for nested in [false, true] {
        for ask in [Ask::At(Duration::from_secs(1)), Ask::NextFrame] {
            let name = format!("{ask:?}, nested {nested}");
            let mut w = W::new();
            let gate = w.gate();
            let parent = if nested { w.plain(gate) } else { gate };
            let node = w.mount_under(Some(parent), ask);
            w.frame(Duration::ZERO);
            assert!(w.next().is_some(), "{name}: pending in view");
            w.show(gate, false);
            w.frame(100 * MS);
            assert!(
                w.phases.tree.entries[node.index() as usize]
                    .committed
                    .is_none(),
                "{name}: unmeasured"
            );
            assert_eq!(w.next(), None, "{name}: hidden, culled");
            let paints = w.paints(node);
            for frame in 0..4_u64 {
                w.frame(Duration::from_millis(1_000 + 100 * frame));
            }
            assert_eq!(w.paints(node), paints, "{name}: no Paint past its time");
            assert_eq!(w.next(), None, "{name}: still culled");
            w.set_ask(node, Ask::Nothing, false);
            w.show(gate, true);
            let fired = w.phases.wake_stats().fired;
            w.frame(Duration::from_secs(2));
            assert_eq!(w.paints(node), paints + 1, "{name}: painted when shown");
            // The resize marks that Paint too: the wake itself fired, back
            // in view (F-620).
            assert_eq!(
                w.phases.wake_stats().fired,
                fired + 1,
                "{name}: fired when shown"
            );
            assert_eq!(w.next(), None, "{name}: its Paint asked nothing");
            w.frame(Duration::from_secs(2) + 8 * MS);
            assert_eq!(w.paints(node), paints + 1, "{name}: once");
        }
    }
}

/// A hidden wake that is asked again comes back when shown: a seconds
/// clock hidden past its tick ticks again from the showing frame, and an
/// every-frame waker takes every frame again.
#[test]
fn a_hidden_wake_asked_again_resumes_when_shown() {
    let mut w = W::new();
    let gate = w.gate();
    let clock = w.mount_under(Some(gate), Ask::NextSecond);
    w.frame(Duration::ZERO);
    assert_eq!(w.next(), Some(Duration::from_secs(1)));
    w.show(gate, false);
    w.frame(500 * MS);
    assert_eq!(w.next(), None, "hidden");
    w.frame(Duration::from_millis(1_500));
    let paints = w.paints(clock);
    w.show(gate, true);
    w.frame(Duration::from_millis(2_500));
    assert_eq!(w.paints(clock), paints + 1, "painted when shown");
    assert_eq!(w.next(), Some(Duration::from_secs(3)), "back in view");
    w.frame(Duration::from_secs(3));
    assert_eq!(w.paints(clock), paints + 2, "it ticks");
    assert_eq!(w.next(), Some(Duration::from_secs(4)));

    let mut w = W::new();
    let gate = w.gate();
    let every = w.mount_under(Some(gate), Ask::NextFrame);
    w.frame(Duration::ZERO);
    w.show(gate, false);
    w.frame(8 * MS);
    w.frame(16 * MS);
    let paints = w.paints(every);
    w.show(gate, true);
    for frame in 3..=5 {
        w.frame(frame * 8 * MS);
    }
    assert_eq!(w.paints(every), paints + 3, "every frame again");
    assert_eq!(w.next(), Some(40 * MS));
}

/// A wake hidden under a scroll port (port, gate, waker), then scrolled in
/// a sampled frame past its time with its kept origin, (10, 20) in the
/// port, still inside it: the scroll's re-cull keeps it culled, so no
/// frame comes for it and no Paint runs. Shown again past its time, it
/// fires in the showing frame, once (F-620).
#[test]
fn a_hidden_wake_scrolled_past_its_time_stays_culled() {
    let mut w = W::new();
    let port = w.port(30.0);
    let gate = w.gate_under(port);
    let node = w.mount_under(Some(gate), Ask::At(Duration::from_secs(1)));
    w.frame(Duration::ZERO);
    assert_eq!(w.next(), Some(Duration::from_secs(1)), "pending in view");
    w.show(gate, false);
    w.frame(100 * MS);
    assert_eq!(w.next(), None, "hidden: culled");
    let paints = w.paints(node);
    w.scroll(port, 10.0);
    w.frame(Duration::from_millis(1_100));
    assert_eq!(w.next(), None, "hidden, scrolled: culled");
    assert_eq!(w.paints(node), paints, "hidden, scrolled: no Paint");
    w.frame(Duration::from_millis(1_200));
    assert_eq!(w.paints(node), paints, "hidden: no Paint past its time");
    w.set_ask(node, Ask::Nothing, false);
    w.show(gate, true);
    let fired = w.phases.wake_stats().fired;
    w.frame(Duration::from_secs(2));
    assert_eq!(w.paints(node), paints + 1, "painted when shown");
    assert_eq!(w.phases.wake_stats().fired, fired + 1, "fired when shown");
    assert_eq!(w.next(), None, "its Paint asked nothing");
}

/// A `Duration::MAX` ask (a good-till-cancelled ticket's) saturates to a
/// wake never due: it stays pending, and no frame, however late, fires it
/// (F-620).
#[test]
fn a_duration_max_ask_stays_pending_and_never_comes_due() {
    let mut w = W::new();
    let node = w.mount(Ask::At(Duration::MAX));
    w.frame(Duration::ZERO);
    let far = w.next().expect("pending, never due");
    assert!(far > Duration::from_hours(100 * 365 * 24), "{far:?}");
    assert_eq!(w.wake(node), Some(far));
    for hours in 1..=4 {
        w.frame(Duration::from_hours(hours));
    }
    assert_eq!(w.paints(node), 1, "the mount's Paint alone");
    assert_eq!(w.phases.wake_stats().fired, 0, "never fired");
    assert_eq!(w.next(), Some(far), "still pending");
}

/// A wake first asked while its node is hidden (its Paint ran in the
/// hiding frame) turns pending culled: it asks for no frame.
#[test]
fn a_wake_first_asked_while_hidden_is_culled() {
    let mut w = W::new();
    let gate = w.gate();
    let node = w.mount_under(Some(gate), Ask::Nothing);
    w.frame(Duration::ZERO);
    let climbs = w.phases.wake_stats().climbs;
    w.set_ask(node, Ask::NextFrame, false);
    w.show(gate, false);
    w.frame(8 * MS);
    assert_eq!(w.paints(node), 2, "the hiding frame paints it");
    assert_eq!(w.phases.wake_stats().climbs - climbs, 1, "tested once");
    assert_eq!(w.next(), None, "pending, culled");
    w.frame(16 * MS);
    assert_eq!(w.paints(node), 2);
}

/// No entry pending, a scroll tests no view: the cull sync runs only for
/// pending entries.
#[test]
fn a_scroll_with_nothing_pending_climbs_nothing() {
    let mut w = W::new();
    let port = w.port(20.0);
    w.mount_under(Some(port), Ask::Nothing);
    w.frame(Duration::ZERO);
    for frame in 1..=8u16 {
        w.scroll(port, 10.0 * f32::from(frame));
        w.frame(u32::from(frame) * 8 * MS);
    }
    assert_eq!(w.phases.wake_stats().climbs, 0);
}

/// A plain recheck (the incremental oracle's) reads the last sampled
/// frame's time: a time-drawing node's records match it.
#[test]
fn a_plain_recheck_reads_the_last_sample() {
    let mut w = W::new();
    let clock = w.mount(Ask::NextSecond);
    w.frame(Duration::from_millis(1_200));
    assert!(w.phases.recheck_paint().is_empty(), "drawn at 1.2 s");
    assert_eq!(w.phases.recheck_paint_at(at(&w, Duration::ZERO)), [clock]);
    assert!(w.phases.recheck_paint().is_empty(), "the sample is kept");
}

/// An ask from a node mounted without `WAKES` stops a debug build (a
/// release build drops and counts it).
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "mounted without NodeFlags::WAKES")]
fn an_ask_from_a_node_without_wakes_stops_a_debug_build() {
    let mut w = W::new();
    {
        let mut lease = w.phases.lease();
        let root = lease.root();
        let spec = MountSpec::new(NodeKind::new(3)).segment(SegmentSpec {
            overlay: false,
            root: true,
        });
        let body = Waker::new(w.start, Ask::At(Duration::from_secs(1)));
        lease
            .mount(Some(root), At::End, spec, body)
            .expect("mounts");
    }
    w.frame(Duration::ZERO);
}

/// A Paint after Props that raises the earliest wake leaves it exact by
/// the frame's end (a debug build checks every frame).
#[test]
fn a_paint_after_props_leaves_the_earliest_exact() {
    let mut w = W::new();
    let node = w.mount(Ask::At(Duration::from_secs(1)));
    w.mount(Ask::At(Duration::from_secs(2)));
    w.frame(Duration::ZERO);
    let paints = w.paints(node);
    w.set_ask(node, Ask::At(Duration::from_secs(3)), false);
    w.props(node);
    w.frame(MS);
    assert_eq!(w.paints(node), paints + 1, "painted after its Props");
    assert!(!w.phases.tree.wakes.stale, "settled in the frame");
    assert_eq!(w.next(), Some(Duration::from_secs(2)));
}

/// An unsampled frame fires no wake, due or not, and its Props scroll
/// takes back no due wake: its time is the last sampled frame's, and
/// only a sampled frame fires.
#[test]
fn an_unsampled_frame_fires_no_due_wake() {
    let mut w = W::new();
    let port = w.port(20.0);
    let node = w.mount(Ask::At(5 * MS));
    let hidden = w.mount_under(Some(port), Ask::At(5 * MS));
    w.frame(Duration::ZERO);
    w.scroll(port, 200.0);
    w.frame(MS);
    // At 10 ms the node's wake fires and its Paint restates it (due every
    // frame); the hidden one's waits.
    w.frame(10 * MS);
    assert_eq!((w.paints(node), w.paints(hidden)), (2, 1), "hidden: culled");
    let (paints, fired) = (w.paints(node), w.phases.wake_stats().fired);
    // Unsampled: neither the due wake nor the one scrolled back fires.
    w.scroll(port, 0.0);
    for _ in 0..2 {
        w.delta.reset();
        w.phases.frame(false, &mut w.delta);
    }
    assert_eq!((w.paints(node), w.paints(hidden)), (paints, 1));
    assert_eq!(w.phases.wake_stats().fired, fired);
    w.frame(20 * MS);
    assert_eq!((w.paints(node), w.paints(hidden)), (paints + 1, 2));
}
