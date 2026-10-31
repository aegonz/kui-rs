//! Regression: a child that ends a frame **layout-dirty but rebuild-clean**,
//! sitting under a **clean, layout-cached intermediate ancestor**, must still
//! be re-laid-out. On the buggy code it is NOT — the ancestor's per-element
//! layout memo (`LifecycleElement::layout`) and container caches (e.g.
//! `StackElement::layout`) hit their caches and never recurse into the child,
//! so the child's `layout()` is silently skipped.
//!
//! # The bug
//!
//! A reconcile clears an element's `needs_rebuild` but DELIBERATELY leaves
//! `needs_layout` set (the residue the per-element layout memo relies on).
//! That leaves the element "layout-dirty but rebuild-clean": `any_dirty()`
//! (the rebuild axis = `needs_rebuild || descendant_dirty`) reports false, so
//! the reconciler's `refresh_descendant_dirty` resets every ancestor's
//! `descendant_dirty` back to false. Nothing then tells those ancestors that a
//! descendant still needs measuring, and every layout cache that gates on
//! `!needs_layout` hits — so the layout pass never descends and the
//! layout-dirty descendant is never re-measured. Live, that surfaced as the
//! scrub widget being built but never laid out → rendered blank.
//!
//! # Why this shape
//!
//! Two earlier shapes did NOT reproduce:
//!   * A freshly-built probe keeps `needs_rebuild` into the swap frame, which
//!     keeps `descendant_dirty` propagated, so descent happens.
//!   * A reused probe that is a DIRECT child of a `Stack` is re-measured by the
//!     stack's own `measure_natural_sizes` / cross-axis pass.
//!
//! The bug needs an **intermediate** clean ancestor whose `layout()` memo can
//! hit (here a nested `VStack`); the root stack is always laid out fresh, so a
//! probe placed directly under it is masked by the stack's re-measure. The
//! companion `relaid_out_when_direct_child_of_root_stack` pins that contrast.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kui::component::layout::VStack;
use kui::component::primitives::TextView;
use kui::component::{AnyView, BuildContext, DirtyFlags, DirtyKind, Element, LayoutCtx, View};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Size};
use kui::render::RenderContext;
use kui::state::Observable;
use kui::{DynView, Reactive, ReactiveContext};
use kui_test::Harness;

/// A probe element whose id is marked `Rebuild`-dirty directly by the test.
/// The reconciler's dirty-path walk marks ONLY the
/// probe with `mark_rebuild()` (→ `needs_layout = true`) plus the ancestor
/// spine with `descendant_dirty`. After the probe's rebuild clears its rebuild
/// flag and `refresh_descendant_dirty` recomputes the ancestors, the probe is
/// rebuild-clean but still `needs_layout = true`, and every ancestor's
/// `descendant_dirty` has been reset to false — the exact
/// "layout-dirty-but-rebuild-clean under a clean ancestor" terminal state.
struct LayoutProbeElement {
    id: ElementId,
    layout_count: Arc<AtomicUsize>,
    render_count: Arc<AtomicUsize>,
    /// `self.dirty.needs_layout` snapshotted at the start of each `render()`.
    observed_needs_layout_at_render: Arc<AtomicBool>,
    dirty: DirtyFlags,
}

#[derive(Clone)]
struct LayoutProbeView {
    layout_count: Arc<AtomicUsize>,
    render_count: Arc<AtomicUsize>,
    observed_needs_layout_at_render: Arc<AtomicBool>,
    probe_id: Arc<Mutex<Option<ElementId>>>,
}

impl View for LayoutProbeView {
    type Element = LayoutProbeElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        *self.probe_id.lock().expect("probe id mutex poisoned") = Some(id);
        LayoutProbeElement {
            id,
            layout_count: self.layout_count.clone(),
            render_count: self.render_count.clone(),
            observed_needs_layout_at_render: self.observed_needs_layout_at_render.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.layout_count = self.layout_count.clone();
        element.render_count = self.render_count.clone();
        element.observed_needs_layout_at_render = self.observed_needs_layout_at_render.clone();
        // No explicit dirty mark and no structural/content change reported:
        // the only reason this element is layout-dirty is the dirty-path
        // walk's `mark_rebuild()` (→ `needs_layout = true`) that the
        // framework's `clear_rebuild()` then leaves half-set.
        false
    }
}

impl Element for LayoutProbeElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        self.layout_count.fetch_add(1, Ordering::Relaxed);
        let size = Size::new(
            if constraints.has_bounded_width() {
                constraints.max.width
            } else {
                50.0
            },
            if constraints.has_bounded_height() {
                constraints.max.height
            } else {
                20.0
            },
        );
        constraints.constrain(size)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {
        self.render_count.fetch_add(1, Ordering::Relaxed);
        self.observed_needs_layout_at_render
            .store(self.dirty.needs_layout, Ordering::Relaxed);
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

/// Harness wiring shared by both tests. `intermediate_ancestor` toggles the
/// only structural difference: when true the probe sits under a nested
/// `VStack` (a clean, layout-cached intermediate ancestor); when false it is a
/// direct child of the root `VStack`.
struct Probe {
    layout_count: Arc<AtomicUsize>,
    render_count: Arc<AtomicUsize>,
    observed_needs_layout_at_render: Arc<AtomicBool>,
    probe_id: Arc<Mutex<Option<ElementId>>>,
    sibling_obs: Arc<Observable<i64>>,
    harness: Harness,
}

fn build_probe(intermediate_ancestor: bool) -> Probe {
    let layout_count = Arc::new(AtomicUsize::new(0));
    let render_count = Arc::new(AtomicUsize::new(0));
    let observed = Arc::new(AtomicBool::new(false));
    let probe_id = Arc::new(Mutex::new(None));
    // A separate observable wired into a sibling `TextView`. Firing it forces
    // a top-level rebuild + a genuine layout pass (`ViewContainer::layout`
    // does NOT early-return), so the test proves the probe is skipped *while a
    // layout pass is actually running* — not merely because no layout ran.
    let sibling_obs = Arc::new(Observable::new(0_i64));

    let lc_f = layout_count.clone();
    let rc_f = render_count.clone();
    let obs_f = observed.clone();
    let probe_id_f = Arc::clone(&probe_id);
    let sibling_obs_f = Arc::clone(&sibling_obs);
    let harness = Harness::legacy(move || {
        // Only the sibling text owns the observable dependency. The probe and
        // both VStack ancestors remain outside that scope, so a sibling write
        // cannot conservatively dirty the invariant's supposedly-clean spine.
        let sibling = Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            TextView::new(format!("sibling={}", ctx.read(sibling_obs_f.as_ref())))
        });
        let probe = LayoutProbeView {
            layout_count: lc_f,
            render_count: rc_f,
            observed_needs_layout_at_render: obs_f,
            probe_id: probe_id_f,
        };
        Box::new(DynView::new(if intermediate_ancestor {
            Box::new(VStack::new((
                sibling,
                // Nested VStack = the clean intermediate ancestor whose layout
                // memo short-circuits descent into the probe.
                VStack::new((probe,)),
            ))) as Box<dyn AnyView>
        } else {
            Box::new(VStack::new((sibling, probe))) as Box<dyn AnyView>
        }))
    });

    Probe {
        layout_count,
        render_count,
        observed_needs_layout_at_render: observed,
        probe_id,
        sibling_obs,
        harness,
    }
}

#[test]
fn layout_dirty_child_under_clean_ancestor_is_relaid_out() {
    let mut p = build_probe(/* intermediate_ancestor */ true);
    p.harness.pump_until_idle();

    let layout_after_mount = p.layout_count.load(Ordering::Relaxed);
    let render_after_mount = p.render_count.load(Ordering::Relaxed);
    assert!(
        layout_after_mount >= 1,
        "probe must be laid out at least once during initial mount",
    );

    // Fire both: the probe becomes layout-dirty-but-rebuild-clean, and the
    // sibling forces a real top-level layout pass this same frame.
    let probe_id = p
        .probe_id
        .lock()
        .expect("probe id mutex poisoned")
        .expect("probe mounted");
    p.harness
        .dirty_registry()
        .mark_dirty_with_kind(probe_id, DirtyKind::Rebuild);
    p.sibling_obs.set(1);
    p.harness.pump_until_idle();

    let layout_delta = p.layout_count.load(Ordering::Relaxed) - layout_after_mount;
    let render_delta = p.render_count.load(Ordering::Relaxed) - render_after_mount;
    let still_layout_dirty = p.observed_needs_layout_at_render.load(Ordering::Relaxed);

    eprintln!(
        "[layout_dirty_child] layout_delta={layout_delta} render_delta={render_delta} \
         still_layout_dirty_at_render={still_layout_dirty}"
    );

    assert!(
        render_delta > 0,
        "probe should still be a live element that re-renders \
         (render_delta={render_delta})",
    );

    assert!(
        layout_delta > 0,
        "BUG: a layout-dirty-but-rebuild-clean child under a clean, \
         layout-cached intermediate ancestor was NEVER re-laid-out \
         (layout_delta={layout_delta}). The ancestor's layout memo hit its \
         cache and skipped the descent. Fix: the reconciler must propagate a \
         child's `needs_layout` up as the ancestor's own `needs_layout` so \
         every `!needs_layout`-gated layout cache misses and re-measures. \
         Corroboration: the probe re-rendered (render_delta={render_delta}) \
         but still observed needs_layout=true at render time \
         (still_layout_dirty_at_render={still_layout_dirty}).",
    );
}

/// Companion / control: the SAME probe, made a DIRECT child of the root
/// `VStack` (no intermediate ancestor), IS re-laid-out — the root stack's own
/// child re-measure covers it. Pins that the failure above is caused by the
/// *intermediate* clean ancestor, not by the probe construction itself.
#[test]
fn relaid_out_when_direct_child_of_root_stack() {
    let mut p = build_probe(/* intermediate_ancestor */ false);
    p.harness.pump_until_idle();

    let layout_after_mount = p.layout_count.load(Ordering::Relaxed);

    let probe_id = p
        .probe_id
        .lock()
        .expect("probe id mutex poisoned")
        .expect("probe mounted");
    p.harness
        .dirty_registry()
        .mark_dirty_with_kind(probe_id, DirtyKind::Rebuild);
    p.sibling_obs.set(1);
    p.harness.pump_until_idle();

    let layout_delta = p.layout_count.load(Ordering::Relaxed) - layout_after_mount;
    eprintln!("[direct_child_control] layout_delta={layout_delta}");
    assert!(
        layout_delta > 0,
        "control: a layout-dirty probe placed DIRECTLY under the root stack \
         should be re-laid-out by the stack's own child re-measure \
         (layout_delta={layout_delta}).",
    );
}
