//! The incremental-against-fresh oracle's own checks (KUI v2 A5), run
//! against defects planted on purpose.
//!
//! An oracle that never fails proves nothing, so each check gets a case it
//! must catch: the frame comparison must see a one-cent price change, and an
//! element that reads state no write marks dirty must trip the frame
//! comparison, the recompute-on-hit check of the cache that hides it (the
//! layout owner for a hidden size, a repaint boundary for a hidden colour)
//! and, for the stale replay, the damage check. The `Memo<V>` and the two
//! shape-cache checks are planted the same way in `kui`'s own unit tests
//! (`component::memo`, `text::measurer`, `component::primitives::text`),
//! where a stale entry can be put in place directly. The oracle's per-write
//! check that a price write reaches its row's `Memo` on the dirty-inner arm
//! must fail when no such skip is taken.

#[allow(
    dead_code,
    reason = "the shared A5 fixture; this test uses part of it, and the oracle test checks the rest"
)]
mod incremental_oracle_support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use incremental_oracle_support::{
    CanonicalFrame, Drawn, Driven, FreshScope, Incremental, Model, Op, Rng, check_damage,
    diff_frames, fresh_frame, measurer_of, pumped_frame, settle,
};
use kui::component::{AnyView, BuildContext, DirtyFlags, Element, LayoutCtx, View};
use kui::incremental_oracle;
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Point, Rect, Size};
use kui::prelude::{Color, Observable, ScrollOffset, TextView, VStack, VisualModifiers};
use kui::render::RenderContext;
use kui::text::TextMeasurer;
use kui::{Reactive, ReactiveContext};
use kui_test::Harness;

#[test]
fn the_frame_comparison_sees_a_one_cent_price_change() {
    let model = Model::initial(&mut Rng::new(7));
    let base = fresh_frame(&model, ScrollOffset::default(), None);
    let again = fresh_frame(&model, ScrollOffset::default(), None);
    if let Some(diff) = diff_frames(&base, &again) {
        panic!("two fresh builds of one state differ:\n{}", diff.summary);
    }

    let mut changed = model.clone();
    changed.rows[0].price += 1;
    let moved = fresh_frame(&changed, ScrollOffset::default(), None);
    let diff = diff_frames(&base, &moved).expect("a one-cent price change must show in the frame");
    assert!(
        diff.summary.contains("display list"),
        "the price text is drawn, so the display lists differ:\n{}",
        diff.summary
    );
}

/// The oracle asserts, per price write on a checked harness, that the frame
/// applying it checked a `Memo` skip kui took with a dirty inner. Planted
/// here: the caches are bypassed while the write is applied, so the row's
/// `Memo<Quote>` rebuilds instead of skipping, and the check must fire.
#[test]
#[should_panic(expected = "checked no Memo skip taken with a dirty inner")]
fn the_memo_check_fails_when_a_price_write_takes_no_memo_skip() {
    let model = Model::initial(&mut Rng::new(1));
    let row = model.rows[0].clone();
    let mut incremental = Incremental::new(model, &[true]);
    let _no_memo_skip = FreshScope::enter();
    incremental.apply(&Op::Price {
        id: row.id,
        cents: row.price + 1,
    });
}

// ---------------------------------------------------------------------------
// Planted defect: an element that reads state no write marks dirty

/// What the planted element shows: its width for the layout case, its colour
/// for the paint case. Nothing marks the element dirty when it changes, so a
/// cache keeps the old value until the oracle notices.
#[derive(Clone)]
struct Hidden {
    width: Arc<AtomicU32>,
    blue: Arc<AtomicU32>,
}

impl Hidden {
    fn new(width: u32) -> Self {
        Self {
            width: Arc::new(AtomicU32::new(width)),
            blue: Arc::new(AtomicU32::new(0)),
        }
    }
}

struct HiddenElement {
    id: ElementId,
    hidden: Hidden,
    dirty: DirtyFlags,
}

impl View for Hidden {
    type Element = HiddenElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        HiddenElement {
            id: ElementId::new(),
            hidden: self.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for HiddenElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let width = self.hidden.width.load(Ordering::Relaxed) as f32;
        constraints.constrain(Size::new(width, 10.0))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let color = if self.hidden.blue.load(Ordering::Relaxed) == 0 {
            Color::RED
        } else {
            Color::BLUE
        };
        ctx.fill_rect(Rect::new(Point::ZERO, size), color);
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

/// A label scope above the planted element; writing the label re-lays the
/// stack and repaints the frame, so the planted element's caches get hit.
fn planted_harness(label: &Observable<String>, hidden: &Hidden, boundary: bool) -> Harness {
    let label = label.clone();
    let hidden = hidden.clone();
    let mut h = Harness::builder()
        .size(320.0, 200.0)
        .deterministic_font()
        .record_dispatch(false)
        .build(move || -> Box<dyn AnyView> {
            let text =
                Reactive::scope(move |cx: &mut ReactiveContext<'_>| TextView::new(cx.read(&label)));
            if boundary {
                Box::new(VStack::new((text, hidden.repaint_boundary())))
            } else {
                Box::new(VStack::new((text, hidden)))
            }
        });
    settle(&mut h);
    h
}

/// Change the hidden state, then write the label: the incremental frame now
/// shows the old hidden state wherever a cache kept it.
fn plant(h: &mut Harness, label: &Observable<String>, hidden: &Hidden) {
    hidden.width.store(90, Ordering::Relaxed);
    hidden.blue.store(1, Ordering::Relaxed);
    label.set("a longer label".to_owned());
    settle(h);
}

/// The planted tree built fresh at the planted element's current state.
fn planted_fresh_frame(label: &str, hidden: &Hidden, boundary: bool) -> CanonicalFrame {
    let _fresh = FreshScope::enter();
    let mut h = planted_harness(&Observable::new(label.to_owned()), hidden, boundary);
    pumped_frame(&mut h)
}

#[test]
fn the_frame_comparison_sees_a_size_the_layout_cache_kept() {
    let label = Observable::new("label".to_owned());
    let hidden = Hidden::new(40);
    let mut h = planted_harness(&label, &hidden, false);
    plant(&mut h, &label, &hidden);
    let incremental = pumped_frame(&mut h);
    let fresh = planted_fresh_frame("a longer label", &hidden, false);
    let diff = diff_frames(&incremental, &fresh).expect("the kept width must show");
    assert!(
        diff.summary.contains("layout rects"),
        "the planted element keeps its old width:\n{}",
        diff.summary
    );
}

#[test]
#[should_panic(expected = "stale layout-cache hit")]
fn the_layout_hit_check_catches_a_size_the_cache_kept() {
    let label = Observable::new("label".to_owned());
    let hidden = Hidden::new(40);
    let mut h = planted_harness(&label, &hidden, false);
    incremental_oracle::set_recompute_on_hit(true);
    plant(&mut h, &label, &hidden);
}

#[test]
fn the_frame_comparison_sees_a_colour_the_boundary_replayed() {
    let label = Observable::new("label".to_owned());
    let hidden = Hidden::new(40);
    let mut h = planted_harness(&label, &hidden, true);
    // Keep the width: only the colour is hidden in this case.
    hidden.width.store(40, Ordering::Relaxed);
    hidden.blue.store(1, Ordering::Relaxed);
    label.set("a longer label".to_owned());
    settle(&mut h);
    let incremental = pumped_frame(&mut h);
    let fresh = planted_fresh_frame("a longer label", &hidden, true);
    let diff = diff_frames(&incremental, &fresh).expect("the replayed colour must show");
    assert!(
        diff.summary.contains("display list") && !diff.summary.contains("layout rects"),
        "only the paint differs:\n{}",
        diff.summary
    );
}

#[test]
#[should_panic(expected = "stale repaint-boundary replay")]
fn the_replay_check_catches_a_colour_the_boundary_replayed() {
    let label = Observable::new("label".to_owned());
    let hidden = Hidden::new(40);
    let mut h = planted_harness(&label, &hidden, true);
    incremental_oracle::set_recompute_on_hit(true);
    hidden.blue.store(1, Ordering::Relaxed);
    label.set("a longer label".to_owned());
    settle(&mut h);
}

#[test]
fn the_damage_check_sees_a_replayed_colour_the_damage_misses() {
    // The stale replay of the case above, through the damage check. The new
    // label has the old one's letters, so the stack keeps its width and the
    // boundary replays in place: the compositor's damage for the frame covers
    // the label and skips the boundary's slice (a cache hit identical to the
    // frame before), so the colour a fresh build draws there is not covered.
    // (A longer label would move the boundary, and a moved slice is damaged
    // at both positions.)
    let label = Observable::new("label".to_owned());
    let hidden = Hidden::new(40);
    let mut driven = Driven::new(planted_harness(&label, &hidden, true));
    let before = driven.last.clone().expect("the harness has rendered");
    hidden.blue.store(1, Ordering::Relaxed);
    label.set("lebal".to_owned());
    driven.pump();
    let drawn = driven.last.as_ref().expect("the pump rendered");
    assert_eq!(
        drawn.moved_replays, 0,
        "the boundary must replay in place for this case"
    );
    assert_ne!(
        drawn.display, before.display,
        "the label change must reach the frame"
    );
    let damage = driven
        .last_damage
        .clone()
        .expect("the pump computed damage");
    let fresh = {
        let _fresh = FreshScope::enter();
        let mut h = planted_harness(&Observable::new("lebal".to_owned()), &hidden, true);
        let measurer = measurer_of(&h);
        h.pump_with(|recorded| Drawn::from_recorded(recorded, &measurer))
    };
    let viewport = driven.harness.container_mut().size();
    let measurer = driven.harness.environment().get::<TextMeasurer>().cloned();
    let problem = check_damage(&before, &fresh, &damage, viewport, measurer.as_ref())
        .expect_err("the replayed colour's region is not damaged");
    let blue = format!("{:?}", Color::BLUE);
    assert!(
        problem.contains("drawn now") && problem.contains(&blue),
        "the miss is the planted element's new colour:\n{problem}"
    );
}
