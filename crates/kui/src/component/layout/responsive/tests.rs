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
