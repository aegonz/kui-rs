//! ScrollbarStyle environment plumbing tests (was: mod scrollbar_style_plumbing).

use super::support::*;

use std::sync::Arc;

use crate::component::data::TabBarStyle;
use crate::component::primitives::TextFieldStyle;
use crate::composites::{ButtonStyle, MenuColors, ScrollbarStyle, SwitchStyle};
use crate::environment::KuiControlTheme;
use crate::layout::CornerRadii;

/// Minimal `KuiControlTheme` impl whose only customization is the
/// scrollbar style. Every other method returns the framework
/// baseline.
#[derive(Clone, Debug, PartialEq)]
struct ScrollbarTheme {
    style: ScrollbarStyle,
}

impl KuiControlTheme for ScrollbarTheme {
    fn button(&self) -> ButtonStyle {
        ButtonStyle::default()
    }
    fn primary_button(&self) -> ButtonStyle {
        ButtonStyle::primary()
    }
    fn destructive_button(&self) -> ButtonStyle {
        ButtonStyle::destructive()
    }
    fn text_field(&self) -> TextFieldStyle {
        TextFieldStyle::default()
    }
    fn menu_colors(&self) -> MenuColors {
        MenuColors::default()
    }
    fn tab_bar(&self) -> TabBarStyle {
        TabBarStyle::default()
    }
    fn switch(&self) -> SwitchStyle {
        SwitchStyle::default()
    }
    fn scrollbar(&self) -> ScrollbarStyle {
        self.style.clone()
    }
}

fn env_with_theme(style: ScrollbarStyle) -> Environment {
    let mut env = Environment::new();
    let theme: Arc<dyn KuiControlTheme> = Arc::new(ScrollbarTheme { style });
    env.insert(theme);
    env
}

#[test]
fn default_propagates_to_shared() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let view = ScrollView::new(Empty);
    let element = view.build(&mut ctx);

    let shared_style = element.shared.lock().style.clone();
    assert_eq!(shared_style, ScrollbarStyle::default());
    assert_eq!(element.style, ScrollbarStyle::default());
}

#[test]
fn modifier_override_wins_per_field() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let view = ScrollView::new(Empty).scrollbar_style(ScrollbarStyle {
        thumb_color: Color::RED,
        thickness: 16.0,
        thumb_corner_radii: CornerRadii::all(4.0),
        ..ScrollbarStyle::default()
    });
    let element = view.build(&mut ctx);

    assert_eq!(element.style.thumb_color, Color::RED);
    assert!((element.style.thickness - 16.0).abs() < f32::EPSILON);
    assert_eq!(element.style.thumb_corner_radii, CornerRadii::all(4.0));
    // Untouched fields keep the framework default.
    assert_eq!(
        element.style.thumb_color_active,
        ScrollbarStyle::default().thumb_color_active
    );
    assert_eq!(
        element.style.track_color,
        ScrollbarStyle::default().track_color
    );
    assert!(
        (element.style.min_thumb_length - ScrollbarStyle::default().min_thumb_length).abs()
            < f32::EPSILON
    );
}

#[test]
fn theme_style_applies_when_no_modifier() {
    let theme_style = ScrollbarStyle {
        thickness: 12.0,
        thumb_color: Color::rgba(255, 128, 0, 200),
        thumb_corner_radii: CornerRadii::all(6.0),
        ..ScrollbarStyle::default()
    };
    let env = env_with_theme(theme_style.clone());
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let view = ScrollView::new(Empty);
    let element = view.build(&mut ctx);

    assert_eq!(element.style, theme_style);
    assert_eq!(element.shared.lock().style, theme_style);
}

#[test]
fn modifier_beats_theme_per_field_with_theme_filling_untouched() {
    let theme_style = ScrollbarStyle {
        thickness: 12.0,
        thumb_color: Color::rgba(255, 128, 0, 200), // orange
        ..ScrollbarStyle::default()
    };
    let env = env_with_theme(theme_style);
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    // Caller only overrides thumb_color; thickness should still come
    // from the theme.
    let view = ScrollView::new(Empty).scrollbar_style(ScrollbarStyle {
        thumb_color: Color::RED,
        ..ScrollbarStyle::default()
    });
    let element = view.build(&mut ctx);

    assert_eq!(element.style.thumb_color, Color::RED, "modifier wins");
    assert!(
        (element.style.thickness - 12.0).abs() < f32::EPSILON,
        "theme wins for thickness"
    );
}

#[test]
fn rebuild_repropagates_style_after_modifier_change() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let initial = ScrollView::new(Empty);
    let mut element = initial.build(&mut ctx);

    let updated = ScrollView::new(Empty).scrollbar_style(ScrollbarStyle {
        thumb_color: Color::GREEN,
        thickness: 20.0,
        ..ScrollbarStyle::default()
    });
    // Call rebuild directly — the View::rebuild contract returns
    // whether anything observable changed.
    let _ = updated.rebuild(&mut element, &mut ctx);

    assert_eq!(element.style.thumb_color, Color::GREEN);
    assert!((element.style.thickness - 20.0).abs() < f32::EPSILON);

    // Run a layout so sync_shared_state mirrors the new style.
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    Element::layout(
        &mut element,
        crate::layout::BoxConstraints::tight(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    assert_eq!(element.shared.lock().style.thumb_color, Color::GREEN);
}
