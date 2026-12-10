//! Node deadlines in a window: an idle window with a deadline armed builds
//! no frame before it and wakes once at it, and neither the arm nor the
//! fire allocates; a cancel before it costs no wake and no frame at the
//! old time; one that passed while the window was covered woke nothing and
//! fires at the first dispatch after the window shows, where its handler
//! sees the cover counted; a cover that ends before it leaves the loop
//! waiting on it, and its handler still sees the cover.

use std::time::{Duration, Instant};

use kui_app::testing::{Env, Harness};
use kui_core::input::{Event, Handled};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{Body, Config, EventCx, MeasureCx, PAINT, PaintCx, Rd, lane};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_host::event::WindowEvent;
use kui_types::Size;

const MS: Duration = Duration::from_millis(1);
const S: Duration = Duration::from_secs(1);

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// A node that keeps each deadline it hears, with the covered epoch its
/// handler read, and repaints for it: the deadline's frame. Its list has
/// room ahead, so its own push allocates nothing.
struct Timer {
    fired: Vec<(Instant, u32)>,
    paints: u32,
}

impl Body for Timer {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(40.0, 10.0)
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        self.paints += 1;
        #[allow(clippy::cast_precision_loss)]
        let width = 1.0 + (self.paints % 30) as f32;
        cx.fill_rect([0.0, 0.0, width, 4.0], kui_records::Paint::slot(1));
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Event::Deadline { at } = *event else {
            return Handled::No;
        };
        self.fired.push((at, cx.covered_epoch()));
        let node = cx.node();
        cx.lease().dirty(node, LaneBits::from_bits(1 << PAINT));
        Handled::Yes
    }
}

struct Root;

impl Body for Root {}

/// A segment root: a node with no segment is never painted.
fn painting() -> MountSpec {
    MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
        overlay: false,
        root: true,
    })
}

/// A settled window holding one [`Timer`].
fn window() -> (Harness, NodeId) {
    let mut node = None;
    let mut harness = Harness::with_root(Env::PANEL, Config::default(), |cx| {
        let root = cx.root();
        node = Some(
            cx.mount(
                Some(root),
                At::End,
                painting(),
                Timer {
                    fired: Vec::with_capacity(4),
                    paints: 0,
                },
            )
            .expect("the timer mounts"),
        );
        Root
    });
    harness.steps(16);
    (harness, node.expect("mounted"))
}

fn fired(harness: &Harness, node: NodeId) -> &[(Instant, u32)] {
    &harness.body::<Timer>(node).expect("the timer").fired
}

/// Arm `node`'s deadline `after` from now through a lease, with no
/// allocation, and run the edit's wake. Returns the deadline.
fn arm(harness: &mut Harness, node: NodeId, after: Duration) -> Instant {
    let at = harness.now() + after;
    let before = Snapshot::now();
    assert!(harness.edit(|lease| lease.arm_deadline(node, Some(at))));
    assert_eq!(Snapshot::now().since(before).allocs(), 0, "the arm");
    let now = harness.now();
    harness.run_until(now);
    at
}

/// An idle window with a deadline armed: no wake and no frame before it,
/// one wake and one frame at it (its handler's), then idle again.
#[test]
fn an_idle_window_wakes_once_for_a_deadline() {
    let control = Snapshot::now();
    drop(std::hint::black_box(vec![0_u8; 8]));
    assert!(
        Snapshot::now().since(control).allocs() > 0,
        "the count counts"
    );
    let (mut harness, node) = window();
    let presents = harness.presents();
    let at = arm(&mut harness, node, 300 * MS);
    assert_eq!(harness.presents(), presents, "arming draws nothing");
    assert_eq!(harness.core().phases().next_deadline(), Some(at));
    assert_eq!(harness.armed(), Some(at), "the loop waits on its link");
    assert_eq!(harness.run_until(at - MS), 0, "no wake before it");
    assert_eq!(harness.presents(), presents);
    assert!(fired(&harness, node).is_empty());
    let due = harness.steps(4);
    assert_eq!((due.builds, due.frames), (1, 1), "its frame: {due:?}");
    assert_eq!(due.allocs.allocs(), 0, "the fire and its frame");
    assert_eq!(fired(&harness, node), [(at, 0)], "once, at its instant");
    assert_eq!(harness.core().phases().next_deadline(), None);
    assert_eq!(harness.armed(), None);
    let later = harness.now() + 10 * S;
    assert_eq!(harness.run_until(later), 0, "idle again");
    assert_eq!(harness.presents(), presents + 1);
}

/// A cancel before the deadline (a pointer's leave before a tooltip's
/// delay): no wake and no frame at the old time.
#[test]
fn a_cancelled_deadline_costs_nothing_at_its_old_time() {
    let (mut harness, node) = window();
    let presents = harness.presents();
    let at = arm(&mut harness, node, 300 * MS);
    assert!(harness.edit(|lease| lease.arm_deadline(node, None)));
    let edit = harness.steps(2);
    assert_eq!(edit.frames, 0, "the edit draws nothing: {edit:?}");
    assert_eq!(harness.core().phases().next_deadline(), None);
    assert_eq!(harness.armed(), None, "the link's deadline is gone");
    assert_eq!(harness.run_until(at + S), 0, "no wake at the old time");
    let run = harness.steps(16);
    assert_eq!(run.builds, 0, "no frame: {run:?}");
    assert_eq!(harness.presents(), presents);
    assert!(fired(&harness, node).is_empty());
}

/// A deadline that passes while the window is covered wakes nothing; it
/// fires at the first dispatch after the window shows (the exposure
/// frame's), once, and its handler sees the cover counted.
#[test]
fn a_deadline_passed_while_covered_fires_when_the_window_shows() {
    let (mut harness, node) = window();
    let at = arm(&mut harness, node, 300 * MS);
    assert_eq!(harness.core().phases().covered_epoch(), 0);
    harness.send(WindowEvent::Occluded { occluded: true });
    let now = harness.now();
    harness.run_until(now);
    assert_eq!(harness.core().phases().covered_epoch(), 1, "the cover");
    assert_eq!(harness.armed(), None, "a covered window arms nothing");
    let presents = harness.presents();
    assert_eq!(harness.run_until(at + 10 * S), 0, "covered: no wake");
    assert_eq!(harness.presents(), presents);
    assert!(fired(&harness, node).is_empty(), "nor a fire while covered");
    harness.send(WindowEvent::Occluded { occluded: false });
    let shown = harness.steps(16);
    assert_eq!(
        (shown.builds, shown.frames),
        (1, 1),
        "the exposure frame, which its handler's repaint joins: {shown:?}"
    );
    assert_eq!(
        fired(&harness, node),
        [(at, 2)],
        "late, once, the cover and the show counted"
    );
    assert_eq!(harness.core().phases().next_deadline(), None);
}

/// A cover that ends before the deadline (a short Space switch inside a
/// tooltip's delay): once shown, the loop waits on the deadline again, no
/// wake and no frame before it, one at it, and its handler sees the cover.
#[test]
fn a_cover_that_ends_before_the_deadline_leaves_it_waiting() {
    let (mut harness, node) = window();
    let at = arm(&mut harness, node, 300 * MS);
    harness.send(WindowEvent::Occluded { occluded: true });
    let now = harness.now();
    harness.run_until(now);
    assert_eq!(harness.armed(), None, "a covered window arms nothing");
    let shown_at = harness.now() + 100 * MS;
    assert_eq!(harness.run_until(shown_at), 0, "covered: no wake");
    harness.send(WindowEvent::Occluded { occluded: false });
    // The exposure frame, then the link's idle refreshes until it stops.
    let shown = harness.steps(16);
    assert_eq!(
        (shown.builds, shown.frames),
        (1, 1),
        "the exposure frame alone: {shown:?}"
    );
    assert!(harness.now() < at, "shown before the deadline");
    assert!(fired(&harness, node).is_empty(), "not yet due");
    assert_eq!(harness.armed(), Some(at), "the loop waits on it again");
    let presents = harness.presents();
    assert_eq!(harness.run_until(at - MS), 0, "no wake before it");
    assert_eq!(harness.presents(), presents, "nor a frame");
    let due = harness.steps(4);
    assert_eq!((due.builds, due.frames), (1, 1), "its frame: {due:?}");
    assert_eq!(fired(&harness, node), [(at, 2)], "once, at its instant");
    assert_eq!(harness.armed(), None);
}
