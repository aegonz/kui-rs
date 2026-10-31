//! Integration tests for the [`Disclosure`](kui::composites::Disclosure)
//! composite driven through the full `kui-test` [`Harness`].
//!
//! Unit tests in `crates/kui/src/composites/disclosure/tests.rs` cover the
//! element in isolation (toggle, caret, a11y node). These tests verify the
//! *end-to-end* wiring: the composite mounted in a real view host, driven by
//! synthetic pointer/keyboard input, observed through the accessibility tree.
//!
//! What they assert:
//!
//! 1. **Body present only when expanded.** Collapsed, the body's focusable
//!    child is absent from the query / a11y tree; after expanding it appears.
//! 2. **Click toggles.** A single click on the header expands a collapsed
//!    disclosure (the header toggles on *every* click — see the note in the
//!    focus test).
//! 3. **Focus traversal.** When expanded, `Tab` can reach a focusable child
//!    inside the body.
//! 4. **Controlled drivability.** An external `binding.set(true)` (not a
//!    click) expands on the next pump.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use kui::component::primitives::TextView;
use kui::composites::{Button, Disclosure, DisclosureStyle};
use kui::input::CursorStyle;
use kui::state::Binding;
use kui::style::{Color, LineJoin, Stroke};
use kui::{DynView, Reactive, ReactiveContext};
use kui_test::Harness;

/// Build a harness whose root is a controlled `Disclosure` with a `TextView`
/// header named "Market Data" and a focusable `Button` body labelled
/// "Symbol Coverage", returning the harness alongside a clone of the body's
/// `Binding<bool>` so a test can drive expansion externally
/// (controlled-drivability check).
fn disclosure_harness() -> (Harness, Binding<bool>) {
    // The factory clones the controlled binding into this cell during build;
    // we take it back out once and hand it to the caller.
    let slot: Arc<Mutex<Option<Binding<bool>>>> = Arc::new(Mutex::new(None));
    let factory_slot = Arc::clone(&slot);
    let mut h = Harness::builder()
        .legacy_pump()
        .size(320.0, 600.0)
        .build(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    // `state(slot, init)` returns a `Binding<bool>` keyed to the
                    // scope's reactive slot — the controlled-state source the
                    // `Disclosure` reads and writes. Same API the modal regression test
                    // in `smoke.rs` uses.
                    let expanded: Binding<bool> = ctx.state(0, || false);
                    // Stash a clone so an external test can `binding.set(true)`.
                    *factory_slot.lock().expect("slot mutex poisoned") = Some(expanded.clone());
                    Box::new(
                        Disclosure::new(
                            expanded,
                            TextView::new("Market Data"),
                            Button::text("Symbol Coverage").accessibility_label("Symbol Coverage"),
                        )
                        .name("Market Data"),
                    )
                })
            }))
        });
    // The factory runs on the first rebuild, not eagerly in `build()`, so pump
    // once before taking the binding back out of the slot.
    h.pump_until_idle();
    let binding = slot
        .lock()
        .expect("slot mutex poisoned")
        .take()
        .expect("factory must have populated the binding slot");
    (h, binding)
}

#[test]
fn collapsed_disclosure_hides_body_child_from_a11y_tree() {
    let (mut h, _) = disclosure_harness();
    h.pump_until_idle();

    // The header is present (the Disclosure's own a11y node carries `.name`).
    assert_eq!(
        h.query().with_label("Market Data").count(),
        1,
        "collapsed disclosure header must be in the a11y tree",
    );
    // The body child is NOT — collapsed, the body is not built at all.
    assert_eq!(
        h.query().with_label("Symbol Coverage").count(),
        0,
        "collapsed disclosure must not expose its body child",
    );
}

#[test]
fn clicking_header_expands_and_reveals_body_child() {
    let (mut h, _) = disclosure_harness();
    h.pump_until_idle();

    assert_eq!(
        h.query().with_label("Symbol Coverage").count(),
        0,
        "precondition: body absent while collapsed",
    );

    // The Disclosure's own a11y node carries the header bounds, so clicking
    // at its centre lands on the header row. A single click toggles
    // false -> true.
    let header = h.query().with_label("Market Data").one();
    // `click_handle` pumps to idle internally, so no extra pump is needed.
    h.click_handle(&header);

    assert_eq!(
        h.query().with_label("Symbol Coverage").count(),
        1,
        "one click on a collapsed header must expand it and mount the body",
    );
}

#[test]
fn expanded_body_child_is_tab_reachable() {
    let (mut h, _) = disclosure_harness();
    h.pump_until_idle();

    let header = h.query().with_label("Market Data").one();
    let header_id = header
        .id
        .expect("disclosure header must carry an ElementId");

    // CRITICAL: the header toggles on EVERY click, so we expand it exactly
    // once. The expanding click also shifts focus to the header (left-press
    // focus follows event delivery for a focusable hit — and the Disclosure
    // is focusable). `click_handle` pumps to idle internally.
    h.click_handle(&header);

    assert_eq!(
        h.query().with_label("Symbol Coverage").count(),
        1,
        "precondition: body mounted after the expanding click",
    );

    let child_id = h
        .query()
        .with_label("Symbol Coverage")
        .one()
        .id
        .expect("body button must carry an ElementId");

    // The expanding click must focus the header (left-press focus follows the
    // focusable hit). Assert it directly rather than recovering via Tab.
    assert_eq!(
        h.focused(),
        Some(header_id),
        "expanding click must focus the disclosure header; focused = {:?}",
        h.focused(),
    );

    // From the header, one Tab moves into the body's focusable child.
    h.tab();
    h.pump_until_idle();

    assert_eq!(
        h.focused(),
        Some(child_id),
        "Tab from the disclosure header must reach the body's focusable child; \
         focused() = {:?}, header = {header_id:?}, child = {child_id:?}",
        h.focused(),
    );
}

#[test]
fn clicking_body_child_fires_its_handler_and_keeps_expanded() {
    // Regression: a left tap anywhere in the Disclosure's bounds used to
    // toggle it — including taps that land on an interactive child inside the
    // *body*. Clicking the body Button would bubble a Tap up to the Disclosure,
    // which collapsed and unmounted the child mid-press, so the child's own
    // `on_click` never fired. The toggle must be scoped to the header region.
    //
    // Build an EXPANDED disclosure with a focusable Button in the body wired
    // to a shared click counter, then CLICK the body child at its on-screen
    // bounds. Assert (a) the child's handler fired, and (b) the disclosure is
    // still expanded (body child still present).
    let clicks = Arc::new(AtomicUsize::new(0));
    let factory_clicks = Arc::clone(&clicks);
    let mut h = Harness::builder()
        .legacy_pump()
        .size(320.0, 600.0)
        .build(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    // Start expanded so the body child is mounted and clickable.
                    let expanded: Binding<bool> = ctx.state(0, || true);
                    let sink = Arc::clone(&factory_clicks);
                    Box::new(
                        Disclosure::new(
                            expanded,
                            TextView::new("Market Data"),
                            Button::text("Symbol Coverage")
                                .accessibility_label("Symbol Coverage")
                                .on_click(move || {
                                    sink.fetch_add(1, Ordering::SeqCst);
                                }),
                        )
                        .name("Market Data"),
                    )
                })
            }))
        });
    h.pump_until_idle();

    // Precondition: expanded, body child present.
    let child = h.query().with_label("Symbol Coverage").one();
    assert_eq!(
        h.query().with_label("Symbol Coverage").count(),
        1,
        "precondition: body child must be present while expanded",
    );

    // Click the body child at its on-screen bounds (center of the child).
    h.click_handle(&child);

    // (a) The child's own click handler must have fired.
    assert_eq!(
        clicks.load(Ordering::SeqCst),
        1,
        "clicking the body child must fire its on_click handler",
    );
    // (b) The disclosure must NOT have collapsed: the body child is still
    // present (the tap on the body did not bubble a toggle to the header).
    assert_eq!(
        h.query().with_label("Symbol Coverage").count(),
        1,
        "clicking the body child must NOT collapse the disclosure",
    );
}

#[test]
fn external_binding_set_expands_on_next_pump() {
    let (mut h, binding) = disclosure_harness();
    h.pump_until_idle();

    assert_eq!(
        h.query().with_label("Symbol Coverage").count(),
        0,
        "precondition: body absent while collapsed",
    );

    // Drive expansion from OUTSIDE the widget — no click. The binding was
    // captured during the factory's build; `set(true)` marks the subscribed
    // element dirty so the container's rebuild loop mounts the body.
    binding.set(true);
    h.pump_until_idle();

    assert_eq!(
        h.query().with_label("Symbol Coverage").count(),
        1,
        "external binding.set(true) must expand the disclosure on the next pump",
    );
}

/// Caret must render as a single stroked path (one `Primitive::Path`), never
/// as two `Primitive::Line` segments that leave a blunt double-rectangle tip.
///
/// Build an EXPANDED Disclosure (so the caret is at fraction 1.0 and
/// definitely drawn), snapshot the frame, and assert:
///
/// - `lines().len() == 0`  — no Line primitives in the whole frame
/// - `paths().len() >= 1`  — at least one Path primitive (the chevron)
/// - the path's stroke has `line_join == LineJoin::Round`
#[test]
fn caret_is_emitted_as_stroked_path_not_two_lines() {
    // Start expanded so the caret is at fraction 1.0 (definitely drawn).
    let mut h = Harness::builder()
        .legacy_pump()
        .size(320.0, 200.0)
        .build(|| {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let expanded: Binding<bool> = ctx.state(0, || true);
                    Box::new(Disclosure::new(
                        expanded,
                        TextView::new("Header"),
                        TextView::new("Body"),
                    ))
                })
            }))
        });
    h.pump_until_idle();

    let snap = h.snapshot();

    let line_count = snap.lines().len();
    let path_count = snap.paths().len();

    assert_eq!(
        line_count, 0,
        "caret must not emit any Primitive::Line; got {line_count} lines (paths={path_count})",
    );
    assert!(
        path_count >= 1,
        "caret must emit at least one Primitive::Path; got 0 paths",
    );

    // The caret path's stroke must have round join so the tip is crisp.
    let caret_path = snap
        .paths()
        .into_iter()
        .find(|p| p.stroke.is_some())
        .expect("at least one stroked path must exist (the caret)");
    let stroke: Stroke = caret_path.stroke.expect("path has stroke");
    assert_eq!(
        stroke.line_join,
        LineJoin::Round,
        "caret stroke must use LineJoin::Round; got {:?}",
        stroke.line_join,
    );
}

/// Hovering the disclosure header must resolve to `CursorStyle::Pointer`.
/// Uses `h.move_mouse` to place the pointer over the header and
/// `h.current_cursor()` to observe the resolved cursor.
///
/// Note: the a11y node bounds returned by `h.query()` cover the WHOLE
/// element (header + body), not just the header row. We hover near the
/// TOP of the element (origin.y + 10) so the point is robustly inside
/// the header even when expanded.
#[test]
fn hovering_header_resolves_pointer_cursor() {
    let (mut h, _) = disclosure_harness();
    h.pump_until_idle();

    // The a11y node bounds = the whole element. Hover near the TOP so the
    // point is robustly in the header row (not somewhere in a potential body).
    let header = h.query().with_label("Market Data").one();
    let bounds = header.bounds.expect("disclosure header must have bounds");
    let cx = bounds.origin.x + bounds.size.width / 2.0;
    let cy = bounds.origin.y + 10.0; // near the top = header row, not body

    h.move_mouse(cx, cy);

    assert_eq!(
        h.current_cursor(),
        CursorStyle::Pointer,
        "hovering the disclosure header must resolve to CursorStyle::Pointer"
    );
}

/// Hovering the BODY of an EXPANDED disclosure (with a non-interactive
/// `TextView` body) must NOT resolve to `CursorStyle::Pointer`.
///
/// This proves that `cursor_style_at` scopes the Pointer to the header only.
#[test]
fn hovering_expanded_body_does_not_resolve_pointer_cursor() {
    // Build an expanded disclosure with a plain TextView body (non-interactive,
    // so it has no cursor style of its own — the resolved cursor must be Default).
    //
    // We give the body a FIXED height of 200 px via a Frame wrapper so the body
    // region is always large and predictable, regardless of text metrics.
    use kui::LayoutModifiers;
    let mut h = Harness::builder()
        .legacy_pump()
        .size(320.0, 600.0)
        .build(|| {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let expanded: Binding<bool> = ctx.state(0, || true);
                    Box::new(
                        Disclosure::new(
                            expanded,
                            TextView::new("Market Data"),
                            // 200-px-tall body → body always taller than header
                            TextView::new("Body Text").frame_height(200.0),
                        )
                        .name("Market Data"),
                    )
                })
            }))
        });
    h.pump_until_idle();

    // Get the disclosure element's actual absolute bounds via its a11y id.
    let node = h.query().with_label("Market Data").one();
    let elem_id = node.id.expect("disclosure must carry an ElementId");
    let bounds = h
        .bounds_of(elem_id)
        .expect("disclosure must have layout bounds");

    // The element is now header (~20px) + body (200px) = ~220px total.
    // Hover at 75% down the element — well inside the body.
    let cx = bounds.origin.x + bounds.size.width / 2.0;
    let cy = bounds.origin.y + bounds.size.height * 0.75;

    h.move_mouse(cx, cy);

    assert_ne!(
        h.current_cursor(),
        CursorStyle::Pointer,
        "hovering the body of an expanded disclosure must NOT resolve to Pointer; \
         element bounds={bounds:?}, hover=({cx},{cy}), got {:?}",
        h.current_cursor()
    );
}

// ── Header hover background tests ─────────────────────────────────────────────

/// A distinct opaque color used as the hover highlight in the tests below.
const HOVER_COLOR: Color = Color::rgba(0xDE, 0xAD, 0xBE, 0xFF);

/// Build a harness with a Disclosure styled with `HOVER_COLOR` as the header
/// hover background. The body is a plain `TextView` (non-interactive) with a
/// fixed height of 200px so the body region is large and predictable.
fn hover_bg_harness() -> Harness {
    use kui::LayoutModifiers;
    Harness::builder()
        .legacy_pump()
        .size(320.0, 600.0)
        .build(|| {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let expanded: Binding<bool> = ctx.state(0, || false);
                    Box::new(
                        Disclosure::new(
                            expanded,
                            TextView::new("Header"),
                            TextView::new("Body").frame_height(200.0),
                        )
                        .name("Header")
                        .style(DisclosureStyle {
                            header_background_hovered: HOVER_COLOR,
                            ..DisclosureStyle::default()
                        }),
                    )
                })
            }))
        })
}

/// Without any hover, the snapshot must NOT contain a rect filled with
/// `HOVER_COLOR`.
///
/// This is the RED test — it must FAIL before implementation and pass after.
#[test]
fn no_hover_background_when_not_hovered() {
    let mut h = hover_bg_harness();
    h.pump_until_idle();

    let snap = h.snapshot();
    assert!(
        !snap.contains_fill_color(HOVER_COLOR),
        "disclosure must NOT emit a hover-background rect when the pointer is away; \
         rects: {:?}",
        snap.rects()
            .iter()
            .filter_map(|r| r.fill.as_ref().and_then(|p| p.as_solid()))
            .collect::<Vec<_>>()
    );
}

/// After `move_mouse` to the header center, the snapshot MUST contain a rect
/// filled with `HOVER_COLOR`.
#[test]
fn hover_background_appears_when_pointer_over_header() {
    let mut h = hover_bg_harness();
    h.pump_until_idle();

    // The disclosure a11y node bounds = whole element. Hover near the top
    // (y + 10) so the point is reliably in the header row, not the body.
    let node = h.query().with_label("Header").one();
    let bounds = node.bounds.expect("disclosure must have bounds");
    let cx = bounds.origin.x + bounds.size.width / 2.0;
    let cy = bounds.origin.y + 10.0;

    h.move_mouse(cx, cy);

    let snap = h.snapshot();
    assert!(
        snap.contains_fill_color(HOVER_COLOR),
        "disclosure must emit a rect filled with the hover color when the pointer \
         is over the header; rects fill colors: {:?}",
        snap.rects()
            .iter()
            .filter_map(|r| r.fill.as_ref().and_then(|p| p.as_solid()))
            .collect::<Vec<_>>()
    );
}

/// After the pointer enters the header and then moves away (out of the
/// element), the hover-background rect must disappear.
#[test]
fn hover_background_disappears_when_pointer_leaves() {
    let mut h = hover_bg_harness();
    h.pump_until_idle();

    let node = h.query().with_label("Header").one();
    let bounds = node.bounds.expect("disclosure must have bounds");
    let cx = bounds.origin.x + bounds.size.width / 2.0;
    let cy = bounds.origin.y + 10.0;

    // Enter header.
    h.move_mouse(cx, cy);
    // Then move well outside the element (origin - 50 guarantees outside).
    h.move_mouse(bounds.origin.x - 50.0, bounds.origin.y - 50.0);

    let snap = h.snapshot();
    assert!(
        !snap.contains_fill_color(HOVER_COLOR),
        "hover-background rect must disappear after the pointer leaves the element; \
         rects fill colors: {:?}",
        snap.rects()
            .iter()
            .filter_map(|r| r.fill.as_ref().and_then(|p| p.as_solid()))
            .collect::<Vec<_>>()
    );
}

/// Hovering the BODY of an EXPANDED disclosure must NOT produce the header
/// hover-background rect. This proves `tap_in_header` scopes the hover.
#[test]
fn hover_background_not_shown_when_pointer_over_body() {
    use kui::LayoutModifiers;
    // Start expanded so the body is present.
    let mut h = Harness::builder()
        .legacy_pump()
        .size(320.0, 600.0)
        .build(|| {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let expanded: Binding<bool> = ctx.state(0, || true);
                    Box::new(
                        Disclosure::new(
                            expanded,
                            TextView::new("Header"),
                            TextView::new("Body").frame_height(200.0),
                        )
                        .name("Header")
                        .style(DisclosureStyle {
                            header_background_hovered: HOVER_COLOR,
                            ..DisclosureStyle::default()
                        }),
                    )
                })
            }))
        });
    h.pump_until_idle();

    // Find the element's absolute bounds via ElementId (the a11y node bounds
    // cover the whole element = header + body).
    let node = h.query().with_label("Header").one();
    let elem_id = node.id.expect("disclosure must carry an ElementId");
    let bounds = h
        .bounds_of(elem_id)
        .expect("disclosure must have layout bounds");

    // Hover at 75% down the element — well inside the body region.
    let cx = bounds.origin.x + bounds.size.width / 2.0;
    let cy = bounds.origin.y + bounds.size.height * 0.75;

    h.move_mouse(cx, cy);

    let snap = h.snapshot();
    assert!(
        !snap.contains_fill_color(HOVER_COLOR),
        "hovering the body must NOT emit the header hover-background; \
         element bounds={bounds:?}, hover=({cx},{cy}); fill colors: {:?}",
        snap.rects()
            .iter()
            .filter_map(|r| r.fill.as_ref().and_then(|p| p.as_solid()))
            .collect::<Vec<_>>()
    );
}

/// With `header_background_hovered` left at the default (`Color::TRANSPARENT`),
/// hovering the header must NOT emit any Rect of that transparent color —
/// the guard that skips drawing fully-transparent fills must fire.
#[test]
fn default_transparent_hover_color_emits_no_rect() {
    let mut h = Harness::builder()
        .legacy_pump()
        .size(320.0, 600.0)
        .build(|| {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                DynView::new({
                    let expanded: Binding<bool> = ctx.state(0, || false);
                    Box::new(
                        Disclosure::new(expanded, TextView::new("Header"), TextView::new("Body"))
                            .name("Header"),
                        // DisclosureStyle::default() → header_background_hovered = TRANSPARENT
                    )
                })
            }))
        });
    h.pump_until_idle();

    let node = h.query().with_label("Header").one();
    let bounds = node.bounds.expect("disclosure must have bounds");
    let cx = bounds.origin.x + bounds.size.width / 2.0;
    let cy = bounds.origin.y + 10.0;

    h.move_mouse(cx, cy);

    let snap = h.snapshot();
    // No rect should be filled with fully-transparent color (alpha = 0).
    let all_rects = snap.rects();
    let transparent_count = all_rects
        .iter()
        .filter(|r| {
            r.fill
                .as_ref()
                .and_then(|p| p.as_solid())
                .map(|c| c.is_transparent())
                .unwrap_or(false)
        })
        .count();
    assert_eq!(
        transparent_count,
        0,
        "hovering with default transparent hover color must not emit any transparent-fill rect; \
         found {transparent_count} transparent-fill rects among {} total rects",
        all_rects.len()
    );
}
