use super::*;
use crate::animation::Transaction;
use crate::component::{EventTimestamp, FocusReason};
use crate::environment::{Environment, KuiControlTheme};
use crate::input::{Modifiers, PhysicalKey};
use crate::layout::LayoutOwner;
use crate::style::Color;
use std::sync::atomic::{AtomicU32, Ordering};

struct TestControlTheme;

impl KuiControlTheme for TestControlTheme {
    fn button(&self) -> crate::composites::ButtonStyle {
        crate::composites::ButtonStyle::default()
    }

    fn primary_button(&self) -> crate::composites::ButtonStyle {
        crate::composites::ButtonStyle::primary()
    }

    fn destructive_button(&self) -> crate::composites::ButtonStyle {
        crate::composites::ButtonStyle::destructive()
    }

    fn text_field(&self) -> crate::component::primitives::TextFieldStyle {
        crate::component::primitives::TextFieldStyle::default()
    }

    fn menu_colors(&self) -> MenuColors {
        MenuColors {
            background: Color::RED,
            ..MenuColors::default()
        }
    }

    fn tab_bar(&self) -> crate::component::data::TabBarStyle {
        crate::component::data::TabBarStyle::default()
    }

    fn switch(&self) -> crate::composites::SwitchStyle {
        crate::composites::SwitchStyle::default()
    }
}

fn themed_environment() -> Environment {
    let mut env = Environment::new();
    env.insert(Arc::new(TestControlTheme) as Arc<dyn KuiControlTheme>);
    env
}

fn make_test_items() -> Vec<MenuItem> {
    vec![
        MenuItem::new("copy", "Copy"),
        MenuItem::new("paste", "Paste"),
        MenuItem::separator(),
        MenuItem::new("delete", "Delete").danger(),
    ]
}

fn expected_default_height(items: &[MenuItem]) -> f32 {
    MenuStyle::default().total_height(items)
}

#[test]
fn test_menu_view_build() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = MenuView::new(make_test_items());
    let element = view.build(&mut ctx);

    assert_eq!(element.rows.len(), 4);
    assert!(element.hovered_index.is_none());
    assert!(element.pressed_index.is_none());
    assert!(!element.focused);
    assert!(element.focused_index.is_none());
    assert!(element.id.raw() > 0);
}

#[test]
fn menu_uses_control_theme_colors() {
    let env = themed_environment();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let element = MenuView::new(make_test_items()).build(&mut ctx);

    assert_eq!(element.colors.background, Color::RED);
}

#[test]
fn explicit_menu_style_overrides_control_theme_colors() {
    let env = themed_environment();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut style = MenuStyle::default();
    style.colors.background = Color::BLUE;

    let element = MenuView::new(make_test_items())
        .style(style)
        .build(&mut ctx);

    assert_eq!(element.colors.background, Color::BLUE);
}

#[test]
fn test_menu_view_layout() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let items = make_test_items();
    let view = MenuView::new(items.clone());
    let mut element = view.build(&mut ctx);

    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);
    // Default sizing is Auto + min_width(200), so the menu is at least 200 wide.
    assert!(size.width >= 200.0);
    assert_eq!(size.height, expected_default_height(&items));
}

#[test]
fn fixed_width_pins_menu_regardless_of_content() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let items = make_test_items();
    let style = MenuStyle::new()
        .width(MenuWidth::Fixed(140.0))
        .no_min_width();
    let view = MenuView::new(items).style(style);
    let mut element = view.build(&mut ctx);

    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);
    assert!(
        (size.width - 140.0).abs() < 0.5,
        "Fixed pins width even when content is wider, got {}",
        size.width
    );
}

#[test]
fn auto_with_no_min_hugs_content() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let items = vec![MenuItem::new("a", "A")];
    let style = MenuStyle::new().no_min_width();
    let view = MenuView::new(items).style(style);
    let mut element = view.build(&mut ctx);

    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);
    // Without the 200pt floor, a single short label produces a much
    // narrower menu — well under the historical default.
    assert!(
        size.width < 100.0,
        "Auto + no_min_width should hug a one-letter row, got {}",
        size.width
    );
}

#[test]
fn max_width_caps_auto_with_long_content() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // A long label that would normally push content_width well past 300.
    let items = vec![MenuItem::new(
        "long",
        "A very very very very very very long menu label",
    )];
    let style = MenuStyle::new().max_width(180.0);
    let view = MenuView::new(items).style(style);
    let mut element = view.build(&mut ctx);

    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);
    assert!(
        size.width <= 180.0 + 0.5,
        "Auto + max_width(180) should not exceed 180, got {}",
        size.width
    );
}

#[test]
fn min_and_max_width_compose_with_fixed() {
    // Even Fixed gets clamped by max_width — the constraint range is
    // applied uniformly regardless of the base mode.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let items = make_test_items();
    let style = MenuStyle::new()
        .width(MenuWidth::Fixed(500.0))
        .max_width(220.0);
    let view = MenuView::new(items).style(style);
    let mut element = view.build(&mut ctx);

    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);
    assert!(
        (size.width - 220.0).abs() < 0.5,
        "Fixed(500) clamped by max_width(220) should yield 220, got {}",
        size.width
    );
}

#[test]
fn flatten_renders_section_header_and_inline_children() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let items = vec![
        MenuItem::section(
            "Edit",
            vec![
                MenuItem::new("copy", "Copy"),
                MenuItem::new("paste", "Paste"),
            ],
        ),
        MenuItem::new("delete", "Delete").danger(),
    ];
    let element = MenuView::new(items).build(&mut ctx);

    // Header + 2 actions + 1 action = 4 rows.
    assert_eq!(element.rows.len(), 4);
    assert!(matches!(element.rows[0], DisplayRow::SectionHeader { .. }));
    assert!(matches!(element.rows[1], DisplayRow::Action { .. }));
    assert!(matches!(element.rows[2], DisplayRow::Action { .. }));
    assert!(matches!(element.rows[3], DisplayRow::Action { .. }));
}

#[test]
fn rebuild_preserves_hover_when_rows_unchanged() {
    // The overlay layer rebuilds popup content every frame via the
    // request factory. Hover state must survive a rebuild that did
    // not change the row set, otherwise hover highlight would
    // flicker out as soon as the next frame ticks.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let items = make_test_items();
    let view = MenuView::new(items.clone());
    let mut element = view.build(&mut ctx);
    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);

    let sizing = element.sizing.clone();
    let bounds = Rect::from_xywh(100.0, 100.0, size.width, size.height);
    let row_y = 100.0 + sizing.padding + sizing.item_height / 2.0;

    element.on_event(
        &InputEvent::MouseMoved {
            x: 150.0,
            y: row_y,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(element.hovered_index, Some(0));

    // No-op rebuild — same items, same style. Hover must survive.
    let view2 = MenuView::new(items);
    let _ = view2.rebuild(&mut element, &mut ctx);
    assert_eq!(
        element.hovered_index,
        Some(0),
        "no-op rebuild reset hovered_index — overlay-layer-driven re-emits would cancel hover every frame"
    );
}

#[test]
fn rebuild_clears_hover_when_rows_change() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = MenuView::new(make_test_items());
    let mut element = view.build(&mut ctx);
    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);
    let sizing = element.sizing.clone();
    let bounds = Rect::from_xywh(100.0, 100.0, size.width, size.height);
    let row_y = 100.0 + sizing.padding + sizing.item_height / 2.0;

    element.on_event(
        &InputEvent::MouseMoved {
            x: 150.0,
            y: row_y,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(element.hovered_index, Some(0));

    // Different items — must reset to avoid pointing at a stale row.
    let view2 = MenuView::new(vec![MenuItem::new("only", "Only")]);
    let _ = view2.rebuild(&mut element, &mut ctx);
    assert_eq!(element.hovered_index, None);
}

#[test]
fn every_change_is_content_and_only_a_row_change_resets_hover() {
    fn outcome(
        element: &mut MenuViewElement,
        ctx: &mut BuildContext,
        row: MenuItem,
    ) -> RebuildOutcome {
        MenuView::new(vec![row]).rebuild_outcome(element, ctx)
    }
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let row = || MenuItem::new("copy", "Copy");
    let with_icon = || row().icon(crate::composites::MenuIcon::new(|| crate::component::Empty));
    let with_hint = |key| {
        row().shortcut(Shortcut::logical(
            Key::Character(key),
            Modifiers::primary_shortcut(),
        ))
    };
    let mut element = MenuView::new(vec![row()]).build(&mut ctx);
    element.hovered_index = Some(0);

    assert_eq!(
        outcome(&mut element, &mut ctx, row()),
        RebuildOutcome::NoChange
    );
    assert_eq!(
        outcome(&mut element, &mut ctx, with_icon()),
        RebuildOutcome::ContentChanged,
        "the icon column appears"
    );
    assert_eq!(
        outcome(&mut element, &mut ctx, with_icon()),
        RebuildOutcome::NoChange
    );
    assert_eq!(
        outcome(&mut element, &mut ctx, row()),
        RebuildOutcome::ContentChanged,
        "the icon column disappears"
    );
    assert_eq!(
        outcome(&mut element, &mut ctx, with_hint('c')),
        RebuildOutcome::ContentChanged,
        "a hint appears"
    );
    assert_eq!(
        outcome(&mut element, &mut ctx, with_hint('x')),
        RebuildOutcome::ContentChanged,
        "a hint changes"
    );
    assert_eq!(
        outcome(&mut element, &mut ctx, with_hint('x')),
        RebuildOutcome::NoChange
    );
    assert_eq!(
        element.hovered_index,
        Some(0),
        "an icon or a hint is not a change of the row set"
    );

    assert_eq!(
        outcome(&mut element, &mut ctx, MenuItem::new("copy", "Duplicate")),
        RebuildOutcome::ContentChanged,
        "a row that changed is content, whatever its hint was"
    );
    assert_eq!(element.hovered_index, None);
}

#[test]
fn submenu_rows_are_interactive_but_have_no_inline_children() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let items = vec![MenuItem::submenu(
        "move",
        "Move To",
        vec![MenuItem::new("a", "A"), MenuItem::new("b", "B")],
    )];
    let element = MenuView::new(items).build(&mut ctx);

    // Submenu row stays as one entry; nested items live in a child popup.
    assert_eq!(element.rows.len(), 1);
    assert!(matches!(element.rows[0], DisplayRow::Submenu { .. }));
}

#[test]
fn keyboard_nav_skips_section_headers() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let items = vec![
        MenuItem::section(
            "Edit",
            vec![
                MenuItem::new("copy", "Copy"),
                MenuItem::new("paste", "Paste"),
            ],
        ),
        MenuItem::new("delete", "Delete"),
    ];
    let mut element = MenuView::new(items).build(&mut ctx);
    element.layout(BoxConstraints::unbounded(), &mut layout_ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, element.total_height);

    element.on_event(
        &InputEvent::FocusGained {
            reason: FocusReason::Keyboard,
            visible: true,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    // First interactive row is "Copy" (index 1, after section header).
    assert_eq!(element.focused_index, Some(1));

    element.on_event(
        &InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: Key::Named(NamedKey::ArrowDown),
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::default(),
                repeat: false,
                text: None,
            },
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(element.focused_index, Some(2)); // Paste
}

#[test]
fn test_menu_view_hover() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = MenuView::new(make_test_items());
    let mut element = view.build(&mut ctx);
    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);

    let sizing = element.sizing.clone();
    let bounds = Rect::from_xywh(100.0, 100.0, size.width, size.height);

    // Hover over first action row (within padding..padding+item_height).
    let first_row_y = 100.0 + sizing.padding + sizing.item_height / 2.0;
    let result = element.on_event(
        &InputEvent::MouseMoved {
            x: 150.0,
            y: first_row_y,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(result.needs_redraw());
    assert_eq!(element.hovered_index, Some(0));

    // Hover over separator row (rows[2]) — should not highlight.
    let sep_y_local = sizing.padding + sizing.item_height * 2.0 + sizing.separator_height / 2.0;
    let sep_y = 100.0 + sep_y_local;
    let result = element.on_event(
        &InputEvent::MouseMoved {
            x: 150.0,
            y: sep_y,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(result.needs_redraw());
    assert!(element.hovered_index.is_none());
}

#[test]
fn test_menu_view_click() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let selected = Arc::new(parking_lot::Mutex::new(String::new()));
    let selected_clone = selected.clone();

    let view = MenuView::new(make_test_items()).on_select(move |id| {
        *selected_clone.lock() = id.to_string();
    });
    let mut element = view.build(&mut ctx);
    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);

    let sizing = element.sizing.clone();
    let bounds = Rect::from_xywh(100.0, 100.0, size.width, size.height);
    let first_row_y = 100.0 + sizing.padding + sizing.item_height / 2.0;

    let result = element.on_event(
        &InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: false,
            x: 150.0,
            y: first_row_y,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(result.is_handled());
    assert_eq!(*selected.lock(), "copy");
}

#[test]
fn test_menu_view_press_feedback() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = MenuView::new(make_test_items());
    let mut element = view.build(&mut ctx);
    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);

    let sizing = element.sizing.clone();
    let bounds = Rect::from_xywh(100.0, 100.0, size.width, size.height);
    let first_row_y = 100.0 + sizing.padding + sizing.item_height / 2.0;

    let pressed = element.on_event(
        &InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: true,
            x: 150.0,
            y: first_row_y,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(pressed.needs_redraw());
    assert_eq!(element.pressed_index, Some(0));

    let released = element.on_event(
        &InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: false,
            x: 150.0,
            y: first_row_y,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(released.is_handled());
    assert!(element.pressed_index.is_none());
}

#[test]
fn test_menu_view_click_separator_ignored() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let click_count = Arc::new(AtomicU32::new(0));
    let click_clone = click_count.clone();

    let view = MenuView::new(make_test_items()).on_select(move |_| {
        click_clone.fetch_add(1, Ordering::SeqCst);
    });
    let mut element = view.build(&mut ctx);
    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);

    let sizing = element.sizing.clone();
    let bounds = Rect::from_xywh(100.0, 100.0, size.width, size.height);

    // Separator is rows[2]; click in the middle of it.
    let sep_y = 100.0 + sizing.padding + sizing.item_height * 2.0 + sizing.separator_height / 2.0;
    let result = element.on_event(
        &InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: false,
            x: 150.0,
            y: sep_y,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(result.is_ignored());
    assert_eq!(click_count.load(Ordering::SeqCst), 0);
}

#[test]
fn test_menu_view_click_disabled_ignored() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let click_count = Arc::new(AtomicU32::new(0));
    let click_clone = click_count.clone();

    let items = vec![MenuItem::new("disabled", "Disabled Item").enabled(false)];
    let view = MenuView::new(items).on_select(move |_| {
        click_clone.fetch_add(1, Ordering::SeqCst);
    });
    let mut element = view.build(&mut ctx);
    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);

    let sizing = element.sizing.clone();
    let bounds = Rect::from_xywh(100.0, 100.0, size.width, size.height);
    let row_y = 100.0 + sizing.padding + sizing.item_height / 2.0;

    let result = element.on_event(
        &InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: false,
            x: 150.0,
            y: row_y,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(result.is_ignored());
    assert_eq!(click_count.load(Ordering::SeqCst), 0);
}

#[test]
fn test_menu_view_rebuild() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view1 = MenuView::new(vec![MenuItem::new("a", "Alpha")]);
    let mut element = view1.build(&mut ctx);

    let view2 = MenuView::new(vec![
        MenuItem::new("a", "Alpha"),
        MenuItem::new("b", "Beta"),
    ]);
    let changed = view2.rebuild(&mut element, &mut ctx);

    assert!(changed);
    assert_eq!(element.rows.len(), 2);
}

#[test]
fn test_menu_view_rebuild_no_change() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let items = vec![MenuItem::new("a", "Alpha")];
    let view = MenuView::new(items.clone());
    let mut element = view.build(&mut ctx);

    let view2 = MenuView::new(items);
    let changed = view2.rebuild(&mut element, &mut ctx);
    assert!(!changed);
}

#[test]
fn test_menu_view_mouse_leave_clears_hover() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = MenuView::new(make_test_items());
    let mut element = view.build(&mut ctx);
    let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);

    let sizing = element.sizing.clone();
    let bounds = Rect::from_xywh(100.0, 100.0, size.width, size.height);
    let row_y = 100.0 + sizing.padding + sizing.item_height / 2.0;

    element.on_event(
        &InputEvent::MouseMoved {
            x: 150.0,
            y: row_y,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(element.hovered_index, Some(0));

    let result = element.on_event(
        &InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert!(result.needs_redraw());
    assert!(element.hovered_index.is_none());
}

#[test]
fn test_menu_view_has_element_id() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = MenuView::new(vec![]);
    let element = view.build(&mut ctx);
    let _ = element.element_id();
}

#[test]
fn test_menu_view_keyboard_roving_focus_and_activation() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let selected = Arc::new(parking_lot::Mutex::new(String::new()));
    let selected_clone = selected.clone();

    let view = MenuView::new(make_test_items()).on_select(move |id| {
        *selected_clone.lock() = id.to_string();
    });
    let mut element = view.build(&mut ctx);
    element.layout(BoxConstraints::unbounded(), &mut layout_ctx);
    let bounds = Rect::from_xywh(100.0, 100.0, 200.0, element.total_height);

    element.on_event(
        &InputEvent::FocusGained {
            reason: FocusReason::Keyboard,
            visible: true,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(element.focused_index, Some(0));

    element.on_event(
        &InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: Key::Named(NamedKey::ArrowDown),
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::default(),
                repeat: false,
                text: None,
            },
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(element.focused_index, Some(1));

    let result = element.on_event(
        &InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: Key::Named(NamedKey::Enter),
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::default(),
                repeat: false,
                text: None,
            },
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );

    assert_eq!(result, EventOutcome::handled());
    assert_eq!(*selected.lock(), "paste");
}
