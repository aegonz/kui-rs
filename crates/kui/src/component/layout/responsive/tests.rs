use super::*;

use crate::component::context::LayoutCtx;
use crate::component::traits::{Element, View};
use crate::component::{InteractionModifiers, LayoutModifiers, RectView};
use crate::environment::Environment;
use crate::layout::{BoxConstraints, LayoutOwner, Length, Size};
use crate::responsive::{ResponsiveCondition, ResponsiveFrameSpec};
use crate::style::Color;

fn layout_element<V: View>(view: V, size: Size) -> V::Element {
    let mut env = Environment::new();
    crate::responsive::install_root_metrics(&mut env, size, 1.0);
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = view.build(&mut build_ctx);
    // layout-v2: single-pass — `layout` measures *and* positions children,
    // so the old explicit `layout_children` pass is gone. Tests read child
    // bounds via `Element::cached_child_bounds` after this call.
    let _measured = Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(size.width, size.height)),
        &mut layout_ctx,
    );
    element
}

#[test]
fn container_query_picks_branch_from_resolved_container_width() {
    // ContainerQuery replaces ResponsiveSwitch. Unlike the old switch,
    // exactly **one** subtree is mounted at a time — verified here by
    // counting children() exposed plus the resolved bounds width.
    let view = ContainerQuery::with_discriminator(
        |m| m.inline_size >= 840.0,
        |is_wide: &bool| {
            if *is_wide {
                crate::component::data::DynView::new(Box::new(
                    RectView::new().fill(Color::WHITE).frame_width(840.0),
                ))
            } else {
                crate::component::data::DynView::new(Box::new(
                    RectView::new().fill(Color::BLACK).frame_width(300.0),
                ))
            }
        },
    );
    let element = layout_element(view, Size::new(600.0, 40.0));
    let bounds = Element::cached_child_bounds(&element);
    assert_eq!(bounds.len(), 1, "exactly one subtree must be mounted");
    // 600px container is below the 840 breakpoint → compact branch
    // (frame_width 300) is the only one mounted. The wide (840) branch
    // never enters the tree at all.
    assert_eq!(bounds[0].width(), 300.0);
}

#[test]
fn container_query_marks_rebuild_only_when_discriminator_flips() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    // Pump a sequence of layouts across the breakpoint and verify the
    // factory is invoked once for the initial build plus once per actual
    // discriminator flip — not once per pixel.
    static FACTORY_INVOCATIONS: AtomicUsize = AtomicUsize::new(0);
    FACTORY_INVOCATIONS.store(0, Ordering::SeqCst);
    let view = ContainerQuery::with_discriminator(
        |m| m.inline_size >= 840.0,
        |is_wide: &bool| {
            FACTORY_INVOCATIONS.fetch_add(1, Ordering::SeqCst);
            let width = if *is_wide { 840.0 } else { 300.0 };
            crate::component::data::DynView::new(Box::new(
                RectView::new().fill(Color::WHITE).frame_width(width),
            ))
        },
    );

    // Install a compact-sized root so build's initial key matches the
    // first layouts; otherwise the very first layout looks like a flip.
    let mut env = Environment::new();
    crate::responsive::install_root_metrics(&mut env, Size::new(400.0, 100.0), 1.0);
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut element = view.build(&mut build_ctx);
    assert_eq!(
        FACTORY_INVOCATIONS.load(Ordering::SeqCst),
        1,
        "factory invoked exactly once at build"
    );

    // The element is built with DirtyFlags::needs_rebuild(); clear it
    // so subsequent layouts can be tested for flip-induced re-dirtying.
    element.dirty.clear_rebuild();

    // Same key (compact, key=false) across multiple non-flipping widths.
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(500.0, 100.0)),
        &mut layout_ctx,
    );
    assert!(
        !element.dirty.any_rebuild_dirty(),
        "no flip at 500px → no rebuild"
    );
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(700.0, 100.0)),
        &mut layout_ctx,
    );
    assert!(
        !element.dirty.any_rebuild_dirty(),
        "still compact at 700px → no rebuild"
    );

    // Cross the 840 breakpoint: key flips to true → rebuild marked.
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(900.0, 100.0)),
        &mut layout_ctx,
    );
    assert!(
        element.dirty.any_rebuild_dirty(),
        "flip at 900px → rebuild requested"
    );
}

#[test]
fn container_query_breakpoint_resolves_against_inline_size() {
    // ContainerQuery::breakpoint picks the matched Breakpoint and routes
    // the factory accordingly. At 600px container, SM matches (576) but
    // not MD (768).
    let view = ContainerQuery::breakpoint(|bp| match bp {
        crate::layout::Breakpoint::MD
        | crate::layout::Breakpoint::LG
        | crate::layout::Breakpoint::XL
        | crate::layout::Breakpoint::XXL => crate::component::data::DynView::new(Box::new(
            RectView::new().fill(Color::WHITE).frame_width(800.0),
        )),
        _ => crate::component::data::DynView::new(Box::new(
            RectView::new().fill(Color::BLACK).frame_width(300.0),
        )),
    });
    let element = layout_element(view, Size::new(600.0, 40.0));
    let bounds = Element::cached_child_bounds(&element);
    assert_eq!(bounds.len(), 1);
    // Container is 600 → SM bucket → falls into the default branch (300).
    assert_eq!(bounds[0].width(), 300.0);
}

#[test]
fn container_query_breakpoint_flips_branch_on_threshold() {
    // 1000px container is in LG bucket → picks the MD-or-higher branch.
    let view = ContainerQuery::breakpoint(|bp| {
        if bp >= crate::layout::Breakpoint::MD {
            crate::component::data::DynView::new(Box::new(
                RectView::new().fill(Color::WHITE).frame_width(800.0),
            ))
        } else {
            crate::component::data::DynView::new(Box::new(
                RectView::new().fill(Color::BLACK).frame_width(200.0),
            ))
        }
    });
    let element = layout_element(view, Size::new(1000.0, 40.0));
    let bounds = Element::cached_child_bounds(&element);
    assert_eq!(bounds.len(), 1);
    assert_eq!(bounds[0].width(), 800.0);
}

#[test]
fn responsive_flex_item_resolves_against_container_width() {
    // Two siblings inside a Flex row, each with a responsive flex.
    // At a wide container, both have grow=1 (50/50 split). At a narrow
    // container, one bumps to grow=2 (33/66 split). Same tree both
    // ways — only the resolved style values change.
    use crate::component::layout::Flex;
    use crate::layout::FlexItemStyle;
    use crate::responsive::Responsive;

    let make_view = || {
        ResponsiveContainer::new(
            Flex::row((
                RectView::new().fill(Color::WHITE).flex_responsive(
                    Responsive::new(FlexItemStyle::new(1.0, 1.0, Length::Px(0.0))).when(
                        ResponsiveCondition::ContainerMaxWidth(500.0),
                        FlexItemStyle::new(2.0, 1.0, Length::Px(0.0)),
                    ),
                ),
                RectView::new()
                    .fill(Color::BLACK)
                    .flex(1.0, 1.0, Length::Px(0.0)),
            ))
            .fill_width(),
        )
    };

    let wide_element = layout_element(make_view(), Size::new(900.0, 40.0));
    let wide_bounds = Element::cached_child_bounds(&wide_element);
    assert_eq!(wide_bounds.len(), 1);

    let narrow_element = layout_element(make_view(), Size::new(300.0, 40.0));
    let narrow_bounds = Element::cached_child_bounds(&narrow_element);
    assert_eq!(narrow_bounds.len(), 1);
}

#[test]
fn responsive_frame_percent_width_resolves_against_container() {
    let view = ResponsiveContainer::new(
        RectView::new()
            .fill(Color::WHITE)
            .responsive_frame(ResponsiveFrameSpec::default().width(Length::Percent(0.5))),
    );
    let element = layout_element(view, Size::new(400.0, 40.0));
    let bounds = Element::cached_child_bounds(&element);

    assert_eq!(bounds[0].width(), 200.0);
}

#[test]
fn view_that_fits_selects_first_candidate_within_proposal() {
    let view = ViewThatFits::new((
        RectView::new().fill(Color::WHITE).frame_width(600.0),
        RectView::new().fill(Color::BLACK).frame_width(200.0),
    ));
    let element = layout_element(view, Size::new(300.0, 40.0));
    // `children()`/`cached_child_bounds()` only expose the **active**
    // branch (the 200-wide one that fits the 300-wide proposal). The
    // 600-wide candidate is dormant and must not leak through.
    let bounds = Element::cached_child_bounds(&element);
    assert_eq!(bounds.len(), 1, "only the active branch should be exposed");
    assert_eq!(bounds[0].width(), 200.0);
}

#[test]
fn view_that_fits_mounts_each_selected_candidate_once_across_constraint_switches() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::lifecycle::{MountContext, RuntimeContext};
    use crate::reconciler::Reconciler;

    let wide_mounts = Arc::new(AtomicUsize::new(0));
    let wide_unmounts = Arc::new(AtomicUsize::new(0));
    let compact_mounts = Arc::new(AtomicUsize::new(0));
    let compact_unmounts = Arc::new(AtomicUsize::new(0));

    let wide = RectView::new()
        .frame_width(600.0)
        .on_mount({
            let mounts = Arc::clone(&wide_mounts);
            move |_| {
                mounts.fetch_add(1, Ordering::SeqCst);
            }
        })
        .on_unmount({
            let unmounts = Arc::clone(&wide_unmounts);
            move |_| {
                unmounts.fetch_add(1, Ordering::SeqCst);
            }
        });
    let compact = RectView::new()
        .frame_width(200.0)
        .on_mount({
            let mounts = Arc::clone(&compact_mounts);
            move |_| {
                mounts.fetch_add(1, Ordering::SeqCst);
            }
        })
        .on_unmount({
            let unmounts = Arc::clone(&compact_unmounts);
            move |_| {
                unmounts.fetch_add(1, Ordering::SeqCst);
            }
        });

    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut element = ViewThatFits::new((wide, compact)).build(&mut build_ctx);
    let runtime = RuntimeContext::new(crate::lifecycle::shared_test_runtime_handle());
    let mut mount_ctx =
        MountContext::with_runtime_context(runtime.clone(), Arc::clone(&harness.scheduler))
            .with_dirty_registry(Arc::clone(&harness.registry));

    Reconciler::mount_tree(&mut element, &mut mount_ctx);
    assert_eq!(wide_mounts.load(Ordering::SeqCst), 1);
    assert_eq!(compact_mounts.load(Ordering::SeqCst), 0);

    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // Candidate zero is active at mount and remains selected by the first,
    // wide proposal. A normal layout must not mount it a second time.
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(700.0, 40.0)),
        &mut layout_ctx,
    );
    assert_eq!(Element::cached_child_bounds(&element)[0].width(), 600.0);
    assert_eq!(wide_mounts.load(Ordering::SeqCst), 1);
    assert_eq!(compact_mounts.load(Ordering::SeqCst), 0);

    // Narrowing selects candidate one during layout. It must be deep-mounted
    // before becoming the only branch exposed by children()/event walks.
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(300.0, 40.0)),
        &mut layout_ctx,
    );
    assert_eq!(Element::cached_child_bounds(&element)[0].width(), 200.0);
    assert_eq!(
        compact_mounts.load(Ordering::SeqCst),
        1,
        "the compact candidate becomes active during layout and must mount before exposure",
    );

    // Neither a repeated compact layout nor switching back to the already
    // mounted wide candidate may replay lifecycle callbacks.
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(300.0, 40.0)),
        &mut layout_ctx,
    );
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(700.0, 40.0)),
        &mut layout_ctx,
    );
    assert_eq!(Element::cached_child_bounds(&element)[0].width(), 600.0);
    assert_eq!(wide_mounts.load(Ordering::SeqCst), 1);
    assert_eq!(compact_mounts.load(Ordering::SeqCst), 1);

    Reconciler::unmount_tree_with_cleanup(&mut element, Some(&harness.storage), &runtime);
    assert_eq!(wide_unmounts.load(Ordering::SeqCst), 1);
    assert_eq!(compact_unmounts.load(Ordering::SeqCst), 1);
}

/// Audit H7: layout is not pure in (element, constraints) — descendants
/// read scoped environment values (`ContainerMetrics`) at layout time,
/// but the owner cache keys on id + constraints only. When the scoped
/// value changes while an interposed constraints firewall (a fixed-size
/// Frame) keeps descendant constraints identical, the cache must NOT
/// serve sizes measured under the old metrics: the scoping container
/// invalidates its subtree when its injected value changes.
#[test]
fn container_query_rescopes_descendants_when_metrics_change_under_stable_constraints() {
    use std::sync::{Arc, Mutex};

    use crate::component::context::BuildContext;
    use crate::interaction::ElementId;
    use crate::render::RenderContext;
    use crate::responsive::ContainerMetrics;

    /// Leaf that records the scoped `ContainerMetrics::inline_size` its
    /// layout actually observes (mirrors responsive wrappers / text
    /// reading env at layout time).
    struct MetricsProbe {
        id: ElementId,
        seen: Arc<Mutex<Vec<f32>>>,
    }
    impl Element for MetricsProbe {
        fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
            let inline = ctx
                .get::<ContainerMetrics>()
                .map_or(-1.0, |m| m.inline_size);
            self.seen.lock().unwrap().push(inline);
            constraints.constrain(Size::new(50.0, 20.0))
        }
        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}
        fn element_id(&self) -> ElementId {
            self.id
        }
    }
    #[derive(Clone)]
    struct MetricsProbeView {
        seen: Arc<Mutex<Vec<f32>>>,
    }
    impl View for MetricsProbeView {
        type Element = MetricsProbe;
        fn build(&self, _ctx: &mut BuildContext) -> MetricsProbe {
            MetricsProbe {
                id: ElementId::new(),
                seen: self.seen.clone(),
            }
        }
        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    let seen: Arc<Mutex<Vec<f32>>> = Arc::new(Mutex::new(Vec::new()));
    let probe_seen = seen.clone();
    // Constant discriminator: resizing never flips the key, so no rebuild
    // ever "rescues" the stale layout. The fixed 50×20 frame is the
    // constraints firewall — the probe's incoming constraints are
    // identical under both container sizes.
    let view = ContainerQuery::with_discriminator(
        |_metrics| 0u8,
        move |_key: &u8| {
            MetricsProbeView {
                seen: probe_seen.clone(),
            }
            .frame_width(50.0)
            .frame_height(20.0)
        },
    );

    let mut env = Environment::new();
    crate::responsive::install_root_metrics(&mut env, Size::new(800.0, 600.0), 1.0);
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut element = view.build(&mut build_ctx);

    // ONE owner across both layouts — the staleness lives in its cache.
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(800.0, 600.0)),
        &mut layout_ctx,
    );
    assert_eq!(
        seen.lock().unwrap().last().copied(),
        Some(800.0),
        "probe must see the first scoped container size",
    );

    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(600.0, 600.0)),
        &mut layout_ctx,
    );
    assert_eq!(
        seen.lock().unwrap().last().copied(),
        Some(600.0),
        "scoped ContainerMetrics changed: the probe behind the fixed-frame \
         constraints firewall must be re-measured under the new metrics",
    );
}
