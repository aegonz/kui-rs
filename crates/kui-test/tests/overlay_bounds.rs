//! Reproducer + regression coverage for overlay-popup bounds in `kui-test`.
//!
//! Before the fix, opening a popup overlay (e.g. via `Button.with_popup(...)`)
//! mounted the overlay subtree on the next pump but the accessibility-tree
//! query API skipped overlay entries whose `bounds` hadn't been written by
//! `OverlayLayerElement::layout_overlays` yet. `pump_until_idle` now
//! guarantees overlay layout finalization, so items inside popups are
//! queryable by label and carry resolvable bounds.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kui::component::{Empty, HStack, LayoutModifiers, VStack, VisualModifiers};
use kui::composites::Button;
use kui::overlay::Placement;
use kui::state::Observable;
use kui::{Reactive, ReactiveContext};
use kui_test::Harness;

#[test]
fn popup_items_are_queryable_after_pump_until_idle() {
    let open = Observable::new(false);
    let open_for_factory = open.clone();
    let mut h = Harness::legacy(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let open_button = open_for_factory.clone();
            let is_open = ctx.read(&open_for_factory);
            Button::text("Open")
                .accessibility_label("open-menu")
                .on_click(move || open_button.set(!open_button.peek()))
                .with_popup(is_open, || {
                    HStack::new((
                        Button::text("One").accessibility_label("menu-item-one"),
                        Button::text("Two").accessibility_label("menu-item-two"),
                    ))
                })
        }))
    });
    h.pump_until_idle();

    let trigger = h.find_by_label("open-menu");
    h.click_handle(&trigger);
    h.pump_until_idle();

    assert!(open.peek(), "click should flip the open observable");

    let item = h
        .query()
        .with_label("menu-item-one")
        .first()
        .expect("menu item should be queryable once the popup is open");
    assert!(
        item.bounds.is_some(),
        "menu item bounds must be resolved by pump_until_idle",
    );

    let clicked = Arc::new(AtomicBool::new(false));
    let clicked_for_factory = clicked.clone();
    // Re-build the harness with an on_click handler on the popup item so
    // we can confirm the resolved bounds let kui-test's click_handle reach
    // the real on_click.
    let open2 = Observable::new(true);
    let mut h2 = Harness::legacy(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let clicked = clicked_for_factory.clone();
            let is_open = ctx.read(&open2);
            Button::text("Anchor")
                .accessibility_label("anchor")
                .with_popup(is_open, move || {
                    let clicked = clicked.clone();
                    HStack::new((Button::text("One")
                        .accessibility_label("popup-item")
                        .on_click(move || clicked.store(true, Ordering::Relaxed)),))
                })
        }))
    });
    h2.pump_until_idle();
    let item = h2
        .query()
        .with_label("popup-item")
        .first()
        .expect("popup item must be queryable by label");
    h2.click_handle(&item);
    assert!(
        clicked.load(Ordering::Relaxed),
        "click_handle on a popup item must dispatch through to on_click",
    );
}

/// End-to-end regression for FIX A: a popup anchored to a trigger that sits
/// at a NON-zero window offset must place its content tracking that absolute
/// position — not collapse to the window origin (0,0).
///
/// Pre-fix, single-pass `layout` captured only the trigger's LOCAL rect
/// (origin ZERO) into `anchor_bounds`, so every popup anchored at (0,0). The
/// fix tags the request with `anchor_element` and resolves the absolute rect
/// in `refresh_declarative_anchor_overlays` before `layout_overlays` runs.
#[test]
fn popup_tracks_trigger_absolute_position_at_nonzero_offset() {
    let open = Observable::new(false);
    let open_for_factory = open.clone();
    // Push the trigger DOWN by a fixed-height spacer so its absolute window
    // origin is unambiguously non-zero on the Y axis. `Placement::BottomStart`
    // then places the popup content directly below the trigger's left edge.
    const SPACER_H: f32 = 120.0;
    let mut h = Harness::builder()
        .legacy_pump()
        .size(600.0, 500.0)
        .build(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let open_button = open_for_factory.clone();
                let is_open = ctx.read(&open_for_factory);
                VStack::new((
                    Empty.frame_height(SPACER_H),
                    Button::text("Open")
                        .accessibility_label("trigger")
                        .on_click(move || open_button.set(!open_button.peek()))
                        .with_popup(is_open, || {
                            HStack::new((Button::text("Item").accessibility_label("popup-item"),))
                        })
                        .placement(Placement::BottomStart),
                ))
            }))
        });
    h.pump_until_idle();

    // The trigger must be below the spacer (non-zero Y).
    let trigger = h.find_by_label("trigger");
    let trigger_bounds = trigger
        .bounds
        .expect("trigger button must carry resolved bounds");
    assert!(
        trigger_bounds.origin.y >= SPACER_H,
        "trigger should sit below the {SPACER_H}px spacer, got y={}",
        trigger_bounds.origin.y,
    );

    // Open the popup.
    h.click_handle(&trigger);
    h.pump_until_idle();
    assert!(open.peek(), "click should flip the open observable");

    // The popup item's resolved window bounds must track the trigger's
    // ABSOLUTE position, not the window origin. Pre-fix this anchored at
    // (0,0); post-fix it sits just below the trigger.
    let item = h
        .query()
        .with_label("popup-item")
        .first()
        .expect("popup item should be queryable once the popup is open");
    let item_bounds = item.bounds.expect("popup item must carry resolved bounds");

    assert!(
        item_bounds.origin.y > SPACER_H,
        "popup content y ({}) must track the trigger below the {SPACER_H}px \
         spacer, not collapse to the window origin",
        item_bounds.origin.y,
    );
    // BottomStart: content top is just below the trigger bottom (within the
    // popup gap), and the content left aligns with the trigger left.
    assert!(
        item_bounds.origin.y >= trigger_bounds.bottom() - 0.5,
        "popup content top ({}) should be at/below the trigger bottom ({})",
        item_bounds.origin.y,
        trigger_bounds.bottom(),
    );
    assert!(
        (item_bounds.origin.x - trigger_bounds.origin.x).abs() < 1.0,
        "BottomStart popup left ({}) should align with the trigger left ({})",
        item_bounds.origin.x,
        trigger_bounds.origin.x,
    );
}
