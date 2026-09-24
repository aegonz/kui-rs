use super::*;
use crate::component::layout::{FixedSize, FrameSize};
use crate::component::primitives::{Empty, RectView};
use crate::component::traits::Element;
use crate::environment::Environment;
use crate::input::CursorStyle;
use crate::layout::{EdgeInsets, GuideValue, Point, Rect};

#[test]
fn test_on_tap() {
    let view = Empty.on_tap(|| {});
    // Just ensure it compiles and creates a Clickable
    let _ = view;
}

#[test]
fn test_on_double_tap() {
    let view = Empty.on_double_tap(|| {});
    let _ = view;
}

#[test]
fn test_on_hover() {
    let view = Empty.on_hover(|_| {});
    let _ = view;
}

#[test]
fn test_on_press_change() {
    let view = Empty.on_press_change(|_| {});
    let _ = view;
}

#[test]
fn test_frame_size() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.frame_size(100.0, 50.0);
    let element = view.build(&mut ctx);

    assert_eq!(element.width, FrameSize::Fixed(100.0));
    assert_eq!(element.height, FrameSize::Fixed(50.0));
}

#[test]
fn test_frame_width() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.frame_width(100.0);
    let element = view.build(&mut ctx);

    assert_eq!(element.width, FrameSize::Fixed(100.0));
    assert_eq!(element.height, FrameSize::Unconstrained);
}

#[test]
fn test_frame_height() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.frame_height(50.0);
    let element = view.build(&mut ctx);

    assert_eq!(element.width, FrameSize::Unconstrained);
    assert_eq!(element.height, FrameSize::Fixed(50.0));
}

#[test]
fn test_fill_width_and_fill_height_compose() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.fill_width().fill_height();
    let element = view.build(&mut ctx);

    // The outer frame fills height; the inner frame fills width and is
    // wrapped in the outer. We assert the outer carries the height intent.
    assert_eq!(element.height, FrameSize::Fill);
}

#[test]
fn test_padding() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.padding(16.0);
    let element = view.build(&mut ctx);

    assert_eq!(element.insets, EdgeInsets::all(16.0));
}

#[test]
fn test_padding_insets() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let insets = EdgeInsets::new(1.0, 2.0, 3.0, 4.0);
    let view = Empty.padding_insets(insets);
    let element = view.build(&mut ctx);

    assert_eq!(element.insets, insets);
}

#[test]
fn test_padding_symmetric() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.padding_symmetric(16.0, 8.0);
    let element = view.build(&mut ctx);

    assert_eq!(element.insets.left, 16.0);
    assert_eq!(element.insets.right, 16.0);
    assert_eq!(element.insets.top, 8.0);
    assert_eq!(element.insets.bottom, 8.0);
}

#[test]
fn test_padding_horizontal() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.padding_horizontal(16.0);
    let element = view.build(&mut ctx);

    assert_eq!(element.insets.left, 16.0);
    assert_eq!(element.insets.right, 16.0);
    assert_eq!(element.insets.top, 0.0);
    assert_eq!(element.insets.bottom, 0.0);
}

#[test]
fn test_padding_vertical() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.padding_vertical(8.0);
    let element = view.build(&mut ctx);

    assert_eq!(element.insets.left, 0.0);
    assert_eq!(element.insets.right, 0.0);
    assert_eq!(element.insets.top, 8.0);
    assert_eq!(element.insets.bottom, 8.0);
}

#[test]
fn test_chained_modifiers() {
    // Ensure modifiers can be chained
    let view = RectView::new()
        .size(100.0, 50.0)
        .padding(8.0)
        .on_tap(|| {})
        .on_hover(|_| {});

    let _ = view;
}

#[test]
fn test_cursor_modifier() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = RectView::new()
        .size(100.0, 50.0)
        .cursor(CursorStyle::Pointer);
    let element = view.build(&mut ctx);

    assert_eq!(element.cursor_style(), Some(CursorStyle::Pointer));
}

#[test]
fn test_cursor_at_modifier() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = RectView::new()
        .size(100.0, 50.0)
        .cursor_at(|local, bounds| {
            if local.x < bounds.size.width / 2.0 {
                Some(CursorStyle::ResizeEastWest)
            } else {
                None
            }
        });
    let element = view.build(&mut ctx);
    let bounds = Rect::from_xywh(10.0, 20.0, 100.0, 50.0);

    assert_eq!(element.cursor_style(), None);
    assert_eq!(
        element.cursor_style_at(Point::new(20.0, 10.0), bounds),
        Some(CursorStyle::ResizeEastWest),
    );
    assert_eq!(
        element.cursor_style_at(Point::new(80.0, 10.0), bounds),
        None
    );
}

#[test]
fn test_tooltip() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.tooltip("Help text");
    let element = view.build(&mut ctx);

    assert_eq!(element.text(), Some("Help text"));
}

#[test]
fn test_with_popup_hidden() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.with_popup(false, || Empty);
    let element = view.build(&mut ctx);

    assert!(!element.is_shown());
}

#[test]
fn test_with_popup_shown() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.with_popup(true, || Empty);
    let element = view.build(&mut ctx);

    assert!(element.is_shown());
}

#[test]
fn test_with_modal() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.with_modal(true, || Empty);
    let element = view.build(&mut ctx);

    assert!(element.is_shown());
}

#[test]
fn test_chained_with_tooltip() {
    // Ensure tooltip can be chained with other modifiers
    let view = RectView::new()
        .size(100.0, 50.0)
        .tooltip("A rectangle")
        .padding(8.0);

    let _ = view;
}

#[test]
fn test_background() {
    use crate::component::primitives::TextView;
    use crate::style::Color;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = TextView::new("Hello").background(RectView::new().fill(Color::BLUE));
    let _element = view.build(&mut ctx);
}

#[test]
fn test_overlay() {
    use crate::component::primitives::TextView;
    use crate::style::Color;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = RectView::new()
        .fill(Color::BLUE)
        .size(100.0, 100.0)
        .overlay(TextView::new("Label"));
    let _element = view.build(&mut ctx);
}

#[test]
fn test_chained_background_overlay() {
    use crate::component::primitives::TextView;
    use crate::style::Color;

    // Ensure background and overlay can be chained
    let view = TextView::new("Content")
        .background(RectView::new().fill(Color::BLUE))
        .overlay(RectView::new().fill(Color::RED).size(10.0, 10.0))
        .padding(8.0);

    let _ = view;
}

#[test]
fn test_min_width() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.min_width(100.0);
    let element = view.build(&mut ctx);

    assert_eq!(element.min_width, Some(100.0));
}

#[test]
fn test_min_height() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.min_height(50.0);
    let element = view.build(&mut ctx);

    assert_eq!(element.min_height, Some(50.0));
}

#[test]
fn test_max_width() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.max_width(200.0);
    let element = view.build(&mut ctx);

    assert_eq!(element.max_width, Some(200.0));
}

#[test]
fn test_max_height() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.max_height(100.0);
    let element = view.build(&mut ctx);

    assert_eq!(element.max_height, Some(100.0));
}

#[test]
fn test_chained_min_max() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    // Chain multiple constraints
    let view = RectView::new()
        .min_width(50.0)
        .min_height(30.0)
        .max_width(200.0)
        .max_height(150.0);

    let element = view.build(&mut ctx);

    // The outermost Frame (max_height) should have its constraint
    assert_eq!(element.max_height, Some(150.0));
}

#[test]
fn test_fixed_size() {
    // FixedSize imported at top
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    // Use FixedSize::new() directly since RectView has its own fixed_size method
    let view = FixedSize::new(RectView::new().size(50.0, 30.0));
    let element = view.build(&mut ctx);

    assert!(element.horizontal);
    assert!(element.vertical);
}

#[test]
fn test_fixed_size_horizontal() {
    // FixedSize imported at top
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = FixedSize::horizontal(RectView::new());
    let element = view.build(&mut ctx);

    assert!(element.horizontal);
    assert!(!element.vertical);
}

#[test]
fn test_fixed_size_vertical() {
    // FixedSize imported at top
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = FixedSize::vertical(RectView::new());
    let element = view.build(&mut ctx);

    assert!(!element.horizontal);
    assert!(element.vertical);
}

#[test]
fn test_view_ext_fixed_size_methods() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    // Test ViewExt methods with Empty (which doesn't have its own fixed_size method)
    let view = Empty.fixed_size();
    let element = view.build(&mut ctx);
    assert!(element.horizontal);
    assert!(element.vertical);

    let view = Empty.fixed_size_horizontal();
    let element = view.build(&mut ctx);
    assert!(element.horizontal);
    assert!(!element.vertical);

    let view = Empty.fixed_size_vertical();
    let element = view.build(&mut ctx);
    assert!(!element.horizontal);
    assert!(element.vertical);
}

#[test]
fn test_alignment_guide_h() {
    use crate::layout::{GuideValue, HorizontalAlignment};

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.alignment_guide_h(HorizontalAlignment::Leading, GuideValue::Fraction(0.25));
    let element = view.build(&mut ctx);

    let override_ = element.guide_override();
    assert!(override_.horizontal.is_some());
    assert!(override_.vertical.is_none());

    let (align, value) = override_.horizontal.unwrap();
    assert_eq!(align, HorizontalAlignment::Leading);
    assert_eq!(value, GuideValue::Fraction(0.25));
}

#[test]
fn test_alignment_guide_v() {
    use crate::layout::{GuideValue, VerticalAlignment};

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.alignment_guide_v(VerticalAlignment::Top, GuideValue::Offset(10.0));
    let element = view.build(&mut ctx);

    let override_ = element.guide_override();
    assert!(override_.horizontal.is_none());
    assert!(override_.vertical.is_some());

    let (align, value) = override_.vertical.unwrap();
    assert_eq!(align, VerticalAlignment::Top);
    assert_eq!(value, GuideValue::Offset(10.0));
}

#[test]
fn test_alignment_guide_chained() {
    use crate::layout::{GuideValue, HorizontalAlignment};

    // Test that alignment guide can be chained with other modifiers
    let view = Empty
        .alignment_guide_h(HorizontalAlignment::Center, GuideValue::Fraction(0.5))
        .padding(8.0)
        .frame_size(100.0, 50.0);

    let _ = view;
}

#[test]
fn test_alignment_guide_f32_conversion() {
    use crate::layout::HorizontalAlignment;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    // Test that f32 converts to GuideValue::Absolute via Into
    let view = Empty.alignment_guide_h(HorizontalAlignment::Leading, 25.0);
    let element = view.build(&mut ctx);

    let override_ = element.guide_override();
    let (_, value) = override_.horizontal.unwrap();
    assert_eq!(value, GuideValue::Absolute(25.0));
}

#[test]
fn test_memo_extension() {
    use crate::style::Color;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    // RectView implements PartialEq + Clone, so it can use .memo()
    let view = RectView::new().fill(Color::BLUE).size(100.0, 50.0).memo();
    let mut element = view.build(&mut ctx);

    // Rebuild with same view - should skip
    let same_view = RectView::new().fill(Color::BLUE).size(100.0, 50.0).memo();
    let changed = same_view.rebuild(&mut element, &mut ctx);
    assert!(!changed, "Memo should skip rebuild when view is unchanged");

    // Rebuild with different view - should rebuild
    let different_view = RectView::new().fill(Color::RED).size(100.0, 50.0).memo();
    let changed = different_view.rebuild(&mut element, &mut ctx);
    assert!(changed, "Memo should rebuild when view is changed");
}

#[test]
fn test_memo_chained_with_modifiers() {
    use crate::style::Color;

    // Ensure memo can be chained with other modifiers
    let view = RectView::new()
        .fill(Color::BLUE)
        .size(100.0, 50.0)
        .memo()
        .padding(8.0)
        .on_tap(|| {});

    let _ = view;
}

#[test]
fn test_shrinkable() {
    use crate::component::traits::Element;

    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Empty.shrinkable(50.0);
    let element = view.build(&mut ctx);

    let flex = Element::flexibility(&element);
    assert!(flex.is_shrinkable());
    assert!((flex.min_size() - 50.0).abs() < 0.001);
}

#[test]
fn test_shrinkable_chained() {
    // Ensure shrinkable can be chained with other modifiers
    let view = RectView::new()
        .size(100.0, 50.0)
        .shrinkable(30.0)
        .padding(8.0);

    let _ = view;
}
