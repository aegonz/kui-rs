//! A child a parent builds while it is being reconciled joins the tree settled.
//!
//! Every element is born marked for rebuild. A parent that builds a child in
//! its rebuild (a branch or a tab switch, a new key, a changed child count, a
//! content whose element type changed behind a view that keeps its own
//! element) builds it from the very view a rebuild would compare it with, so
//! the marks it is born with ask for nothing. Left in place, they keep the path
//! above the child marked until a later pass happens to walk it, and a repaint
//! boundary above or inside the child captures again on every frame instead of
//! replaying.

use super::*;
use crate::animation::AnimationSpec;
use crate::component::data::{DynForEach, DynTabContainer, ForEach, If, TabContainer};
use crate::component::layout::{Grid, GridArea, Track};

/// A view whose element type differs from [`fresh`]'s.
fn leaf() -> RectView {
    RectView::filled(Color::RED).size(10.0, 10.0)
}

/// A view that keeps dirty flags, so a mark it is born with stays visible.
fn fresh() -> impl View + Clone {
    HStack::new((leaf(), TextView::new("row")))
}

fn boxed(view: impl View) -> Box<dyn AnyView> {
    Box::new(view)
}

/// What the frames after the change paint.
#[derive(Clone, Copy, PartialEq)]
enum Then {
    /// The same pixels: every boundary replays the capture taken on the change.
    Replays,
    /// An animation the change started; the tree is clean all the same.
    Animates,
}

fn captures(container: &mut ViewContainer) -> Vec<(ElementId, crate::render::BoundaryCaptureId)> {
    container
        .render_recorded()
        .boundary_slices()
        .iter()
        .map(|slice| (slice.boundary_id, slice.capture_id))
        .collect()
}

/// Whether `element` or anything below it keeps a rebuild mark. Below a parent
/// that keeps no flags a mark is hidden from the path above, but a repaint
/// boundary under that parent would see it.
fn keeps_a_rebuild_mark(element: &dyn crate::component::AnyElement) -> bool {
    element.dirty_flags().any_rebuild_dirty()
        || element
            .children()
            .iter()
            .any(|child| keeps_a_rebuild_mark(child.as_ref()))
}

/// Mount `describe(false)` in a scope under a repaint boundary, then write the
/// flag the scope reads, so that reconciling `describe(true)` against the tree
/// makes a parent build a child. The pass that builds it leaves the tree clean.
fn a_rebuild_that_builds_a_child_leaves_the_tree_clean(
    describe: fn(bool) -> Box<dyn AnyView>,
    then: Then,
) {
    let flag = Observable::new(false);
    let source = flag.clone();
    let factory: ViewFactory = Box::new(move || {
        let source = source.clone();
        Box::new(
            Reactive::scope(move |ctx| DynView::new(describe(ctx.read(&source))))
                .repaint_boundary(),
        )
    });
    let (runtime, wake) = test_runtime_and_channel();
    let mut container = ViewContainer::new(factory, runtime, wake);
    container.resize(Size::new(300.0, 100.0));
    container.rebuild();
    container.layout();
    let before = captures(&mut container);
    let structural = container.reconciler().structural_version();

    flag.set(true);
    container.rebuild();
    container.layout();
    let capture = captures(&mut container);
    assert_ne!(capture, before, "the change must be captured");
    assert!(
        container.reconciler().structural_version() > structural,
        "the change is structural"
    );

    for frame in 0..3 {
        assert!(
            !keeps_a_rebuild_mark(container.reconciler().root().unwrap()),
            "frame {frame}: no element may keep a rebuild mark"
        );
        container.layout();
        let now = captures(&mut container);
        if then == Then::Replays {
            assert_eq!(now, capture, "frame {frame}: every boundary must replay");
        }
    }
}

macro_rules! settles {
    ($name:ident, $then:expr, |$on:ident| $describe:expr) => {
        #[test]
        fn $name() {
            fn describe($on: bool) -> Box<dyn AnyView> {
                $describe
            }
            a_rebuild_that_builds_a_child_leaves_the_tree_clean(describe, $then);
        }
    };
}

settles!(a_child_added_to_a_vec_of_views, Then::Replays, |on| {
    let count = if on { 2 } else { 1 };
    boxed(HStack::new(
        (0..count).map(|_| boxed(fresh())).collect::<Vec<_>>(),
    ))
});
settles!(
    a_child_of_another_type_in_a_vec_of_views,
    Then::Replays,
    |on| {
        boxed(HStack::new(vec![if on {
            boxed(fresh())
        } else {
            boxed(leaf())
        }]))
    }
);
settles!(
    a_child_with_a_new_key_in_a_vec_of_views,
    Then::Replays,
    |on| {
        boxed(HStack::new(vec![boxed(fresh().key(if on {
            2
        } else {
            1
        }))]))
    }
);
settles!(
    a_child_of_another_type_beside_a_keyed_child,
    Then::Replays,
    |on| {
        let keyed = boxed(fresh().key(1));
        boxed(HStack::new(vec![
            if on { boxed(fresh()) } else { boxed(leaf()) },
            keyed,
        ]))
    }
);
settles!(a_child_added_to_a_tuple, Then::Replays, |on| {
    if on {
        boxed(HStack::new((leaf(), fresh())))
    } else {
        boxed(HStack::new((leaf(),)))
    }
});
settles!(a_tuple_shrunk_to_one_child, Then::Replays, |on| {
    if on {
        boxed(HStack::new((fresh(),)))
    } else {
        boxed(HStack::new((leaf(), leaf())))
    }
});
settles!(
    a_child_of_another_type_in_a_one_tuple,
    Then::Replays,
    |on| {
        if on {
            boxed(HStack::new((fresh(),)))
        } else {
            boxed(HStack::new((leaf(),)))
        }
    }
);
settles!(a_child_of_another_type_in_a_tuple, Then::Replays, |on| {
    if on {
        boxed(HStack::new((leaf(), fresh())))
    } else {
        boxed(HStack::new((leaf(), leaf())))
    }
});
settles!(a_branch_switch, Then::Replays, |on| boxed(If::new(
    on,
    fresh(),
    leaf()
)));
settles!(a_branch_of_another_type, Then::Replays, |on| {
    if on {
        boxed(If::new(true, fresh(), Empty))
    } else {
        boxed(If::new(true, leaf(), Empty))
    }
});
settles!(a_tab_switch, Then::Replays, |on| boxed(TabContainer::new(
    usize::from(on),
    vec![fresh(), fresh()]
)));
settles!(a_tab_of_another_type, Then::Replays, |on| {
    if on {
        boxed(TabContainer::new(0, vec![fresh()]))
    } else {
        boxed(TabContainer::new(0, vec![leaf()]))
    }
});
settles!(a_first_tab, Then::Replays, |on| boxed(TabContainer::new(
    0,
    if on { vec![fresh()] } else { Vec::new() }
)));
settles!(a_boxed_tab_switch, Then::Replays, |on| boxed(
    DynTabContainer::new(usize::from(on), vec![boxed(fresh()), boxed(fresh())])
));
settles!(a_boxed_tab_of_another_type, Then::Replays, |on| boxed(
    DynTabContainer::new(0, vec![if on { boxed(fresh()) } else { boxed(leaf()) }])
));
settles!(a_first_boxed_tab, Then::Replays, |on| boxed(
    DynTabContainer::new(0, if on { vec![boxed(fresh())] } else { Vec::new() })
));
settles!(an_item_with_a_new_key, Then::Replays, |on| {
    let items = if on { vec![0, 1] } else { vec![0] };
    boxed(ForEach::new(items, |item: &i32| *item, |_| fresh()))
});
settles!(an_item_of_another_type_under_its_key, Then::Replays, |on| {
    boxed(DynForEach::new(
        vec![0],
        |item: &i32| *item,
        move |_| {
            if on { boxed(fresh()) } else { boxed(leaf()) }
        },
    ))
});
settles!(a_grid_item_count_change, Then::Replays, |on| {
    let grid = Grid::new()
        .columns([Track::Fr(1.0), Track::Fr(1.0)])
        .item(fresh(), GridArea::at(0, 0));
    boxed(if on {
        grid.item(fresh(), GridArea::at(0, 1))
    } else {
        grid
    })
});
settles!(an_animated_content_key_switch, Then::Animates, |on| boxed(
    crate::composites::AnimatedContent::new(on, fresh, AnimationSpec::default())
));

/// A wrapper keeps its element when only the type of its content changes,
/// and builds the new content itself.
macro_rules! settles_content {
    ($name:ident, |$content:ident| $wrapped:expr) => {
        settles_content!($name, Then::Replays, |$content| $wrapped);
    };
    ($name:ident, $then:expr, |$content:ident| $wrapped:expr) => {
        settles!($name, $then, |on| if on {
            let $content = fresh();
            boxed($wrapped)
        } else {
            let $content = leaf();
            boxed($wrapped)
        });
    };
}

fn command() -> crate::input::CommandBinding {
    crate::input::CommandBinding::new(
        crate::input::Command::new("settle.run"),
        crate::input::Shortcut::logical(Key::Character('k'), Modifiers::primary_shortcut()),
    )
}

fn shader_effect(content: impl View) -> impl View {
    let mut registry = crate::render::ShaderRegistry::new();
    let id = registry.register(
        "settle",
        crate::render::ShaderSource::Wgsl(""),
        crate::render::ShaderSchema::effect(),
    );
    let layout = Arc::clone(&registry.lookup(id).layout);
    content.shader_effect_dynamic(id, move |_| {
        move |_: &crate::composites::UniformContext<'_>| {
            crate::render::ShaderUniforms::new(Arc::clone(&layout))
        }
    })
}

settles_content!(content_behind_a_background, |content| content
    .background(leaf()));
settles_content!(a_background, |content| leaf().background(content));
settles_content!(content_under_an_overlay, |content| content.overlay(leaf()));
settles_content!(an_overlay, |content| leaf().overlay(content));
settles_content!(content_of_a_theme_provider, |content| content
    .theme(test_theme_controller()));
settles_content!(content_of_a_styling_scope, |content| content
    .tint(Color::RED));
settles_content!(content_of_a_font_scope, |content| content.font_size(12.0));
settles_content!(content_of_a_button, |content| Button::new(content));
settles_content!(content_of_a_scroll_view, |content| ScrollView::new(content));
settles_content!(content_of_a_z_index, |content| content.z_index(1));
settles_content!(content_of_responsive_padding, |content| content
    .responsive_padding(crate::layout::EdgeInsets::all(1.0)));
settles_content!(content_of_a_responsive_hidden, |content| content
    .responsive_hidden(false));
settles_content!(content_of_a_responsive_frame, |content| content
    .responsive_frame(crate::responsive::ResponsiveFrameSpec::default()));
settles_content!(content_of_a_frosted_surface, |content| {
    crate::composites::FrostedSurface::new(content)
});
settles_content!(content_of_a_context_menu, |content| {
    crate::composites::ContextMenu::new(content, Vec::new())
});
settles_content!(content_of_a_shader_effect, |content| shader_effect(content));
settles_content!(content_of_a_pulse, Then::Animates, |content| {
    crate::composites::PulseOpacity::new(content)
});
settles_content!(content_of_an_animated_size, Then::Animates, |content| {
    content.animated_size(AnimationSpec::default())
});
settles_content!(content_under_an_unchanged_animated_content_key, |content| {
    crate::composites::AnimatedContent::new(0_u8, move || content.clone(), AnimationSpec::default())
});
settles_content!(content_of_a_repaint_boundary, |content| content
    .repaint_boundary());
settles_content!(content_of_a_clip, |content| content.clipped());
settles_content!(content_of_padding, |content| content.padding(2.0));
settles_content!(content_of_a_safe_area_inset, |content| content
    .safe_area_inset(crate::component::layout::SafeAreaEdge::Top, 2.0));
settles_content!(content_of_an_alignment_guide, |content| content
    .alignment_guide_h(
        crate::layout::HorizontalAlignment::Center,
        crate::layout::GuideValue::Offset(1.0)
    ));
settles_content!(content_of_a_frame, |content| content.frame_size(40.0, 20.0));
settles_content!(content_of_a_fixed_size, |content| {
    LayoutModifiers::fixed_size(content)
});
settles_content!(a_toolbar_slot, |content| {
    crate::component::layout::ToolbarLayout::new(content, Empty, Empty)
});
settles_content!(content_of_a_hover_handler, |content| content
    .on_hover(|_| {}));
settles_content!(content_of_an_interaction_state, |content| {
    crate::component::interactive::InteractionState::new(
        move |_: &crate::component::interactive::InteractionData| content.clone(),
    )
});
settles_content!(content_of_a_keyboard_command, |content| content
    .keyboard_command(command(), || {}));
settles_content!(content_of_a_focus_shortcut, |content| content
    .focus_on_keyboard_command(command()));
settles_content!(content_of_a_tap_handler, |content| content.on_tap(|| {}));
settles_content!(content_of_a_cursor_area, |content| content
    .cursor(crate::input::CursorStyle::Pointer));
settles_content!(content_of_an_auto_focus, |content| content
    .auto_focus(false));
settles_content!(content_of_a_long_press_handler, |content| content
    .on_long_press(Duration::from_millis(500), || {}));
settles_content!(content_of_a_drop_target, |content| content
    .on_drop(|_, _| {}));
settles_content!(content_of_a_press_handler, |content| content
    .on_press_change(|_| {}));
