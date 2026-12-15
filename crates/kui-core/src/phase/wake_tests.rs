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
/// `y` and which places its child at `child_y`, counting its Paints.
/// With `paint_first`, its Props asks for its Paint too, before its
/// scroll (`Some(true)`) or after it; with `twice`, it changes its child
/// offset twice, the last change to `y`.
struct Port {
    y: f32,
    child_y: f32,
    paint_first: Option<bool>,
    twice: bool,
    paints: u32,
}

impl Port {
    const fn new(child_y: f32) -> Self {
        Self {
            y: 0.0,
            child_y,
            paint_first: None,
            twice: false,
            paints: 0,
        }
    }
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
        if self.paint_first == Some(true) {
            cx.request_paint();
        }
        if self.twice {
            cx.set_child_offset(0.0, -self.y - 1.0);
        }
        cx.set_child_offset(0.0, -self.y);
        if self.paint_first == Some(false) {
            cx.request_paint();
        }
        if let Some(row0) = cx.row(0) {
            let mut row = RowLocal::new(None, RowKind::Scroll).with_translation(0.0, -self.y);
            row.params = [0.0, 0.0, 200.0, 100.0];
            cx.delta().write_row(row0, row);
        }
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.paints += 1;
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
        let root = self.phases.lease().root();
        self.port_under(root, child_y)
    }

    /// A port under `parent` with its child placed at `child_y`.
    fn port_under(&mut self, parent: NodeId, child_y: f32) -> NodeId {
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
        lease
            .mount(Some(parent), At::End, spec, Port::new(child_y))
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

    /// Set what `port`'s Props does beside its scroll: see [`Port`].
    fn port_asks(&mut self, port: NodeId, paint_first: Option<bool>, twice: bool) {
        let mut lease = self.phases.lease();
        let body = lease.body_mut::<Port>(port).expect("a port");
        body.paint_first = paint_first;
        body.twice = twice;
    }

    fn port_paints(&self, port: NodeId) -> u32 {
        self.phases.body::<Port>(port).expect("a port").paints
    }

    /// The nodes, by index, of the last two changes logged as scrolls,
    /// the latest last (F-630).
    fn logged(&mut self) -> [u32; 2] {
        let epoch = self.phases.tree.offset_epoch;
        let wakes = &mut self.phases.tree.wakes;
        let seen = std::mem::replace(&mut wakes.seen_epoch, epoch - 2);
        let ports = wakes.scrolled_since(epoch).expect("two changes");
        wakes.seen_epoch = seen;
        ports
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

/// A 200-point-wide box of `height` points that places its child at
/// (10, 50): as a clip (a child row), a height under 50 clips it out.
struct Clip {
    height: f32,
}

impl Body for Clip {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if let Some(child) = cx.first_child() {
            let _ = cx.measure(child, cx.constraints());
        }
        Size::new(200.0, self.height)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, 10.0, 50.0);
        }
    }
}

/// A 10 × 10 box that places every child at (`x`, 0), past its own
/// bounds (it clips nothing), each measured in its own loose constraints.
struct Offset {
    x: f32,
}

impl Body for Offset {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let loose = cx.constraints().loosen();
        let mut child = cx.first_child();
        while let Some(at) = child {
            let _ = cx.measure(at, loose);
            child = cx.next_sibling(at);
        }
        Size::new(10.0, 10.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.place(at, self.x, 0.0);
            child = cx.next_sibling(at);
        }
    }
}

/// A plain node whose width alternates with `wide`: it resizes, and
/// nothing else moves.
struct Label {
    wide: bool,
}

impl Body for Label {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(if self.wide { 41.0 } else { 40.0 }, 12.0)
    }
}

/// A 200 × 20 clip that places its children in a column 16 points apart:
/// a third child is out of view.
struct Column;

impl Body for Column {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let _ = cx.stack();
        Size::new(200.0, 20.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        let mut y = 0.0;
        while let Some(at) = child {
            cx.place(at, 0.0, y);
            y += 16.0;
            child = cx.next_sibling(at);
        }
    }
}

/// A segment root's spec of `kind`, a clip (one child row) when `clips`.
fn drawn(kind: u16, clips: bool) -> MountSpec {
    let spec = MountSpec::new(NodeKind::new(kind)).segment(SegmentSpec {
        overlay: false,
        root: true,
    });
    if clips {
        MountSpec {
            rows: 1,
            ..spec.child_row(0)
        }
    } else {
        spec
    }
}

impl W {
    /// A [`Clip`] of `height` under the root, a clip when `clips`.
    fn clip_as(&mut self, height: f32, clips: bool) -> NodeId {
        let root = self.phases.root();
        self.clip_under(root, height, clips)
    }

    fn clip_under(&mut self, parent: NodeId, height: f32, clips: bool) -> NodeId {
        let mut lease = self.phases.lease();
        lease
            .mount(Some(parent), At::End, drawn(6, clips), Clip { height })
            .expect("the clip mounts")
    }

    fn clip(&mut self, height: f32) -> NodeId {
        self.clip_as(height, true)
    }

    fn set_height(&mut self, clip: NodeId, height: f32) {
        let mut lease = self.phases.lease();
        lease.body_mut::<Clip>(clip).expect("a clip").height = height;
        lease.dirty(clip, LaneBits::from_bits(1 << MEASURE));
    }

    fn offset(&mut self, x: f32) -> NodeId {
        let root = self.phases.root();
        self.offset_under(root, x)
    }

    fn offset_under(&mut self, parent: NodeId, x: f32) -> NodeId {
        let mut lease = self.phases.lease();
        lease
            .mount(
                Some(parent),
                At::End,
                MountSpec::new(NodeKind::new(7)),
                Offset { x },
            )
            .expect("the box mounts")
    }

    fn set_x(&mut self, offset: NodeId, x: f32) {
        let mut lease = self.phases.lease();
        lease.body_mut::<Offset>(offset).expect("an offset box").x = x;
        lease.dirty(offset, LaneBits::from_bits(1 << PLACE));
    }

    /// A node under `parent` that paints and holds no wake: a move of it
    /// is listed in `paint_moved`.
    fn painter(&mut self, parent: NodeId) -> NodeId {
        let mut lease = self.phases.lease();
        lease
            .mount(Some(parent), At::End, drawn(9, false), Plain)
            .expect("the painter mounts")
    }

    /// A [`Column`] under the root.
    fn column(&mut self) -> NodeId {
        let mut lease = self.phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, drawn(10, true), Column)
            .expect("the column mounts")
    }

    fn label(&mut self) -> NodeId {
        let mut lease = self.phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(8)),
                Label { wide: false },
            )
            .expect("the label mounts")
    }

    fn widen(&mut self, label: NodeId, wide: bool) {
        let mut lease = self.phases.lease();
        lease.body_mut::<Label>(label).expect("a label").wide = wide;
        lease.dirty(label, LaneBits::from_bits(1 << MEASURE));
    }

    fn climbs(&self) -> u64 {
        self.phases.wake_stats().climbs
    }

    /// `count` wakes under the root, nine seconds out: pending entries a
    /// scoped re-cull spares, so its walks have a budget
    /// (`RECULL_WALK_PER_SPARED` visits each), and none is the earliest
    /// while an earlier one is in view.
    fn far(&mut self, count: usize) {
        for _ in 0..count {
            self.mount(Ask::At(secs(9)));
        }
    }

    /// The nodes the scoped re-cull's walks visited so far.
    fn walked(&self) -> u64 {
        self.phases.wake_stats().walked
    }

    /// The wake entries in `node`'s subtree.
    fn below(&self, node: NodeId) -> u32 {
        self.phases.tree.wakes.below(node)
    }

    /// The one-shots' hidden checks run so far.
    const fn checks(&self) -> u32 {
        self.phases.tree.anim.table.hidden_checks
    }

    /// Start an hour-long one-shot on `node`.
    fn shot(&mut self, node: NodeId) {
        assert!(self.phases.lease().retarget_track(
            node,
            0,
            Activity::Decorative,
            0.0,
            1.0,
            Duration::from_hours(1),
            Curve::Linear,
        ));
    }
}

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// F-621: a node that resizes or moves with no wake below it tests no
/// pending wake's view.
#[test]
fn a_resize_or_move_far_from_every_wake_tests_none() {
    let mut w = W::new();
    for _ in 0..3 {
        w.mount(Ask::At(secs(1)));
    }
    let label = w.label();
    let offset = w.offset(0.0);
    w.painter(offset);
    w.frame(Duration::ZERO);
    let climbs = w.climbs();
    for frame in 2..8_u32 {
        w.widen(label, frame.is_multiple_of(2));
        w.set_x(offset, frame as f32);
        w.frame(frame * MS);
        assert_eq!(w.phases.layout.resized, [label], "frame {frame}");
        assert_eq!(w.phases.layout.paint_moved.len(), 1, "frame {frame}");
    }
    assert_eq!(w.climbs(), climbs, "no wake is under the label or the box");
    assert_eq!(w.next(), Some(secs(1)));
}

/// F-621: a move of a wake's ancestor (not of the wake's node) culls the
/// wake it carries out of view, and carries it back; a moved node's
/// wakes are each tested once.
#[test]
fn a_moved_ancestor_re_culls_the_wakes_below() {
    let mut w = W::new();
    let port = w.port(20.0);
    let inner = w.plain(port);
    let node = w.mount_under(Some(inner), Ask::At(secs(1)));
    w.mount(Ask::At(secs(2)));
    w.far(2);
    w.frame(Duration::ZERO);
    assert_eq!(w.next(), Some(secs(1)));
    let climbs = w.climbs();
    w.place_child(port, 200.0);
    w.frame(100 * MS);
    assert_eq!(
        w.phases.layout.moved,
        [inner],
        "the wake's node did not move"
    );
    assert_eq!(w.next(), Some(secs(2)), "culled by the move");
    assert_eq!(w.climbs(), climbs + 1, "the one wake below, once");
    w.set_ask(node, Ask::Nothing, false);
    w.place_child(port, 20.0);
    w.frame(Duration::from_millis(1_500));
    assert_eq!(w.paints(node), 2, "moved back past its time: painted");
}

/// F-621: a clip that shrinks culls the wake under it; grown back, the
/// wake comes back. A size bounds its descendants' view through a clip.
#[test]
fn a_resized_clip_re_culls_the_wakes_below() {
    let mut w = W::new();
    let clip = w.clip(100.0);
    let node = w.mount_under(Some(clip), Ask::At(secs(1)));
    w.frame(Duration::ZERO);
    assert_eq!(w.next(), Some(secs(1)));
    w.set_height(clip, 40.0);
    w.frame(100 * MS);
    assert_eq!(
        w.phases.layout.resized,
        [clip],
        "the wake's node kept its size"
    );
    assert_eq!(w.next(), None, "clipped out");
    w.set_height(clip, 100.0);
    w.frame(200 * MS);
    assert_eq!(w.next(), Some(secs(1)), "back in view");
    assert_eq!(w.paints(node), 1);
}

/// F-621: a clip two levels above a wake culls it when it shrinks; grown
/// back after the wake's time, the wake is due and in view again and
/// paints in that frame. The clip's walk tests the one wake below it.
#[test]
fn a_clip_two_levels_up_culls_and_brings_back_a_due_wake() {
    let mut w = W::new();
    let clip = w.clip(100.0);
    let inner = w.plain(clip);
    let node = w.mount_under(Some(inner), Ask::At(secs(1)));
    w.mount(Ask::At(secs(2)));
    w.far(2);
    w.frame(Duration::ZERO);
    let climbs = w.climbs();
    w.set_height(clip, 40.0);
    w.frame(100 * MS);
    assert_eq!(w.phases.layout.resized, [clip]);
    assert_eq!(w.next(), Some(secs(2)), "clipped out");
    assert_eq!(w.climbs(), climbs + 1, "the one wake below, once");
    w.set_ask(node, Ask::Nothing, false);
    w.set_height(clip, 100.0);
    w.frame(Duration::from_millis(1_500));
    assert_eq!(w.paints(node), 2, "back in view past its time: painted");
    assert_eq!(w.climbs(), climbs + 2);
}

/// F-621: a box that clips nothing bounds no descendant's view: its
/// resize tests no wake below it.
#[test]
fn a_resized_box_that_clips_nothing_tests_no_wake_below() {
    let mut w = W::new();
    let boxed = w.clip_as(100.0, false);
    w.mount_under(Some(boxed), Ask::At(secs(1)));
    w.mount(Ask::At(secs(2)));
    w.frame(Duration::ZERO);
    let climbs = w.climbs();
    w.set_height(boxed, 40.0);
    w.frame(100 * MS);
    assert_eq!(w.phases.layout.resized, [boxed]);
    assert_eq!(w.next(), Some(secs(1)), "nothing clips it");
    assert_eq!(w.climbs(), climbs);
}

/// F-621: a moved node and a moved descendant test the wake below both
/// once: the ancestor's walk steps over the descendant, whose own listing
/// walks it.
#[test]
fn a_moved_node_and_its_moved_descendant_test_each_wake_once() {
    let mut w = W::new();
    let outer = w.offset(0.0);
    let inner = w.offset_under(outer, 0.0);
    w.mount_under(Some(inner), Ask::At(secs(1)));
    w.mount(Ask::At(secs(2)));
    w.mount(Ask::At(secs(3)));
    w.far(3);
    w.frame(Duration::ZERO);
    let climbs = w.climbs();
    w.set_x(outer, 200.0);
    w.set_x(inner, 200.0);
    w.frame(MS);
    assert_eq!(w.phases.layout.paint_moved.len(), 2, "the box and the wake");
    assert_eq!(w.next(), Some(secs(2)), "moved past the window");
    assert_eq!(w.climbs(), climbs + 1);
}

/// F-621: a clip that moves and resizes in one frame tests the wake below
/// it once: its move's walk covers its resize's.
#[test]
fn a_clip_that_moves_and_resizes_tests_its_wake_once() {
    let mut w = W::new();
    let shift = w.offset(0.0);
    let clip = w.clip_under(shift, 100.0, true);
    w.mount_under(Some(clip), Ask::At(secs(1)));
    w.mount(Ask::At(secs(2)));
    w.mount(Ask::At(secs(3)));
    w.frame(Duration::ZERO);
    let climbs = w.climbs();
    w.set_x(shift, 5.0);
    w.set_height(clip, 40.0);
    w.frame(MS);
    assert_eq!(
        (
            &w.phases.layout.paint_moved[..],
            &w.phases.layout.resized[..]
        ),
        (&[clip][..], &[clip][..])
    );
    assert_eq!(w.next(), Some(secs(2)), "clipped out");
    assert_eq!(w.climbs(), climbs + 1);
}

/// F-621: a new viewport tests every pending wake: a wake placed past a
/// box that does not resize leaves the view when the window narrows. The
/// whole pass records the viewport it tested at: a later move far from
/// the wake tests nothing.
#[test]
fn a_new_viewport_re_culls_every_wake() {
    let mut w = W::new();
    let offset = w.offset(150.0);
    w.mount_under(Some(offset), Ask::At(secs(1)));
    let shift = w.offset(0.0);
    let group = w.plain(shift);
    w.painter(group);
    w.frame(Duration::ZERO);
    assert_eq!(w.next(), Some(secs(1)));
    w.phases.set_viewport(100, 240, 1.0);
    w.frame(100 * MS);
    assert_eq!(w.next(), None, "past the narrower window");
    let climbs = w.climbs();
    w.frame(120 * MS);
    w.set_x(shift, 5.0);
    w.frame(140 * MS);
    assert_eq!(w.phases.layout.paint_moved, [group]);
    assert_eq!(w.climbs(), climbs, "tested at this viewport already");
    w.phases.set_viewport(320, 240, 1.0);
    w.frame(200 * MS);
    assert_eq!(w.next(), Some(secs(1)), "in view again");
}

/// F-621: a new scale over the same logical viewport keeps the culling
/// exact: a wake past the window stays culled, and comes back when moved
/// in.
#[test]
fn a_new_scale_alone_keeps_the_culling_exact() {
    let mut w = W::new();
    let offset = w.offset(400.0);
    w.mount_under(Some(offset), Ask::At(secs(1)));
    w.mount(Ask::At(secs(2)));
    w.frame(Duration::ZERO);
    assert_eq!(w.next(), Some(secs(2)), "past the window");
    let climbs = w.climbs();
    w.phases.set_viewport(640, 480, 2.0);
    w.frame(100 * MS);
    assert_eq!(w.next(), Some(secs(2)), "still past it");
    assert_eq!(w.climbs(), climbs + 2, "each measured wake, listed");
    w.set_x(offset, 0.0);
    w.frame(200 * MS);
    assert_eq!(w.next(), Some(secs(1)), "moved in");
}

/// F-621: a wake hidden inside a clip and shown again is tested by its own
/// listing each time (a hide or a show lists each node of the subtree).
#[test]
fn a_wake_shown_again_inside_a_clip_comes_back() {
    let mut w = W::new();
    let clip = w.clip(100.0);
    let gate = w.gate_under(clip);
    let node = w.mount_under(Some(gate), Ask::At(secs(1)));
    w.mount(Ask::At(secs(2)));
    w.frame(Duration::ZERO);
    let climbs = w.climbs();
    w.show(gate, false);
    w.frame(100 * MS);
    assert_eq!(w.phases.layout.resized, [node]);
    assert_eq!(w.next(), Some(secs(2)), "hidden");
    w.show(gate, true);
    w.frame(200 * MS);
    assert_eq!(w.next(), Some(secs(1)), "shown");
    assert_eq!(w.climbs(), climbs + 2, "its own listing, each time");
}

/// F-621: one frame that hides a wake and shows another tests each once.
#[test]
fn a_hide_and_a_show_in_one_frame_test_each_wake_once() {
    let mut w = W::new();
    let (first_gate, second_gate) = (w.gate(), w.gate());
    let first = w.mount_under(Some(first_gate), Ask::At(secs(1)));
    let second = w.mount_under(Some(second_gate), Ask::At(secs(2)));
    w.mount(Ask::At(secs(3)));
    w.frame(Duration::ZERO);
    w.show(second_gate, false);
    w.frame(MS);
    assert_eq!(w.next(), Some(secs(1)));
    let climbs = w.climbs();
    w.show(first_gate, false);
    w.show(second_gate, true);
    w.frame(2 * MS);
    assert_eq!(w.phases.layout.resized.len(), 2, "{first:?} and {second:?}");
    assert_eq!(
        w.next(),
        Some(secs(2)),
        "the first hidden, the second shown"
    );
    assert_eq!(w.climbs(), climbs + 2);
}

/// F-621: a wake mounted late under nodes that held none counts in each
/// of them: a move of the chain's top tests it.
#[test]
fn a_wake_mounted_late_under_a_chain_counts_in_each_node() {
    let mut w = W::new();
    let offset = w.offset(0.0);
    let top = w.plain(offset);
    let mid = w.plain(top);
    w.mount(Ask::At(secs(2)));
    w.far(2);
    w.frame(Duration::ZERO);
    assert_eq!((w.below(top), w.below(mid)), (0, 0));
    w.mount_under(Some(mid), Ask::At(secs(1)));
    w.frame(MS);
    assert_eq!((w.below(offset), w.below(top), w.below(mid)), (1, 1, 1));
    assert_eq!(w.next(), Some(secs(1)));
    let climbs = w.climbs();
    w.set_x(offset, 400.0);
    w.frame(2 * MS);
    assert_eq!(w.phases.layout.paint_moved, [top]);
    assert_eq!(w.next(), Some(secs(2)), "moved past the window");
    assert_eq!(w.climbs(), climbs + 1);
}

/// F-621: an unmounted wake leaves its ancestors' counts: a move of the
/// group it left tests no wake.
#[test]
fn an_unmounted_wake_leaves_its_ancestors_counts() {
    let mut w = W::new();
    let shift = w.offset(0.0);
    let group = w.plain(shift);
    let waker = w.mount_under(Some(group), Ask::At(secs(1)));
    w.painter(group);
    w.mount(Ask::At(secs(2)));
    w.frame(Duration::ZERO);
    let root = w.phases.root();
    assert_eq!((w.below(root), w.below(shift), w.below(group)), (2, 1, 1));
    w.phases.lease().unmount(waker).expect("unmounts");
    w.frame(MS);
    assert_eq!((w.below(root), w.below(shift), w.below(group)), (1, 0, 0));
    let climbs = w.climbs();
    w.set_x(shift, 5.0);
    w.frame(2 * MS);
    assert_eq!(w.phases.layout.paint_moved, [group]);
    assert_eq!(w.climbs(), climbs, "no wake below the group");
}

/// F-621: a node mounted in a freed slot holds no wake: a move of it
/// tests none.
#[test]
fn a_node_in_a_freed_slot_holds_no_wake() {
    let mut w = W::new();
    let shift = w.offset(0.0);
    let group = w.plain(shift);
    let waker = w.mount_under(Some(group), Ask::At(secs(1)));
    w.mount(Ask::At(secs(2)));
    w.frame(Duration::ZERO);
    w.phases.lease().unmount(group).expect("unmounts");
    let reused = w.plain(shift);
    w.painter(reused);
    assert!(
        [group.index(), waker.index()].contains(&reused.index()),
        "a freed slot"
    );
    w.frame(MS);
    assert_eq!(w.below(reused), 0);
    let climbs = w.climbs();
    w.set_x(shift, 5.0);
    w.frame(2 * MS);
    assert_eq!(w.phases.layout.paint_moved, [reused]);
    assert_eq!(w.climbs(), climbs, "no wake below the new box");
}

/// F-621: a reorder that moves a wake in its clip re-culls it.
#[test]
fn a_sibling_reorder_re_culls_the_wake_it_moves() {
    let mut w = W::new();
    let column = w.column();
    let node = w.mount_under(Some(column), Ask::At(secs(1)));
    w.painter(column);
    w.painter(column);
    w.mount(Ask::At(secs(2)));
    w.frame(Duration::ZERO);
    assert_eq!(w.next(), Some(secs(1)));
    let climbs = w.climbs();
    w.phases.lease().move_to(node, At::End).expect("moves");
    w.frame(MS);
    assert_eq!(w.next(), Some(secs(2)), "third in the column: clipped out");
    assert_eq!(w.climbs(), climbs + 1);
    w.phases.lease().move_to(node, At::Start).expect("moves");
    w.frame(2 * MS);
    assert_eq!(w.next(), Some(secs(1)), "first again");
}

/// F-621: a frame that moves a wake out of its port and scrolls it back
/// in leaves it in view: the scroll re-tests the wakes below the port,
/// the moved one included (here every pending wake: the whole pass).
#[test]
fn a_move_and_a_scroll_in_one_frame_leave_the_culling_exact() {
    let mut w = W::new();
    let port = w.port(20.0);
    let node = w.mount_under(Some(port), Ask::At(secs(1)));
    w.mount(Ask::At(secs(2)));
    w.frame(Duration::ZERO);
    w.place_child(port, 200.0);
    w.scroll(port, 150.0);
    w.frame(100 * MS);
    assert_eq!(w.next(), Some(secs(1)), "at 50 in the port");
    w.set_ask(node, Ask::Nothing, false);
    w.frame(secs(1));
    assert_eq!(w.paints(node), 2);
}

/// F-621: the lists' bound: `RECULL_LIST_PER_WAKE` listed nodes a
/// pending wake take the scoped re-cull, one more the whole one.
#[test]
fn long_lists_take_the_whole_re_cull() {
    let bound = super::RECULL_LIST_PER_WAKE;
    for (painters, tested) in [(bound, 0), (bound + 1, 1)] {
        let mut w = W::new();
        w.mount(Ask::At(secs(1)));
        let offset = w.offset(0.0);
        for _ in 0..painters {
            w.painter(offset);
        }
        w.frame(Duration::ZERO);
        let climbs = w.climbs();
        w.set_x(offset, 5.0);
        w.frame(MS);
        assert_eq!(w.phases.layout.paint_moved.len(), painters);
        assert_eq!(w.climbs(), climbs + tested, "{painters} listed");
    }
}

/// F-621: a moved node holding as many wake entries as are pending takes
/// the whole re-cull (the wakes elsewhere are tested too), with no walk;
/// holding fewer, the scoped one.
#[test]
fn a_move_reaching_every_pending_wake_takes_the_whole_re_cull() {
    for (idle, tested) in [(true, 5), (false, 2)] {
        let mut w = W::new();
        let shift = w.offset(0.0);
        let group = w.plain(shift);
        for _ in 0..2 {
            w.mount_under(Some(group), Ask::At(secs(1)));
        }
        if idle {
            for _ in 0..4 {
                w.mount_under(Some(group), Ask::Nothing);
            }
        }
        w.mount(Ask::At(secs(2)));
        w.far(2);
        w.frame(Duration::ZERO);
        assert_eq!(w.phases.tree.wakes.pending, 5);
        let (climbs, walked) = (w.climbs(), w.walked());
        w.set_x(shift, 400.0);
        w.frame(MS);
        assert_eq!(w.phases.layout.paint_moved, [group]);
        assert_eq!(w.next(), Some(secs(2)), "moved past the window");
        assert_eq!(w.climbs(), climbs + tested, "an idle entry: {idle}");
        let walk = if idle { 0 } else { 3 };
        assert_eq!(w.walked(), walked + walk, "the group and its wakes");
    }
}

/// F-621: the walks' budget: `RECULL_WALK_PER_SPARED` visits a spared
/// test (here the group, its wake and its painters, beside four wakes
/// elsewhere) take the scoped re-cull; one more, the whole one after the
/// wake the walk tested.
#[test]
fn a_walk_past_its_budget_takes_the_whole_re_cull() {
    let spared = 4;
    let budget = spared * super::RECULL_WALK_PER_SPARED;
    for (painters, tested) in [(budget - 2, 1), (budget - 1, 2 + spared)] {
        let mut w = W::new();
        let shift = w.offset(0.0);
        let group = w.plain(shift);
        w.mount_under(Some(group), Ask::At(secs(1)));
        for _ in 0..painters {
            w.painter(group);
        }
        for _ in 0..spared {
            w.mount(Ask::At(secs(2)));
        }
        w.frame(Duration::ZERO);
        let (climbs, walked) = (w.climbs(), w.walked());
        w.set_x(shift, 400.0);
        w.frame(MS);
        assert_eq!(w.phases.layout.paint_moved, [group]);
        assert_eq!(w.next(), Some(secs(2)), "moved past the window");
        assert_eq!(w.climbs(), climbs + tested as u64, "{painters} painters");
        assert_eq!(w.walked(), walked + budget as u64, "the whole budget");
    }
}

/// F-621: a viewport changed and changed back between two frames owes no
/// re-cull: the pending wake was tested at the viewport in place, so a
/// later move far from it tests nothing.
#[test]
fn a_viewport_changed_and_changed_back_owes_no_re_cull() {
    let mut w = W::new();
    let shift = w.offset(0.0);
    let group = w.plain(shift);
    w.painter(group);
    w.mount(Ask::At(secs(1)));
    w.frame(Duration::ZERO);
    let climbs = w.climbs();
    w.phases.set_viewport(100, 240, 1.0);
    w.phases.set_viewport(320, 240, 1.0);
    w.frame(MS);
    assert_eq!(w.next(), Some(secs(1)));
    w.set_x(shift, 5.0);
    w.frame(2 * MS);
    assert_eq!(w.phases.layout.paint_moved, [group]);
    assert_eq!(w.climbs(), climbs, "no view test");
}

/// F-621: a hidden clip lists each node it hid: each wake below it is
/// tested once, by its own listing, and the clip is not walked.
#[test]
fn a_hidden_clip_tests_each_wake_it_hid_once() {
    let mut w = W::new();
    let gate = w.gate();
    let clip = w.clip_under(gate, 100.0, true);
    let group = w.offset_under(clip, 0.0);
    for _ in 0..2 {
        w.mount_under(Some(group), Ask::At(secs(1)));
    }
    for _ in 0..2 {
        w.mount(Ask::At(secs(2)));
    }
    w.frame(Duration::ZERO);
    assert_eq!(w.next(), Some(secs(1)));
    let (climbs, walked) = (w.climbs(), w.walked());
    w.show(gate, false);
    w.frame(MS);
    assert_eq!(w.next(), Some(secs(2)), "hidden");
    assert_eq!(
        (w.climbs(), w.walked()),
        (climbs + 2, walked),
        "their own listings"
    );
}

/// F-621: an unmounted subtree takes all its wake entries off its
/// ancestors' counts: a move of the box it left tests no wake.
#[test]
fn an_unmounted_subtree_takes_its_wakes_off_its_ancestors() {
    let mut w = W::new();
    let shift = w.offset(0.0);
    let group = w.plain(shift);
    let inner = w.plain(group);
    for _ in 0..2 {
        w.mount_under(Some(inner), Ask::At(secs(1)));
    }
    w.painter(group);
    w.mount(Ask::At(secs(2)));
    w.frame(Duration::ZERO);
    let root = w.phases.root();
    assert_eq!((w.below(root), w.below(shift), w.below(group)), (3, 2, 2));
    w.phases.lease().unmount(inner).expect("unmounts");
    w.frame(MS);
    assert_eq!((w.below(root), w.below(shift), w.below(group)), (1, 0, 0));
    let climbs = w.climbs();
    w.set_x(shift, 5.0);
    w.frame(2 * MS);
    assert_eq!(w.phases.layout.paint_moved, [group]);
    assert_eq!(w.climbs(), climbs, "no wake below the group");
}

/// F-621: a resize that neither hides nor shows runs no hidden check,
/// with an ambient loop (its visibility sync runs the check) or without;
/// a hide does, and a show with a one-shot hidden does.
#[test]
fn a_resize_alone_runs_no_hidden_check() {
    for with_loop in [false, true] {
        let mut w = W::new();
        let label = w.label();
        let gate = w.gate();
        let target = w.plain(gate);
        let root = w.phases.root();
        let looper = w.plain(root);
        w.frame(Duration::ZERO);
        w.shot(target);
        assert!(!with_loop || w.phases.lease().register_ambient(looper, 0, w.start));
        w.frame(MS);
        assert_eq!(w.phases.tree.has_ambient(), with_loop);
        let checks = w.checks();
        for frame in 2..8_u32 {
            w.widen(label, frame.is_multiple_of(2));
            w.frame(frame * MS);
            assert_eq!(w.phases.layout.resized, [label], "frame {frame}");
        }
        assert_eq!(w.checks(), checks, "loop {with_loop}: a resize alone");
        w.show(gate, false);
        w.frame(10 * MS);
        assert_eq!(w.checks(), checks + 1, "loop {with_loop}: hidden");
        assert!(
            with_loop || !w.phases.wants_frame_at(w.start + 20 * MS),
            "the shot asks none"
        );
        w.show(gate, true);
        w.frame(30 * MS);
        assert_eq!(w.checks(), checks + 2, "loop {with_loop}: shown");
        assert!(w.phases.wants_frame_at(w.start + 40 * MS), "the shot runs");
        // The flags are the frame's: resizes after them run none.
        for frame in 31..34_u32 {
            w.widen(label, frame.is_multiple_of(2));
            w.frame(frame * MS);
        }
        assert_eq!(w.checks(), checks + 2, "loop {with_loop}: resizes again");
    }
}

/// F-621: a frame whose layout only shows a new node runs no hidden
/// check while no one-shot is hidden, and runs it while one is.
#[test]
fn a_first_layout_runs_the_hidden_check_only_with_a_shot_hidden() {
    let mut w = W::new();
    let gate = w.gate();
    let target = w.plain(gate);
    w.frame(Duration::ZERO);
    w.shot(target);
    w.frame(MS);
    let checks = w.checks();
    let root = w.phases.root();
    w.plain(root);
    w.frame(2 * MS);
    assert!(w.phases.layout.shows, "a first layout");
    assert_eq!(w.checks(), checks, "none hidden: none to show");
    w.show(gate, false);
    w.frame(3 * MS);
    assert_eq!(w.checks(), checks + 1, "hidden");
    w.plain(root);
    w.frame(4 * MS);
    assert_eq!(w.checks(), checks + 2, "one hidden: a show may show it");
    assert!(!w.phases.wants_frame_at(w.start + 20 * MS), "still hidden");
}

/// F-621: a one-shot played on a node mounted under a hidden gate in
/// the same turn is checked after a layout that hides and shows nothing
/// (the registration marks the check), and asks no frame.
#[test]
fn a_shot_on_a_node_with_no_layout_is_checked_with_nothing_relaid() {
    let mut w = W::new();
    let gate = w.gate();
    w.show(gate, false);
    w.frame(Duration::ZERO);
    let checks = w.checks();
    let target = w.plain(gate);
    w.shot(target);
    w.frame(MS);
    assert!(!w.phases.layout.hides && !w.phases.layout.shows);
    assert_eq!(w.checks(), checks + 1);
    assert!(
        !w.phases.wants_frame_at(w.start + 20 * MS),
        "hidden: no frame"
    );
}

/// F-630: a scroll tests the pending wakes below its port alone: the
/// wakes elsewhere are not tested, and one scrolled out is culled, then
/// back in view.
#[test]
fn a_scroll_tests_only_the_wakes_below_its_port() {
    let mut w = W::new();
    let port = w.port(20.0);
    let group = w.plain(port);
    for _ in 0..3 {
        w.mount_under(Some(group), Ask::At(secs(1)));
    }
    w.far(8);
    w.frame(Duration::ZERO);
    assert_eq!(w.next(), Some(secs(1)));
    let (climbs, walked) = (w.climbs(), w.walked());
    w.scroll(port, 200.0);
    w.frame(MS);
    assert_eq!(w.climbs(), climbs + 3, "the three below the port");
    assert_eq!(w.walked(), walked + 5, "the port, its group, its wakes");
    assert_eq!(w.next(), Some(secs(9)), "scrolled out: culled");
    w.scroll(port, 0.0);
    w.frame(2 * MS);
    assert_eq!(w.climbs(), climbs + 6);
    assert_eq!(w.next(), Some(secs(1)), "scrolled back");
}

/// F-630: a port with no wake below it scrolls with wakes pending
/// elsewhere: no view is tested and nothing is walked.
#[test]
fn a_scroll_with_no_wake_below_tests_none() {
    let mut w = W::new();
    let port = w.port(20.0);
    w.painter(port);
    w.far(3);
    w.frame(Duration::ZERO);
    let (climbs, walked) = (w.climbs(), w.walked());
    for frame in 1..=4u16 {
        w.scroll(port, 10.0 * f32::from(frame));
        w.frame(u32::from(frame) * MS);
    }
    assert_eq!(w.climbs(), climbs, "no wake below the port");
    assert_eq!(w.walked(), walked, "no walk");
    assert_eq!(w.next(), Some(secs(9)));
}

/// F-630: a wake scrolled out past its time and scrolled back in beside
/// wakes elsewhere (the scoped re-cull) paints in the scrolling frame,
/// once, its wake fired; scrolled back in an unsampled frame, it paints
/// in the next sampled one.
#[test]
fn a_due_wake_scrolled_back_paints_in_the_scrolling_frame() {
    for sampled in [true, false] {
        let mut w = W::new();
        let port = w.port(20.0);
        let node = w.mount_under(Some(port), Ask::At(secs(1)));
        w.far(4);
        w.frame(Duration::ZERO);
        w.scroll(port, 200.0);
        w.frame(100 * MS);
        assert_eq!(w.next(), Some(secs(9)), "{sampled}: culled");
        w.frame(Duration::from_millis(1_500));
        assert_eq!(w.paints(node), 1, "{sampled}: out of view past its time");
        w.set_ask(node, Ask::Nothing, false);
        let (climbs, fired) = (w.climbs(), w.phases.wake_stats().fired);
        w.scroll(port, 0.0);
        if sampled {
            w.frame(secs(2));
        } else {
            w.delta.reset();
            w.phases.frame(false, &mut w.delta);
            assert_eq!(w.paints(node), 1, "unsampled: not painted");
            assert_eq!(w.next(), Some(secs(1)), "unsampled: back, due");
            w.frame(secs(2));
        }
        assert_eq!(w.paints(node), 2, "{sampled}: painted");
        assert_eq!(w.climbs(), climbs + 1, "{sampled}: the one below the port");
        assert_eq!(w.phases.wake_stats().fired, fired + 1, "{sampled}");
        assert_eq!(
            w.next(),
            Some(secs(9)),
            "{sampled}: its Paint asked nothing"
        );
        w.frame(secs(2) + 8 * MS);
        assert_eq!(w.paints(node), 2, "{sampled}: once");
    }
}

/// F-630: a frame that moves a wake out of its port and scrolls it back
/// in, beside wakes elsewhere: the boundary tests the moved wake before
/// the scroll and the scroll's walk tests it again (a moved node is not
/// stepped over), so it stays in view.
#[test]
fn a_move_and_a_scroll_in_one_frame_walk_the_moved_wake() {
    let mut w = W::new();
    let port = w.port(20.0);
    let node = w.mount_under(Some(port), Ask::At(secs(1)));
    w.far(4);
    w.frame(Duration::ZERO);
    let climbs = w.climbs();
    w.place_child(port, 200.0);
    w.scroll(port, 150.0);
    w.frame(100 * MS);
    assert_eq!(w.climbs(), climbs + 2, "the move's test, then the scroll's");
    assert_eq!(w.next(), Some(secs(1)), "at 50 in the port");
    w.set_ask(node, Ask::Nothing, false);
    w.frame(secs(1));
    assert_eq!(w.paints(node), 2);
}

/// F-630: the log keeps two changes: two ports scrolled in one frame test
/// the wakes below each; three take the whole re-cull.
#[test]
fn two_scrolls_in_a_frame_are_scoped_and_three_take_the_whole_re_cull() {
    for (count, tested) in [(2, 2), (3, 3 + 8)] {
        let mut w = W::new();
        let ports: Vec<NodeId> = (0..count).map(|_| w.port(20.0)).collect();
        for &port in &ports {
            w.mount_under(Some(port), Ask::At(secs(1)));
        }
        w.far(8);
        w.frame(Duration::ZERO);
        let climbs = w.climbs();
        for &port in &ports {
            w.scroll(port, 10.0);
        }
        w.frame(MS);
        assert_eq!(w.climbs(), climbs + tested, "{count} ports");
        assert_eq!(w.next(), Some(secs(1)), "{count} ports: in view");
    }
}

/// F-630: a scrolled port holding more wake entries than are pending
/// (here with idle ones) takes the whole re-cull, with no walk; holding
/// fewer, the scoped one.
#[test]
fn a_scroll_reaching_every_pending_wake_takes_the_whole_re_cull() {
    for (idle, tested, walk) in [(true, 6, 0), (false, 2, 4)] {
        let mut w = W::new();
        let port = w.port(20.0);
        let group = w.plain(port);
        for _ in 0..2 {
            w.mount_under(Some(group), Ask::At(secs(1)));
        }
        if idle {
            for _ in 0..5 {
                w.mount_under(Some(group), Ask::Nothing);
            }
        }
        w.mount(Ask::At(secs(2)));
        w.far(3);
        w.frame(Duration::ZERO);
        assert_eq!(w.phases.tree.wakes.pending, 6);
        let (climbs, walked) = (w.climbs(), w.walked());
        w.scroll(port, 200.0);
        w.frame(MS);
        assert_eq!(w.next(), Some(secs(2)), "{idle}: scrolled out");
        assert_eq!(w.climbs(), climbs + tested, "an idle entry: {idle}");
        assert_eq!(w.walked(), walked + walk, "the port, its group, its wakes");
    }
}

/// F-630: the scroll walks' budget, as F-621's: `RECULL_WALK_PER_SPARED`
/// visits a spared test (here the port, its group, its wake and its
/// painters, beside four wakes elsewhere) take the scoped re-cull; one
/// more, the whole one after the wake the walk tested.
#[test]
fn a_scroll_walk_past_its_budget_takes_the_whole_re_cull() {
    let spared = 4;
    let budget = spared * super::RECULL_WALK_PER_SPARED;
    for (painters, tested) in [(budget - 3, 1), (budget - 2, 2 + spared)] {
        let mut w = W::new();
        let port = w.port(20.0);
        let group = w.plain(port);
        w.mount_under(Some(group), Ask::At(secs(1)));
        for _ in 0..painters {
            w.painter(group);
        }
        for _ in 0..spared {
            w.mount(Ask::At(secs(2)));
        }
        w.frame(Duration::ZERO);
        let (climbs, walked) = (w.climbs(), w.walked());
        w.scroll(port, 200.0);
        w.frame(MS);
        assert_eq!(w.next(), Some(secs(2)), "{painters} painters: scrolled out");
        assert_eq!(w.climbs(), climbs + tested as u64, "{painters} painters");
        assert_eq!(w.walked(), walked + budget as u64, "the whole budget");
    }
}

/// F-630: a scroll that brings back more due wakes than the walk lists
/// takes the whole re-cull; at the bound or past it, each paints in the
/// scrolling frame, once.
#[test]
fn a_scroll_bringing_back_many_due_wakes_paints_each_once() {
    let owed = super::OWED;
    for count in [owed, owed + 1] {
        let mut w = W::new();
        let port = w.port(20.0);
        let group = w.plain(port);
        let nodes: Vec<NodeId> = (0..count)
            .map(|_| w.mount_under(Some(group), Ask::At(secs(1))))
            .collect();
        // A walk budget past the walk: an overflow's count is its visits.
        let far = count + 4;
        w.far(far);
        w.frame(Duration::ZERO);
        w.scroll(port, 200.0);
        w.frame(100 * MS);
        w.frame(Duration::from_millis(1_500));
        for &node in &nodes {
            w.set_ask(node, Ask::Nothing, false);
        }
        let (climbs, walked, fired) = (w.climbs(), w.walked(), w.phases.wake_stats().fired);
        w.scroll(port, 0.0);
        w.frame(secs(2));
        for &node in &nodes {
            assert_eq!(w.paints(node), 2, "{count}: painted in the scrolling frame");
        }
        // The port, its group and its wakes, up to the one the list could
        // not hold: the last, past the bound.
        assert_eq!(w.walked(), walked + count as u64 + 2, "{count}: walked");
        // Past the bound: the walk's tests up to the one it cannot list,
        // then every pending wake's.
        let tested = if count > owed {
            owed + 1 + count + far
        } else {
            count
        };
        assert_eq!(w.climbs(), climbs + tested as u64, "{count}");
        assert_eq!(
            w.phases.wake_stats().fired,
            fired + count as u64,
            "{count}: each fired once"
        );
        w.frame(secs(2) + 8 * MS);
        for &node in &nodes {
            assert_eq!(w.paints(node), 2, "{count}: once");
        }
    }
}

/// F-630: nested ports logged in one re-cull, in either order (the outer
/// one first: both scrolled in one frame; the inner one first: it
/// scrolled in the two frames before and the outer one changes twice in
/// this one): each wake is tested once, by its own port's walk, and a due
/// wake under the inner port brought back paints once, its wake fired
/// once.
#[test]
fn nested_ports_test_each_wake_once() {
    for outer_first in [true, false] {
        let mut w = W::new();
        let outer = w.port(20.0);
        let inner = w.port_under(outer, 0.0);
        let node = w.mount_under(Some(inner), Ask::At(secs(1)));
        w.far(8);
        w.frame(Duration::ZERO);
        // Out of view by the inner port's scroll, or the outer one's.
        if outer_first {
            w.scroll(inner, 200.0);
            w.frame(100 * MS);
        } else {
            w.scroll(outer, 200.0);
            w.frame(100 * MS);
            w.scroll(inner, 10.0);
            w.frame(200 * MS);
            w.scroll(inner, 0.0);
            w.frame(300 * MS);
        }
        assert_eq!(w.next(), Some(secs(9)), "{outer_first}: culled");
        w.frame(Duration::from_millis(1_500));
        assert_eq!(
            w.paints(node),
            1,
            "{outer_first}: out of view past its time"
        );
        w.set_ask(node, Ask::Nothing, false);
        let (climbs, walked, fired) = (w.climbs(), w.walked(), w.phases.wake_stats().fired);
        if outer_first {
            // Props pops its work list last in, first out: the outer
            // port's runs first.
            w.scroll(inner, 0.0);
            w.scroll(outer, 10.0);
        } else {
            w.port_asks(outer, None, true);
            w.scroll(outer, 0.0);
        }
        w.frame(secs(2));
        let order = if outer_first {
            [outer, inner]
        } else {
            [inner, outer]
        };
        assert_eq!(
            w.logged(),
            order.map(NodeId::index),
            "{outer_first}: the log"
        );
        assert_eq!(w.paints(node), 2, "{outer_first}: painted");
        assert_eq!(w.climbs(), climbs + 1, "{outer_first}: tested once");
        // Each port and the inner one's child: the outer walk tests the
        // inner port's own entry and steps over its subtree.
        assert_eq!(w.walked(), walked + 4, "{outer_first}: walked");
        assert_eq!(w.phases.wake_stats().fired, fired + 1, "{outer_first}");
        w.frame(secs(2) + 8 * MS);
        assert_eq!(w.paints(node), 2, "{outer_first}: once");
    }
}

/// F-630: a port logged twice (it scrolled in the two frames before and
/// changes its offset twice in this one) is walked once: a due wake below
/// it brought back is tested once and paints once.
#[test]
fn a_port_logged_twice_is_walked_once() {
    let mut w = W::new();
    let port = w.port(20.0);
    let node = w.mount_under(Some(port), Ask::At(secs(1)));
    w.far(8);
    w.frame(Duration::ZERO);
    w.scroll(port, 200.0);
    w.frame(100 * MS);
    w.scroll(port, 210.0);
    w.frame(200 * MS);
    w.frame(Duration::from_millis(1_500));
    w.set_ask(node, Ask::Nothing, false);
    let (climbs, walked, fired) = (w.climbs(), w.walked(), w.phases.wake_stats().fired);
    w.port_asks(port, None, true);
    w.scroll(port, 0.0);
    w.frame(secs(2));
    assert_eq!(w.logged(), [port.index(); 2], "the log");
    assert_eq!(w.paints(node), 2, "painted");
    assert_eq!(w.climbs(), climbs + 1, "tested once");
    assert_eq!(w.walked(), walked + 2, "the port and its wake, once");
    assert_eq!(w.phases.wake_stats().fired, fired + 1);
}

/// F-630: a Props that asks for its Paint and scrolls, in either order,
/// does both: its node paints after Props and the wake below it is
/// tested (scrolled out); a scroll alone paints nothing.
#[test]
fn a_props_that_paints_and_scrolls_does_both() {
    for paint_first in [None, Some(true), Some(false)] {
        let mut w = W::new();
        let port = w.port(20.0);
        w.mount_under(Some(port), Ask::At(secs(1)));
        w.far(4);
        w.frame(Duration::ZERO);
        let (climbs, paints) = (w.climbs(), w.port_paints(port));
        w.port_asks(port, paint_first, false);
        w.scroll(port, 200.0);
        w.frame(MS);
        assert_eq!(
            w.port_paints(port),
            paints + u32::from(paint_first.is_some()),
            "{paint_first:?}: its Paint"
        );
        assert_eq!(w.climbs(), climbs + 1, "{paint_first:?}: the wake tested");
        assert_eq!(w.next(), Some(secs(9)), "{paint_first:?}: scrolled out");
    }
}

/// F-633: in a multi-block window with one active wake in block 0 and
/// far wakes in later blocks, fire skips the later blocks every frame;
/// raising or culling block 1's earliest heals it on the next fire
/// without keeping a stale lower bound, and later frames skip it again.
#[test]
fn fire_skips_blocks_with_no_due_wake_across_frames() {
    let mut w = W::new();
    let gate = w.gate();
    let active = w.mount(Ask::NextFrame);
    for _ in 1..64 {
        w.mount(Ask::At(secs(60)));
    }
    // Block 1: slot 64 (at 10 s), slot 65 (under gate, at 15 s), slot 66 (at 20 s), rest 60 s.
    let b1_first = w.mount(Ask::At(secs(10)));
    let b1_gated = w.mount_under(Some(gate), Ask::At(secs(15)));
    let _b1_third = w.mount(Ask::At(secs(20)));
    for _ in 67..140 {
        w.mount(Ask::At(secs(60)));
    }
    w.frame(Duration::ZERO);
    assert_eq!(w.phases.tree.wakes.block_earliest.len(), 2);

    // Steady frames: only block 0 is scanned (block 1 skipped).
    let before = w.phases.wake_blocks_scanned();
    for frame in 1..=5 {
        w.frame(frame * 8 * MS);
    }
    assert_eq!(
        w.phases.wake_blocks_scanned() - before,
        5,
        "one block scanned per frame; block 1 skipped"
    );
    assert_eq!(w.paints(active), 6);

    // Raise block 1's earliest (slot 64: 10 s -> 30 s) while block 0 is still active:
    // frame 6's fire runs before Paint (skips block 1), then Paint stores 30 s and marks
    // block 1 stale; frame 7's fire heals block 1 to 15 s (slot 65); frame 8 skips it again.
    w.set_ask(b1_first, Ask::At(secs(30)), true);
    let before = w.phases.wake_blocks_scanned();
    w.frame(6 * 8 * MS);
    assert_eq!(
        w.phases.wake_blocks_scanned() - before,
        1,
        "frame 6 fires before Paint raises slot 64"
    );
    assert_eq!(w.phases.tree.wakes.block_earliest[1], wake::BLOCK_STALE);
    let before = w.phases.wake_blocks_scanned();
    w.frame(7 * 8 * MS);
    assert_eq!(
        w.phases.wake_blocks_scanned() - before,
        2,
        "frame 7 scans block 0 + stale block 1"
    );
    let expected_15 = w.phases.tree.paint.scratch.time.ns(w.start + secs(15));
    assert_eq!(w.phases.tree.wakes.block_earliest[1], expected_15);
    let before = w.phases.wake_blocks_scanned();
    w.frame(8 * 8 * MS);
    assert_eq!(
        w.phases.wake_blocks_scanned() - before,
        1,
        "healed block 1 skipped again"
    );

    // Hide slot 65 (15 s -> culled): layout re-cull runs BEFORE fire, marking
    // block 1 stale; frame 9's fire heals it to 20 s, and clearing active makes
    // `next()` report exact 20 s (never stale 10 s or 15 s).
    w.show(gate, false);
    w.set_ask(active, Ask::Nothing, false);
    w.frame(9 * 8 * MS);
    assert_eq!(w.next(), Some(secs(20)), "exact earliest from block 1");
    let hidden_paints = w.paints(b1_gated);
    w.frame(secs(16));
    assert_eq!(
        w.paints(b1_gated),
        hidden_paints,
        "hidden wake never fired past its time"
    );

    // Show slot 65 again (15 s < 20 s, already overdue at 16 s): fires in the
    // showing frame and restates its 15 s wake.
    w.show(gate, true);
    w.frame(secs(17));
    assert_eq!(w.next(), Some(secs(15)), "re-shown wake lowers block 1");
}

/// F-633: whole-block scan counts for the three wake shapes: 1 active wake
/// (< 64 entries) scans 0 whole blocks, 128 active wakes scan 2, and 1
/// active wake beside 127 far wakes scans 1 block per frame (skipping block 1).
#[test]
fn wake_table_shapes_scan_only_due_blocks() {
    let frames = 20u32;
    for (name, total, active, blocks_per_frame) in [
        ("frame", 1usize, 1usize, 0u64),
        ("many_128", 128, 128, 2),
        ("sparse_128", 128, 1, 1),
    ] {
        let mut w = W::new();
        for index in 0..total {
            let ask = if index < active {
                Ask::NextFrame
            } else {
                Ask::At(secs(3_600))
            };
            w.mount(ask);
        }
        w.frame(Duration::ZERO);
        let before = w.phases.wake_blocks_scanned();
        for frame in 1..=frames {
            w.frame(frame * 8 * MS);
        }
        assert_eq!(
            w.phases.wake_blocks_scanned() - before,
            blocks_per_frame * u64::from(frames),
            "{name}: whole blocks scanned"
        );
    }
}

/// Flexible container for F-636's differential test: acts as a clipping
/// scroll port (`clips = true`), a hiding gate (`show = false` unmeasures
/// its children), and a resizable mover (`w`, `h`, `child_x`, `child_y`).
struct RandBox {
    w: f32,
    h: f32,
    child_x: f32,
    child_y: f32,
    scroll_x: f32,
    scroll_y: f32,
    scroll_twice: bool,
    show: bool,
    clips: bool,
}

impl RandBox {
    const fn new(clips: bool, w: f32, h: f32) -> Self {
        Self {
            w,
            h,
            child_x: 0.0,
            child_y: 0.0,
            scroll_x: 0.0,
            scroll_y: 0.0,
            scroll_twice: false,
            show: true,
            clips,
        }
    }
}

impl Body for RandBox {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        if self.show {
            let mut child = cx.first_child();
            while let Some(at) = child {
                let _ = cx.measure(at, cx.constraints());
                child = cx.next_sibling(at);
            }
        }
        Size::new(self.w, self.h)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        let mut y = self.child_y;
        while let Some(at) = child {
            cx.place(at, self.child_x, y);
            y += 18.0;
            child = cx.next_sibling(at);
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        if !self.clips {
            return;
        }
        if self.scroll_twice {
            cx.set_child_offset(self.scroll_x, -self.scroll_y - 1.0);
        }
        cx.set_child_offset(self.scroll_x, -self.scroll_y);
        if let Some(row0) = cx.row(0) {
            let mut row = RowLocal::new(None, RowKind::Scroll)
                .with_translation(self.scroll_x, -self.scroll_y);
            row.params = [0.0, 0.0, self.w, self.h];
            cx.delta().write_row(row0, row);
        }
    }
}

/// SplitMix64 PRNG for F-636's seeded differential test.
struct DiffRng(u64);

impl DiffRng {
    const fn new(seed: u64) -> Self {
        Self(seed)
    }

    const fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn range(&mut self, upper: usize) -> usize {
        (self.next_u64() % upper as u64) as usize
    }

    fn ask(&mut self, now: Duration) -> Ask {
        match self.range(10) {
            0..=1 => Ask::Nothing,
            2 => Ask::NextFrame,
            3..=4 => Ask::At(now + Duration::from_millis(5 + self.range(80) as u64)),
            5..=6 => Ask::At(now + Duration::from_millis(200 + self.range(800) as u64)),
            7 => Ask::At(now + secs(10 + self.range(50) as u64)),
            8 => {
                let a = now + Duration::from_millis(10 + self.range(300) as u64);
                let b = now + Duration::from_millis(10 + self.range(300) as u64);
                Ask::Two(a, b)
            }
            _ => Ask::At(now.saturating_sub(Duration::from_millis(5))),
        }
    }
}

struct DiffContainer {
    scoped: NodeId,
    oracle: NodeId,
    parent: Option<usize>,
    clips: bool,
    alive: bool,
}

struct DiffWaker {
    scoped: NodeId,
    oracle: NodeId,
    container: usize,
    alive: bool,
}

struct DiffPair {
    scoped: W,
    oracle: W,
    containers: Vec<DiffContainer>,
    wakers: Vec<DiffWaker>,
}

impl DiffPair {
    fn new() -> Self {
        let cap = DeltaCapacity {
            arena_bytes: 256 << 10,
            segments: 512,
            runs: 1024,
            edits: 2048,
            ids: 2048,
        };
        let make = || {
            let mut phases = Phases::new(Config::default(), || {}, ());
            phases.set_viewport(320, 240, 1.0);
            W {
                phases,
                delta: FrameDelta::with_capacity(cap),
                start: Instant::now(),
            }
        };
        let scoped = make();
        let mut oracle = make();
        // Sync both clocks' base and start so nanosecond timestamps match bit-for-bit.
        oracle.start = scoped.start;
        oracle.phases.tree.paint.scratch.time = scoped.phases.tree.paint.scratch.time;
        oracle.phases.tree.wakes.force_whole_recull = true;
        oracle.phases.tree.wakes.force_plain_scan = true;
        Self {
            scoped,
            oracle,
            containers: Vec::new(),
            wakers: Vec::new(),
        }
    }

    fn mount_container(&mut self, parent: Option<usize>, clips: bool, w: f32, h: f32) -> usize {
        let spec = if clips {
            MountSpec {
                rows: 1,
                ..MountSpec::new(NodeKind::new(6))
                    .segment(SegmentSpec {
                        overlay: false,
                        root: true,
                    })
                    .child_row(0)
            }
        } else {
            MountSpec::new(NodeKind::new(7))
        };
        let mount_one = |win: &mut W, p: Option<NodeId>| {
            let mut lease = win.phases.lease();
            let parent = p.unwrap_or_else(|| lease.root());
            lease
                .mount(Some(parent), At::End, spec, RandBox::new(clips, w, h))
                .expect("container mounts")
        };
        let p_scoped = parent.map(|idx| self.containers[idx].scoped);
        let p_oracle = parent.map(|idx| self.containers[idx].oracle);
        let scoped = mount_one(&mut self.scoped, p_scoped);
        let oracle = mount_one(&mut self.oracle, p_oracle);
        let idx = self.containers.len();
        self.containers.push(DiffContainer {
            scoped,
            oracle,
            parent,
            clips,
            alive: true,
        });
        idx
    }

    fn mount_waker(&mut self, container: usize, root_seg: bool, ask: Ask) -> usize {
        let spec = waking_as(root_seg);
        let p_scoped = self.containers[container].scoped;
        let p_oracle = self.containers[container].oracle;
        let scoped = self.scoped.mount_spec(Some(p_scoped), spec, ask);
        let oracle = self.oracle.mount_spec(Some(p_oracle), spec, ask);
        let idx = self.wakers.len();
        self.wakers.push(DiffWaker {
            scoped,
            oracle,
            container,
            alive: true,
        });
        idx
    }

    fn unmount_waker(&mut self, idx: usize) {
        let w = &mut self.wakers[idx];
        assert!(w.alive);
        w.alive = false;
        self.scoped
            .phases
            .lease()
            .unmount(w.scoped)
            .expect("unmount");
        self.oracle
            .phases
            .lease()
            .unmount(w.oracle)
            .expect("unmount");
    }

    fn unmount_container(&mut self, idx: usize) {
        assert!(self.containers[idx].alive);
        let mut dead = vec![false; self.containers.len()];
        dead[idx] = true;
        loop {
            let mut changed = false;
            for c in 0..self.containers.len() {
                if !dead[c]
                    && self.containers[c].alive
                    && let Some(p) = self.containers[c].parent
                    && dead[p]
                {
                    dead[c] = true;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        for (c, &is_dead) in dead.iter().enumerate() {
            if is_dead {
                self.containers[c].alive = false;
            }
        }
        for w in &mut self.wakers {
            if w.alive && dead[w.container] {
                w.alive = false;
            }
        }
        let sc = self.containers[idx].scoped;
        let or = self.containers[idx].oracle;
        self.scoped.phases.lease().unmount(sc).expect("unmount");
        self.oracle.phases.lease().unmount(or).expect("unmount");
    }

    fn edit_box(&mut self, idx: usize, lane: u8, mut f: impl FnMut(&mut RandBox)) {
        let sc = self.containers[idx].scoped;
        let or = self.containers[idx].oracle;
        for (win, id) in [(&mut self.scoped, sc), (&mut self.oracle, or)] {
            let mut lease = win.phases.lease();
            f(lease.body_mut::<RandBox>(id).expect("RandBox"));
            lease.dirty(id, LaneBits::from_bits(1 << lane));
        }
    }

    fn set_ask(&mut self, idx: usize, ask: Ask, repaint: bool) {
        let sc = self.wakers[idx].scoped;
        let or = self.wakers[idx].oracle;
        self.scoped.set_ask(sc, ask, repaint);
        self.oracle.set_ask(or, ask, repaint);
    }

    fn set_viewport(&mut self, w: u32, h: u32) {
        self.scoped.phases.set_viewport(w, h, 1.0);
        self.oracle.phases.set_viewport(w, h, 1.0);
    }

    fn step_frame(&mut self, sampled: bool, full: bool, now: Duration) {
        self.scoped.delta.reset();
        self.oracle.delta.reset();
        if sampled {
            let t = self.scoped.start + now;
            self.scoped
                .phases
                .frame_sampled(full, t, &mut self.scoped.delta);
            self.oracle
                .phases
                .frame_sampled(full, t, &mut self.oracle.delta);
        } else {
            self.scoped.phases.frame(full, &mut self.scoped.delta);
            self.oracle.phases.frame(full, &mut self.oracle.delta);
        }
    }
}

#[derive(Default)]
struct DiffTotals {
    scoped_climbs: u64,
    oracle_climbs: u64,
    blocks_scanned: u64,
    blocks_possible: u64,
    fired: u64,
    cull_flips: u64,
    mounts: u64,
    unmounts: u64,
}

struct DiffRun {
    seed: u64,
    rng: DiffRng,
    pair: DiffPair,
    now: Duration,
    prev_culled: Vec<bool>,
}

impl DiffRun {
    fn new(seed: u64) -> Self {
        let mut pair = DiffPair::new();
        let now = Duration::ZERO;

        // Build a diverse tree: 4 top-level ports, 2 nested ports, 2 gates, 2 movers.
        let p0 = pair.mount_container(None, true, 220.0, 120.0);
        let p1 = pair.mount_container(None, true, 220.0, 120.0);
        let p2 = pair.mount_container(None, true, 220.0, 120.0);
        let p3 = pair.mount_container(None, true, 220.0, 120.0);
        let nested0 = pair.mount_container(Some(p0), true, 180.0, 80.0);
        let nested1 = pair.mount_container(Some(p1), true, 180.0, 80.0);
        let gate0 = pair.mount_container(None, false, 200.0, 120.0);
        let gate1 = pair.mount_container(Some(p2), false, 180.0, 100.0);
        let mover0 = pair.mount_container(None, false, 200.0, 120.0);
        let mover1 = pair.mount_container(Some(gate0), false, 180.0, 100.0);
        let initial_containers = [
            p0, p1, p2, p3, nested0, nested1, gate0, gate1, mover0, mover1,
        ];

        // Mount 140 initial wakers across 3 blocks of 64 so both scoped re-cull
        // and block-skip fire scan trigger heavily.
        for i in 0..140usize {
            let c = initial_containers[i % initial_containers.len()];
            let ask = if i == 0 {
                Ask::NextFrame
            } else if i % 9 == 0 {
                Ask::At(Duration::from_millis(20 + (i as u64) * 3))
            } else {
                Ask::At(secs(30 + (i as u64)))
            };
            pair.mount_waker(c, i % 4 != 0, ask);
        }
        pair.step_frame(true, false, now);

        let prev_culled = pair
            .wakers
            .iter()
            .map(|w| {
                let slot = pair.scoped.phases.tree.wakes.slot(w.scoped) as usize;
                pair.scoped.phases.tree.wakes.is_culled(slot)
            })
            .collect();

        Self {
            seed,
            rng: DiffRng::new(seed),
            pair,
            now,
            prev_culled,
        }
    }

    fn apply_random_op(&mut self, totals: &mut DiffTotals) {
        let live_ports: Vec<usize> = (0..self.pair.containers.len())
            .filter(|&c| self.pair.containers[c].alive && self.pair.containers[c].clips)
            .collect();
        let live_containers: Vec<usize> = (0..self.pair.containers.len())
            .filter(|&c| self.pair.containers[c].alive)
            .collect();
        let live_wakers: Vec<usize> = (0..self.pair.wakers.len())
            .filter(|&w| self.pair.wakers[w].alive)
            .collect();
        match self.rng.range(12) {
            0..=2 if !live_ports.is_empty() => {
                let c = live_ports[self.rng.range(live_ports.len())];
                let y = (self.rng.range(16) as f32) * 30.0;
                let twice = self.rng.range(4) == 0;
                self.pair.edit_box(c, PROPS, |b| {
                    b.scroll_y = y;
                    b.scroll_twice = twice;
                });
            }
            3 if live_ports.len() >= 2 => {
                let count = if self.rng.range(3) == 0 && live_ports.len() >= 3 {
                    3
                } else {
                    2
                };
                for _ in 0..count {
                    let c = live_ports[self.rng.range(live_ports.len())];
                    let y = (self.rng.range(16) as f32) * 30.0;
                    self.pair.edit_box(c, PROPS, |b| {
                        b.scroll_y = y;
                        b.scroll_twice = false;
                    });
                }
            }
            4..=5 if !live_containers.is_empty() => {
                let c = live_containers[self.rng.range(live_containers.len())];
                let dy = (self.rng.range(14) as f32 - 3.0) * 30.0;
                let dx = (self.rng.range(6) as f32) * 20.0;
                self.pair.edit_box(c, PLACE, |b| {
                    b.child_x = dx;
                    b.child_y = dy;
                });
            }
            6 if !live_containers.is_empty() => {
                let c = live_containers[self.rng.range(live_containers.len())];
                let w = 40.0 + (self.rng.range(8) as f32) * 35.0;
                let h = 20.0 + (self.rng.range(8) as f32) * 30.0;
                self.pair.edit_box(c, MEASURE, |b| {
                    b.w = w;
                    b.h = h;
                });
            }
            7 if !live_containers.is_empty() => {
                let c = live_containers[self.rng.range(live_containers.len())];
                self.pair.edit_box(c, MEASURE, |b| {
                    b.show = !b.show;
                });
            }
            8 if !live_wakers.is_empty() => {
                let count = 1 + self.rng.range(4);
                for _ in 0..count {
                    let w = live_wakers[self.rng.range(live_wakers.len())];
                    let ask = self.rng.ask(self.now);
                    let repaint = self.rng.range(2) == 0;
                    self.pair.set_ask(w, ask, repaint);
                }
            }
            9 if live_wakers.len() < 190 && !live_containers.is_empty() => {
                let parent = live_containers[self.rng.range(live_containers.len())];
                let target = if self.rng.range(4) == 0 && live_containers.len() < 24 {
                    let clips = self.rng.range(2) == 0;
                    self.pair.mount_container(Some(parent), clips, 180.0, 100.0)
                } else {
                    parent
                };
                let count = 1 + self.rng.range(5);
                for _ in 0..count {
                    let ask = self.rng.ask(self.now);
                    let root_seg = self.rng.range(3) != 0;
                    self.pair.mount_waker(target, root_seg, ask);
                    totals.mounts += 1;
                }
                self.prev_culled.resize(self.pair.wakers.len(), false);
            }
            10 if live_wakers.len() > 70 => {
                if self.rng.range(4) == 0 && live_containers.len() > 6 {
                    let c = live_containers[2 + self.rng.range(live_containers.len() - 2)];
                    if self.pair.containers[c].alive {
                        self.pair.unmount_container(c);
                        totals.unmounts += 1;
                    }
                } else {
                    let w = live_wakers[self.rng.range(live_wakers.len())];
                    if self.pair.wakers[w].alive {
                        self.pair.unmount_waker(w);
                        totals.unmounts += 1;
                    }
                }
            }
            _ => {
                if self.rng.range(4) == 0 {
                    let vw = 160 + (self.rng.range(5) as u32) * 80;
                    let vh = 120 + (self.rng.range(5) as u32) * 60;
                    self.pair.set_viewport(vw, vh);
                }
            }
        }
    }

    fn step_and_assert(&mut self, frame: usize, totals: &mut DiffTotals) {
        struct SeedGuard {
            seed: u64,
            frame: usize,
        }
        impl Drop for SeedGuard {
            fn drop(&mut self) {
                if std::thread::panicking() {
                    eprintln!(
                        "F-636 differential test panicked on seed={:#x} frame={}",
                        self.seed, self.frame
                    );
                }
            }
        }
        let _seed_guard = SeedGuard {
            seed: self.seed,
            frame,
        };
        let ops = 1 + self.rng.range(3);
        for _ in 0..ops {
            self.apply_random_op(totals);
        }

        let step = match self.rng.range(6) {
            0..=2 => 8 * MS,
            3 => Duration::from_millis(50 + self.rng.range(250) as u64),
            4 => {
                if let Some(next) = self.pair.scoped.next()
                    && next > self.now
                    && next - self.now < secs(120)
                {
                    next - self.now
                } else {
                    16 * MS
                }
            }
            _ => MS,
        };
        self.now += step;

        let sampled = self.rng.range(8) != 0;
        let full = self.rng.range(16) == 0;
        let before_scans = self.pair.scoped.phases.tree.wakes.stats.scans;
        let before_blocks = self.pair.scoped.phases.wake_blocks_scanned();
        let before_fired = self.pair.scoped.phases.wake_stats().fired;
        let whole_blocks = (self.pair.scoped.phases.tree.wakes.live.len() / 64) as u64;

        self.pair.step_frame(sampled, full, self.now);

        let scans_delta = self.pair.scoped.phases.tree.wakes.stats.scans - before_scans;
        if scans_delta > 0 && sampled {
            totals.blocks_possible += whole_blocks;
            totals.blocks_scanned += self.pair.scoped.phases.wake_blocks_scanned() - before_blocks;
        }
        totals.fired += self.pair.scoped.phases.wake_stats().fired - before_fired;

        self.assert_oracle_equal(frame, sampled, totals);
    }

    fn assert_oracle_equal(&mut self, frame: usize, sampled: bool, totals: &mut DiffTotals) {
        let seed = self.seed;
        let now = self.now;
        self.pair.scoped.phases.tree.wakes.assert_blocks();
        // Each window's stored earliest is settled at the frame's end and
        // equals its live wakes' minimum, read with no block earliest: the
        // oracle's settles never read one (`force_plain_scan`), and `min()`
        // reads neither (F-651). The field, not `earliest()`, which would
        // return `min()` itself while stale.
        for (window, w) in [("scoped", &self.pair.scoped), ("oracle", &self.pair.oracle)] {
            let wakes = &w.phases.tree.wakes;
            assert!(
                !(w.phases.tree.wakes_pending() && wakes.stale),
                "seed={seed:#x} frame={frame} sampled={sampled}: {window} earliest is owed at the frame's end"
            );
            if !wakes.stale {
                assert_eq!(
                    wakes.earliest,
                    wakes.min(),
                    "seed={seed:#x} frame={frame} sampled={sampled}: {window} earliest is not its live minimum"
                );
            }
        }

        assert_eq!(
            self.pair.scoped.next(),
            self.pair.oracle.next(),
            "seed={seed:#x} frame={frame} sampled={sampled} now={now:?}: next_paint_wake mismatch"
        );
        assert_eq!(
            self.pair.scoped.phases.wake_stats().fired,
            self.pair.oracle.phases.wake_stats().fired,
            "seed={seed:#x} frame={frame} sampled={sampled}: fired count mismatch"
        );

        for (h, w) in self.pair.wakers.iter().enumerate() {
            if !w.alive {
                continue;
            }
            assert_eq!(
                self.pair.scoped.paints(w.scoped),
                self.pair.oracle.paints(w.oracle),
                "seed={seed:#x} frame={frame} waker={h}: paints (due set) mismatch"
            );
            let s_wakes = &self.pair.scoped.phases.tree.wakes;
            let o_wakes = &self.pair.oracle.phases.tree.wakes;
            let s_slot = s_wakes.slot(w.scoped) as usize;
            let o_slot = o_wakes.slot(w.oracle) as usize;
            let s_culled = s_wakes.is_culled(s_slot);
            let o_culled = o_wakes.is_culled(o_slot);
            assert_eq!(
                s_culled, o_culled,
                "seed={seed:#x} frame={frame} waker={h}: parked/culled mismatch"
            );
            assert_eq!(
                s_wakes.at[s_slot], o_wakes.at[o_slot],
                "seed={seed:#x} frame={frame} waker={h}: stored wake mismatch"
            );
            assert_eq!(
                s_wakes.live[s_slot], o_wakes.live[o_slot],
                "seed={seed:#x} frame={frame} waker={h}: live wake mismatch"
            );
            if s_culled != self.prev_culled[h] {
                self.prev_culled[h] = s_culled;
                totals.cull_flips += 1;
            }
        }

        assert_eq!(
            self.pair.scoped.phases.every_frame_wakers(8 * MS),
            self.pair.oracle.phases.every_frame_wakers(8 * MS),
            "seed={seed:#x} frame={frame}: every_frame_wakers mismatch"
        );
    }
}

/// F-636: seeded random differential test comparing scoped culling (F-621
/// layout moves/resizes/hides + F-630 scroll ports) and block-skip fire scan
/// (F-633) against whole-pass culling and plain linear scan across random
/// trees, nested ports, scrolls, moves, resizes, hides/shows, mounts and
/// unmounts. Asserts identical due sets, parked/culled sets, earliest wake
/// and every-frame wakers on every frame; prints the seed on failure.
#[test]
fn scoped_culling_and_block_skip_match_whole_pass_on_random_trees() {
    const SEEDS: [u64; 6] = [
        0x6360_0001,
        0x6360_0002,
        0x6360_0003,
        0x6360_0004,
        0x6360_0005,
        0x6360_0006,
    ];
    let mut totals = DiffTotals::default();

    for seed in SEEDS {
        let mut run = DiffRun::new(seed);
        for frame in 1..=120usize {
            run.step_and_assert(frame, &mut totals);
        }
        totals.scoped_climbs += run.pair.scoped.climbs();
        totals.oracle_climbs += run.pair.oracle.climbs();
    }

    // Positive controls: scoped culling spared climbs, block-skip spared scans,
    // and wakes actually fired, flipped culling, mounted and unmounted.
    assert!(
        totals.scoped_climbs < totals.oracle_climbs,
        "scoped culling must spare view tests: scoped={} oracle={}",
        totals.scoped_climbs,
        totals.oracle_climbs
    );
    assert!(
        totals.blocks_scanned < totals.blocks_possible,
        "block skip must spare scans: scanned={} possible={}",
        totals.blocks_scanned,
        totals.blocks_possible
    );
    assert!(totals.fired > 100, "wakes fired: {}", totals.fired);
    assert!(totals.cull_flips > 50, "cull flips: {}", totals.cull_flips);
    assert!(totals.mounts > 20, "mounts: {}", totals.mounts);
    assert!(totals.unmounts > 10, "unmounts: {}", totals.unmounts);
}

// --- MT-7b: wall time core tests (MT-D4 §2.1, §2.3, §5.2 test 15) ---

struct ScriptedWallState {
    next: WallAnchor,
    reads: u64,
}

struct ScriptedWall(std::sync::Arc<std::sync::Mutex<ScriptedWallState>>);

impl ScriptedWall {
    fn new(
        at: FrameInstant,
        utc_ns: i64,
    ) -> (Self, std::sync::Arc<std::sync::Mutex<ScriptedWallState>>) {
        let state = std::sync::Arc::new(std::sync::Mutex::new(ScriptedWallState {
            next: WallAnchor { at, utc_ns },
            reads: 0,
        }));
        (Self(std::sync::Arc::clone(&state)), state)
    }
}

impl crate::time::WallSource for ScriptedWall {
    fn pair(&mut self) -> WallAnchor {
        let mut s = self.0.lock().expect("lock");
        s.reads += 1;
        s.next
    }
}

struct WallProbe {
    seen_wall: Vec<Option<i64>>,
    seen_at_past: Vec<Option<FrameInstant>>,
    seen_at_future: Vec<Option<FrameInstant>>,
    seen_epochs: Vec<u32>,
    draw_seconds: bool,
    ask_next_second: bool,
}

impl WallProbe {
    const fn new(draw_seconds: bool, ask_next_second: bool) -> Self {
        Self {
            seen_wall: Vec::new(),
            seen_at_past: Vec::new(),
            seen_at_future: Vec::new(),
            seen_epochs: Vec::new(),
            draw_seconds,
            ask_next_second,
        }
    }
}

impl Body for WallProbe {
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let wall = cx.wall_ns();
        let epoch = cx.zone_epoch();
        if !cx.is_recheck() {
            self.seen_wall.push(wall);
            self.seen_at_past
                .push(cx.at_wall(wall.unwrap_or(0) - 5_000));
            self.seen_at_future
                .push(cx.at_wall(wall.unwrap_or(0) + 1_000_000));
            self.seen_epochs.push(epoch);
        }
        let width = if let Some(w) = wall {
            if self.draw_seconds {
                let sec = w.div_euclid(1_000_000_000);
                if self.ask_next_second
                    && let Some(next) = cx.at_wall((sec + 1) * 1_000_000_000)
                {
                    cx.repaint_at(next);
                }
                1.0 + (sec.rem_euclid(1000) as f32) + (epoch as f32) * 0.01
            } else {
                1.0 + (w.rem_euclid(1000) as f32)
            }
        } else {
            0.5
        };
        cx.fill_rect([0.0, 0.0, width, 4.0], kui_records::Paint::slot(1));
    }
}

fn wall_spec() -> MountSpec {
    MountSpec {
        flags: NodeFlags::WALL,
        ..MountSpec::new(NodeKind::new(7)).segment(SegmentSpec {
            overlay: false,
            root: true,
        })
    }
}

/// MT-D4 test 15 + A1/A2/A5 + Am-1: `wall_ns` equals `anchor.utc_ns + (sample - anchor.at)`,
/// is `None` with no `WALL` reader, with no source, or on an unsampled frame (even after a
/// sampled frame); `at_wall` is `Some` whenever `wall_ns` is and saturates past targets to
/// `sample_time()`; `recheck_paint_at` uses the held anchor; unmounting the last `WALL` reader
/// drops the anchor.
#[test]
fn wall_ns_follows_anchor_and_is_none_when_unsampled_or_sourceless() {
    let mut w = W::new();
    let t0 = FrameInstant::from_input(w.start);
    assert_eq!(w.phases.wall_readers(), 0);
    assert_eq!(w.phases.wall_anchor(), None);

    // Mount a WALL node with NO WallSource installed yet: wall_ns and at_wall are None.
    let node = {
        let mut lease = w.phases.lease();
        let root = lease.root();
        lease
            .mount(Some(root), At::End, wall_spec(), WallProbe::new(true, true))
            .expect("mounts")
    };
    assert_eq!(w.phases.wall_readers(), 1);
    w.frame(Duration::ZERO);
    assert_eq!(w.phases.wall_anchor(), None);
    {
        let probe = w.phases.body::<WallProbe>(node).unwrap();
        assert_eq!(probe.seen_wall, [None]);
        assert_eq!(probe.seen_at_past, [None]);
        assert_eq!(probe.seen_at_future, [None]);
    }

    // Install a WallSource with a pre-1970 negative UTC timestamp and paint on a sampled frame.
    let (src, state) = ScriptedWall::new(t0, -500_000_000);
    w.phases.set_wall_source(Box::new(src));
    w.phases
        .lease()
        .dirty(node, LaneBits::from_bits(1 << PAINT));
    let sample1 = Duration::from_millis(120);
    w.frame(sample1);
    assert_eq!(state.lock().unwrap().reads, 1);
    let anchor = w.phases.wall_anchor().expect("anchor read at boundary");
    assert_eq!(
        anchor,
        WallAnchor {
            at: t0,
            utc_ns: -500_000_000
        }
    );
    {
        let probe = w.phases.body::<WallProbe>(node).unwrap();
        assert_eq!(probe.seen_wall.last(), Some(&Some(-380_000_000)));
        assert_eq!(
            probe.seen_at_past.last(),
            Some(&Some(t0 + sample1)),
            "past target saturates to sample_time()"
        );
        assert_eq!(
            probe.seen_at_future.last(),
            Some(&Some(t0 + sample1 + Duration::from_millis(1)))
        );
    }

    // recheck_paint matches the sampled frame; recheck_paint_at before next second (0) matches,
    // and at next second (500 ms -> utc 0) reports the wall node.
    assert!(w.phases.recheck_paint().is_empty());
    assert!(
        w.phases
            .recheck_paint_at(t0 + Duration::from_millis(499))
            .is_empty()
    );
    assert_eq!(
        w.phases.recheck_paint_at(t0 + Duration::from_millis(500)),
        [node]
    );
    assert!(
        w.phases.recheck_paint().is_empty(),
        "recheck restores sample & wall"
    );

    // Am-1: an unsampled frame sees wall_ns == None and at_wall == None even after a sampled frame.
    w.phases
        .lease()
        .dirty(node, LaneBits::from_bits(1 << PAINT));
    w.delta.reset();
    w.phases.frame(false, &mut w.delta);
    {
        let probe = w.phases.body::<WallProbe>(node).unwrap();
        assert_eq!(probe.seen_wall.last(), Some(&None));
        assert_eq!(probe.seen_at_past.last(), Some(&None));
        assert_eq!(probe.seen_at_future.last(), Some(&None));
    }
    assert!(
        w.phases.recheck_paint().is_empty(),
        "recheck after unsampled frame agrees"
    );

    // A1: unmounting the last WALL reader drops the anchor.
    w.phases.lease().unmount(node).expect("unmounts");
    assert_eq!(w.phases.wall_readers(), 0);
    assert_eq!(w.phases.wall_anchor(), None);
}

/// MT-D4 A2 (Fable m7): a WALL reader mounted during a frame's Build gets an
/// anchor before its very first Paint in that same frame.
#[test]
fn wall_node_mounted_in_build_gets_anchor_before_first_paint() {
    struct Spawner(Option<NodeId>);
    impl Body for Spawner {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            if self.0.is_none() {
                let me = cx.node();
                let child = cx
                    .mount(Some(me), At::End, wall_spec(), WallProbe::new(false, false))
                    .expect("mounts in build");
                self.0 = Some(child);
            }
        }
    }
    let mut phases = Phases::new(Config::default(), || {}, Spawner(None));
    phases.set_viewport(320, 240, 1.0);
    let start = Instant::now();
    let t0 = FrameInstant::from_input(start);
    let (src, state) = ScriptedWall::new(t0, 1_700_000_000_000_000_000);
    phases.set_wall_source(Box::new(src));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame_sampled(true, start + 10 * MS, &mut delta);
    assert_eq!(phases.wall_readers(), 1);
    assert_eq!(state.lock().unwrap().reads, 1);
    let root = phases.root();
    let child = phases.body::<Spawner>(root).unwrap().0.expect("spawned");
    let probe = phases.body::<WallProbe>(child).unwrap();
    assert_eq!(
        probe.seen_wall,
        [Some(1_700_000_000_010_000_000)],
        "first Paint already has wall_ns"
    );
}

/// MT-D4 A3/A4 and zone_changed at the Phases level.
#[test]
fn reanchor_wall_replaces_anchor_marks_only_on_jump_and_zone_changed_bumps_epoch() {
    let mut w = W::new();
    let t0 = FrameInstant::from_input(w.start);
    let (src, state) = ScriptedWall::new(t0, 10_000_000_000);
    w.phases.set_wall_source(Box::new(src));

    // With 0 WALL readers, reanchor_wall reads nothing and wants no frame.
    w.frame(Duration::ZERO);
    w.phases.reanchor_wall();
    assert_eq!(state.lock().unwrap().reads, 0);
    assert!(!w.phases.wants_frame());

    // Mount a WALL node and settle on frame 1.
    let node = {
        let mut lease = w.phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                wall_spec(),
                WallProbe::new(true, false),
            )
            .expect("mounts")
    };
    w.frame(Duration::ZERO);
    assert_eq!(state.lock().unwrap().reads, 1);
    assert!(!w.phases.wants_frame());

    // Sub-bar step (-400 us): replaces anchor, marks nothing.
    state.lock().unwrap().next = WallAnchor {
        at: t0 + 100 * MS,
        utc_ns: 10_100_000_000 - 400_000,
    };
    w.phases.reanchor_wall();
    assert_eq!(state.lock().unwrap().reads, 2);
    assert_eq!(
        w.phases.wall_anchor(),
        Some(WallAnchor {
            at: t0 + 100 * MS,
            utc_ns: 10_099_600_000,
        }),
        "A3 replaces anchor even on sub-bar step"
    );
    assert!(!w.phases.wants_frame(), "sub-bar step marks nothing");

    // Over-bar step (+2 ms at 0 age): replaces anchor and marks WALL node.
    state.lock().unwrap().next = WallAnchor {
        at: t0 + 100 * MS,
        utc_ns: 10_101_600_000,
    };
    w.phases.reanchor_wall();
    assert_eq!(state.lock().unwrap().reads, 3);
    assert!(w.phases.wants_frame(), "jump marks WALL node");
    w.frame(200 * MS);
    assert!(!w.phases.wants_frame());

    // zone_changed bumps zone_epoch and marks WALL node.
    w.phases.zone_changed();
    assert!(w.phases.wants_frame());
    w.frame(216 * MS);
    let probe = w.phases.body::<WallProbe>(node).unwrap();
    assert_eq!(probe.seen_epochs.last(), Some(&1));
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "mounted without NodeFlags::WALL")]
fn wall_ns_from_node_without_wall_flag_stops_a_debug_build() {
    struct BadWallReader;
    impl Body for BadWallReader {
        fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let _ = cx.wall_ns();
        }
    }
    let mut w = W::new();
    let mut lease = w.phases.lease();
    let root = lease.root();
    lease
        .mount(Some(root), At::End, waking(), BadWallReader)
        .expect("mounts");
    w.frame(Duration::ZERO);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "mounted without NodeFlags::WALL")]
fn at_wall_from_node_without_wall_flag_stops_a_debug_build() {
    struct BadAtWallReader;
    impl Body for BadAtWallReader {
        fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let _ = cx.at_wall(0);
        }
    }
    let mut w = W::new();
    let mut lease = w.phases.lease();
    let root = lease.root();
    lease
        .mount(Some(root), At::End, waking(), BadAtWallReader)
        .expect("mounts");
    w.frame(Duration::ZERO);
}

/// [`Lease::child_offset`] reads the offset the port's last Props set, not
/// one asked for since: a handler that turns an input's place into its
/// port's points gets the offset the place was hit-tested with, also after
/// a wheel earlier in the same batch (design 1.4 §5.2). A node with no
/// offset, or unmounted, reads zero.
#[test]
fn the_lease_reads_the_child_offset_of_the_last_props() {
    let mut w = W::new();
    let port = w.port(20.0);
    let root = w.phases.lease().root();
    w.frame(Duration::ZERO);
    assert_eq!(w.phases.lease().child_offset(port), [0.0, 0.0]);
    w.scroll(port, 30.0);
    assert_eq!(
        w.phases.lease().child_offset(port),
        [0.0, 0.0],
        "asked, not yet set"
    );
    w.frame(MS);
    assert_eq!(w.phases.lease().child_offset(port), [0.0, -30.0]);
    assert_eq!(w.phases.lease().child_offset(root), [0.0, 0.0], "no offset");
    w.phases.lease().unmount(port).expect("unmounted");
    assert_eq!(w.phases.lease().child_offset(port), [0.0, 0.0], "unmounted");
}
