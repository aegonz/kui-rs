//! [`ReactiveText`] — a fixed-slot text primitive rendering an Observable value.
//!
//! Renders the current value of an [`Observable`] inside a stable-width slot
//! sized to the widest of a candidate string set. The slot width is computed
//! at build/rebuild time via [`TextMeasurer`]; downstream siblings in an
//! `HStack` therefore never shift when the displayed string changes width.
//!
//! A retained, subscriber-local paint lease means value changes skip rebuild
//! and layout while still invalidating both the primitive cache and this
//! element's accessibility projection. Sharing the same observable with a
//! rebuild consumer does not retune either subscriber.

use std::borrow::Cow;
use std::sync::Arc;

use crate::accessibility::{AccessibilityNode, AccessibilityRole};
use crate::component::{
    Accessible, BuildContext, DirtyFlags, DirtyKind, Element, ElementNode, EventHandler, Lifecycle,
    View,
};
use crate::interaction::ElementId;
use crate::layout::{
    Align, Align2, BoxConstraints, HorizontalAlignment, LayoutCtx, Point, Rect, Size,
};
use crate::lifecycle::LifecycleContext;
use crate::reactive::dependency::{DirectDependency, SubscriberTarget};
use crate::render::RenderContext;
use crate::state::Observable;
use crate::style::{Color, TextStyle};
use crate::text::TextMeasurer;

/// Thread-safe closure mapping a value to its display string.
type StringFn<T> = Arc<dyn Fn(&T) -> String + Send + Sync>;
/// Thread-safe closure mapping a value to a [`Color`].
type ColorFn<T> = Arc<dyn Fn(&T) -> Color + Send + Sync>;

// ---------------------------------------------------------------------------
// Public view type
// ---------------------------------------------------------------------------

/// A fixed-slot text primitive that renders an [`Observable`]-backed value.
///
/// The horizontal slot is sized to the widest of the provided `candidates`
/// (measured via [`TextMeasurer`]) so siblings in an `HStack` stay anchored
/// as the displayed string changes.
///
/// An optional "pill" background can be configured via
/// [`background_color_fn`](Self::background_color_fn): when set, a filled
/// rounded rectangle is painted behind the text, covering the full reserved
/// slot. The slot dimensions include the configured padding so the pill is
/// fixed-width (no jitter on value change). When no background is configured,
/// behavior is unchanged (plain text, no rect).
pub struct ReactiveText<T> {
    value: Observable<T>,
    value_fn: StringFn<T>,
    color_fn: ColorFn<T>,
    background_color_fn: Option<ColorFn<T>>,
    corner_radius: f32,
    h_padding: f32,
    v_padding: f32,
    candidates: Cow<'static, [Cow<'static, str>]>,
    text_style: TextStyle,
    alignment: HorizontalAlignment,
    fallback_min_width: f32,
}

impl<T> Clone for ReactiveText<T> {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            value_fn: Arc::clone(&self.value_fn),
            color_fn: Arc::clone(&self.color_fn),
            background_color_fn: self.background_color_fn.clone(),
            corner_radius: self.corner_radius,
            h_padding: self.h_padding,
            v_padding: self.v_padding,
            candidates: self.candidates.clone(),
            text_style: self.text_style.clone(),
            alignment: self.alignment,
            fallback_min_width: self.fallback_min_width,
        }
    }
}

/// Convenience constructor.
///
/// ```ignore
/// use std::borrow::Cow;
/// use kui::composites::reactive_text;
/// use kui::state::Observable;
///
/// let obs = Observable::new(42.0_f32);
/// let view = reactive_text(obs, |v: &f32| format!("{v:.2}"))
///     .candidates(vec![Cow::Borrowed("100.00"), Cow::Borrowed("999.00")]);
/// ```
///
/// The paint-only policy belongs to this element's exact subscription edge;
/// other consumers of `value` keep their own independently chosen dirty kind.
pub fn reactive_text<T, F>(value: Observable<T>, value_fn: F) -> ReactiveText<T>
where
    T: Clone + Send + Sync + 'static,
    F: Fn(&T) -> String + Send + Sync + 'static,
{
    ReactiveText {
        value,
        value_fn: Arc::new(value_fn),
        color_fn: Arc::new(|_| Color::WHITE),
        background_color_fn: None,
        corner_radius: 0.0,
        h_padding: 0.0,
        v_padding: 0.0,
        candidates: Cow::Borrowed(&[]),
        text_style: TextStyle::new(),
        alignment: HorizontalAlignment::Leading,
        fallback_min_width: 0.0,
    }
}

impl<T> ReactiveText<T> {
    /// Override the color produced for a given value.
    #[must_use]
    pub fn color_fn<F: Fn(&T) -> Color + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.color_fn = Arc::new(f);
        self
    }

    /// Set a background color function to paint a filled rounded-rectangle
    /// (pill) behind the text.
    ///
    /// When set, the slot dimensions include the configured padding (see
    /// [`padding`](Self::padding)) so the pill is fixed-width — no jitter on
    /// value change. When not set (the default), no background is painted and
    /// padding has no effect.
    #[must_use]
    pub fn background_color_fn<F: Fn(&T) -> Color + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.background_color_fn = Some(Arc::new(f));
        self
    }

    /// Corner radius for the pill background (default `0.0`).
    ///
    /// Has no visible effect when no [`background_color_fn`](Self::background_color_fn) is set.
    #[must_use]
    pub const fn corner_radius(mut self, r: f32) -> Self {
        self.corner_radius = r;
        self
    }

    /// Inner padding between the pill edge and the text (default `0.0, 0.0`).
    ///
    /// `h` is applied on both the left and right sides; `v` on top and bottom.
    /// When a background is present, the reserved slot is inflated by these
    /// amounts (`slot_width += 2*h`, `slot_height += 2*v`). Has no visible
    /// effect when no [`background_color_fn`](Self::background_color_fn) is set.
    #[must_use]
    pub const fn padding(mut self, h: f32, v: f32) -> Self {
        self.h_padding = h;
        self.v_padding = v;
        self
    }

    /// Set the candidate strings used to size the slot.
    #[must_use]
    pub fn candidates(mut self, c: impl Into<Cow<'static, [Cow<'static, str>]>>) -> Self {
        self.candidates = c.into();
        self
    }

    /// Set the text style (font, size, weight, …).
    #[must_use]
    pub fn text_style(mut self, s: TextStyle) -> Self {
        self.text_style = s;
        self
    }

    /// Choose how text sits within the slot when it is narrower than the
    /// reserved width. Defaults to [`HorizontalAlignment::Leading`].
    #[must_use]
    pub const fn alignment(mut self, a: HorizontalAlignment) -> Self {
        self.alignment = a;
        self
    }

    /// Minimum slot width used when no [`TextMeasurer`] is in the
    /// environment (e.g. bare unit-test harnesses). Defaults to `0.0`.
    #[must_use]
    pub const fn fallback_min_width(mut self, w: f32) -> Self {
        self.fallback_min_width = w;
        self
    }
}

// ---------------------------------------------------------------------------
// Slot measurement helper
// ---------------------------------------------------------------------------

/// Measure the slot dimensions from the candidate set.
///
/// Returns `(slot_width, line_height)`.
///
/// * If there is no [`TextMeasurer`] in `ctx` or the candidate list is empty,
///   falls back to `(fallback, font_size * 1.3)`.
/// * Otherwise returns the max `(width, height)` over all candidates.
fn measure_slot(
    ctx: &BuildContext,
    candidates: &[Cow<'_, str>],
    style: &TextStyle,
    fallback: f32,
) -> (f32, f32) {
    let line_height_fallback = (style.font_size * 1.3).max(1.0);

    if candidates.is_empty() {
        return (fallback, line_height_fallback);
    }

    let Some(measurer) = ctx.get::<TextMeasurer>() else {
        return (fallback, line_height_fallback);
    };

    let (w, h) = candidates
        .iter()
        .map(|s| {
            let sz = measurer.measure(s, style, None);
            (sz.width, sz.height)
        })
        .fold((0.0_f32, 0.0_f32), |(aw, ah), (w, h)| {
            (aw.max(w), ah.max(h))
        });

    (w.max(fallback), h.max(line_height_fallback))
}

// ---------------------------------------------------------------------------
// Align2 mapping
// ---------------------------------------------------------------------------

fn align2_for(alignment: HorizontalAlignment) -> Align2 {
    match alignment {
        HorizontalAlignment::Leading => Align2::new(Align::Min, Align::Center),
        HorizontalAlignment::Center => Align2::CENTER_CENTER,
        HorizontalAlignment::Trailing => Align2::new(Align::Max, Align::Center),
        HorizontalAlignment::Custom(_) => Align2::new(Align::Min, Align::Center),
    }
}

// ---------------------------------------------------------------------------
// Element
// ---------------------------------------------------------------------------

/// The retained element produced by [`ReactiveText`].
pub struct ReactiveTextElement<T> {
    id: ElementId,
    value: Observable<T>,
    value_dependency: DirectDependency,
    value_fn: StringFn<T>,
    color_fn: ColorFn<T>,
    background_color_fn: Option<ColorFn<T>>,
    corner_radius: f32,
    h_padding: f32,
    v_padding: f32,
    text_style: TextStyle,
    alignment: HorizontalAlignment,
    slot_width: f32,
    line_height: f32,
    dirty: DirtyFlags,
}

// ---------------------------------------------------------------------------
// View impl
// ---------------------------------------------------------------------------

impl<T: Clone + Send + Sync + 'static> View for ReactiveText<T> {
    type Element = ReactiveTextElement<T>;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        let target = SubscriberTarget::for_element(id, ctx, DirtyKind::Paint).with_accessibility();
        let (_, value_dependency) = DirectDependency::subscribe(&self.value, target);
        let (text_width, text_height) = measure_slot(
            ctx,
            &self.candidates,
            &self.text_style,
            self.fallback_min_width,
        );
        // When a background pill is configured, inflate the slot by padding.
        let (slot_width, line_height) = if self.background_color_fn.is_some() {
            (
                text_width + 2.0 * self.h_padding,
                text_height + 2.0 * self.v_padding,
            )
        } else {
            (text_width, text_height)
        };
        ReactiveTextElement {
            id,
            value: self.value.clone(),
            value_dependency,
            value_fn: Arc::clone(&self.value_fn),
            color_fn: Arc::clone(&self.color_fn),
            background_color_fn: self.background_color_fn.clone(),
            corner_radius: self.corner_radius,
            h_padding: self.h_padding,
            v_padding: self.v_padding,
            text_style: self.text_style.clone(),
            alignment: self.alignment,
            slot_width,
            line_height,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let target =
            SubscriberTarget::for_element(element.id, ctx, DirtyKind::Paint).with_accessibility();
        let (_, dependency_update) = element
            .value_dependency
            .prepare_read_or_replace(&self.value, target);
        let (text_width, text_height) = measure_slot(
            ctx,
            &self.candidates,
            &self.text_style,
            self.fallback_min_width,
        );
        let (slot_width, line_height) = if self.background_color_fn.is_some() {
            (
                text_width + 2.0 * self.h_padding,
                text_height + 2.0 * self.v_padding,
            )
        } else {
            (text_width, text_height)
        };
        let geometry_changed = (element.slot_width - slot_width).abs() > 0.01
            || (element.line_height - line_height).abs() > 0.01;

        element.value = self.value.clone();
        element.value_fn = Arc::clone(&self.value_fn);
        element.color_fn = Arc::clone(&self.color_fn);
        element.background_color_fn = self.background_color_fn.clone();
        element.corner_radius = self.corner_radius;
        element.h_padding = self.h_padding;
        element.v_padding = self.v_padding;
        element.text_style = self.text_style.clone();
        element.alignment = self.alignment;
        element.slot_width = slot_width;
        element.line_height = line_height;
        element.dirty.clear_rebuild();
        dependency_update.commit(&mut element.value_dependency);

        geometry_changed
    }
}

// ---------------------------------------------------------------------------
// Element impl
// ---------------------------------------------------------------------------

impl<T: Clone + Send + Sync + 'static> Element for ReactiveTextElement<T> {
    fn element_id(&self) -> ElementId {
        self.id
    }

    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        self.dirty.needs_layout = false;
        constraints.constrain(Size::new(self.slot_width, self.line_height))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let v = self.value.peek();
        let text = (self.value_fn)(&v);
        let color = (self.color_fn)(&v);

        if let Some(bg_fn) = &self.background_color_fn {
            // Paint the pill background covering the full slot.
            let bg_color = bg_fn(&v);
            let pill_bounds = Rect::new(Point::ZERO, size);
            ctx.fill_rounded_rect(pill_bounds, self.corner_radius, bg_color);

            // Draw text inset by padding inside the pill.
            let inner_bounds = Rect::from_xywh(
                self.h_padding,
                self.v_padding,
                (size.width - 2.0 * self.h_padding).max(0.0),
                (size.height - 2.0 * self.v_padding).max(0.0),
            );
            ctx.draw_text_in_rect(
                &text,
                inner_bounds,
                &self
                    .text_style
                    .clone()
                    .color(color)
                    .align(align2_for(self.alignment)),
            );
        } else {
            // No background — render exactly as before.
            let bounds = Rect::new(Point::ZERO, size);
            ctx.draw_text_in_rect(
                &text,
                bounds,
                &self
                    .text_style
                    .clone()
                    .color(color)
                    .align(align2_for(self.alignment)),
            );
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        None
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        None
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &[]
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut []
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &[]
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl<T: Clone + Send + Sync + 'static> Lifecycle for ReactiveTextElement<T> {
    fn on_unmounting_descendants(&mut self, _ctx: &LifecycleContext) {
        self.value_dependency.detach();
    }
}

/// Static text projects into the accessibility tree (audit C-039). The name
/// is the CURRENT formatted value — the same string `render` paints via
/// `peek()`. Value ticks are paint-only (`DirtyKind::Paint`) and do not mark
/// the a11y tree dirty, so between emits an attached AT sees the value as of
/// the last emitted `TreeUpdate`; any tree/layout/focus/announcement change
/// refreshes it. That staleness window is the change-gate's existing
/// contract, not new to this projection.
impl<T: Clone + Send + Sync + 'static> Accessible for ReactiveTextElement<T> {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let text = (self.value_fn)(&self.value.peek());
        // Empty formatted output is decorative — no blank Label nodes.
        if text.is_empty() {
            return None;
        }
        Some(
            AccessibilityNode::new(AccessibilityRole::Text)
                .element_id(self.id)
                .name(text),
        )
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::{Element, LayoutCtx};
    use crate::environment::Environment;
    use crate::layout::{BoxConstraints, LayoutOwner};
    use crate::state::Observable;
    use crate::style::TextStyle;
    use crate::text::TextMeasurer;
    use std::borrow::Cow;

    fn env_with_measurer() -> Environment {
        let mut env = Environment::new();
        env.insert(TextMeasurer::new());
        env
    }

    #[test]
    fn value_set_marks_paint_only_not_rebuild_or_layout() {
        let obs = Observable::new(0_i32);
        let view = reactive_text(obs.clone(), |v: &i32| v.to_string())
            .candidates(vec![Cow::Borrowed("99999")]);
        let env = env_with_measurer();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let element = view.build(&mut ctx);
        harness.registry.clear();

        obs.set(1);

        assert!(harness.registry.is_paint_only(element.id));
        assert!(!harness.registry.is_dirty(element.id));
        assert!(harness.registry.is_accessibility_changed(element.id));
    }

    #[test]
    fn render_emits_peeked_value() {
        use crate::render::{Primitive, RenderContext};

        let env = env_with_measurer();
        let obs = Observable::new(7_i32);
        let view = reactive_text(obs.clone(), |v: &i32| format!("v={v}"))
            .candidates(vec![Cow::Borrowed("v=99999")]);
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let mut element = view.build(&mut ctx);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 50.0)),
            &mut layout_ctx,
        );

        let mut render_ctx = RenderContext::new();
        element.render(&mut render_ctx, size);
        let primitives = render_ctx.into_primitives();

        // draw_text_in_rect with default style (clips) wraps text in a Group.
        // Recursively collect all text content strings.
        fn collect_text(primitives: &[Primitive]) -> Vec<String> {
            let mut out = Vec::new();
            for p in primitives {
                match p {
                    Primitive::Text(t) => out.push(t.content.to_string()),
                    Primitive::Group(g) => out.extend(collect_text(&g.primitives)),
                    _ => {}
                }
            }
            out
        }

        let texts = collect_text(&primitives);
        assert!(
            texts.iter().any(|t| t == "v=7"),
            "render must emit the peeked value 'v=7'; got: {texts:?}"
        );
    }

    #[test]
    fn value_change_does_not_trigger_layout_or_spatial_rebuild() {
        use crate::component::layout::cache::cache_miss_count;
        use crate::component::primitives::RectView;
        use crate::component::{HStack, VStack};
        use crate::layout::Size as LSize;
        use crate::view_host::ViewContainer;
        use crate::view_host::ViewFactory;

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let price = Observable::new(100.0_f32);
        let price_for_factory = price.clone();
        let factory: ViewFactory = Box::new(move || {
            let p = price_for_factory.clone();
            Box::new(VStack::new((
                RectView::new(),
                HStack::new((reactive_text(p, |v: &f32| format!("{v:.2}"))
                    .candidates(vec![Cow::Borrowed("999.00")]),)),
            )))
        });
        let mut container = ViewContainer::new(factory, runtime.handle().clone(), tx);
        container.resize(LSize::new(400.0, 300.0));
        container.rebuild();
        container.layout();

        // Delta, not reset/read: `cache_miss_count` is a process-global
        // counter shared with every other test in the binary, so absolute
        // reads are flaky under the parallel test runner.
        let miss0 = cache_miss_count();
        let spatial0 = container.spatial_index_rebuild_invocations();
        let struct0 = container.reconciler().structural_version();
        price.set(101.0);
        container.rebuild();
        container.layout();

        assert_eq!(
            cache_miss_count() - miss0,
            0,
            "value change must not re-measure any element"
        );
        assert_eq!(
            container.spatial_index_rebuild_invocations() - spatial0,
            0,
            "no spatial rebuild"
        );
        assert_eq!(
            container.reconciler().structural_version() - struct0,
            0,
            "no structural bump"
        );
    }

    /// A paint-only state change must repaint from the retained primitive
    /// cache *without* re-running the view factory. Re-running it recomposes
    /// the entire view tree every frame — the amplifier that turns a single
    /// continuous render-only animation (e.g. a `PulseOpacity` dot) into
    /// ~50% idle CPU. The factory closure counts its own invocations.
    #[test]
    fn paint_only_change_does_not_rerun_view_factory() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        use crate::component::primitives::RectView;
        use crate::component::{HStack, VStack};
        use crate::layout::Size as LSize;
        use crate::view_host::{ViewContainer, ViewFactory};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let price = Observable::new(100.0_f32);
        let price_for_factory = price.clone();
        let factory_runs = Arc::new(AtomicUsize::new(0));
        let runs = Arc::clone(&factory_runs);
        let factory: ViewFactory = Box::new(move || {
            runs.fetch_add(1, Ordering::Relaxed);
            let p = price_for_factory.clone();
            Box::new(VStack::new((
                RectView::new(),
                HStack::new((reactive_text(p, |v: &f32| format!("{v:.2}"))
                    .candidates(vec![Cow::Borrowed("999.00")]),)),
            )))
        });
        let mut container = ViewContainer::new(factory, runtime.handle().clone(), tx);
        container.resize(LSize::new(400.0, 300.0));
        container.rebuild();
        container.layout();

        // Baseline factory-run count after the initial build.
        let runs_after_build = factory_runs.load(Ordering::Relaxed);

        price.set(101.0);
        container.rebuild();
        container.layout();

        assert_eq!(
            factory_runs.load(Ordering::Relaxed),
            runs_after_build,
            "paint-only change must not re-run the view factory (full recompose)"
        );
    }

    // -----------------------------------------------------------------------
    // Pill background tests
    // -----------------------------------------------------------------------

    #[test]
    fn pill_reserves_text_plus_padding() {
        let env = env_with_measurer();
        let style = TextStyle::new().font_size(12.0);
        let measurer = env.get::<TextMeasurer>().unwrap();
        let candidates = [Cow::Borrowed("100.00"), Cow::Borrowed("999.00")];
        let (text_w, text_h) = candidates
            .iter()
            .map(|s| {
                let sz = measurer.measure(s.as_ref(), &style, None);
                (sz.width, sz.height)
            })
            .fold((0.0_f32, 0.0_f32), |(aw, ah), (w, h)| {
                (aw.max(w), ah.max(h))
            });

        let obs = Observable::new(742.0_f32);
        let view = reactive_text(obs, |v: &f32| format!("{v:.2}"))
            .text_style(style.clone())
            .candidates(candidates.to_vec())
            .padding(8.0, 2.0)
            .background_color_fn(|_: &f32| Color::rgb(0, 200, 0));

        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let mut element = view.build(&mut ctx);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(500.0, 100.0)),
            &mut layout_ctx,
        );

        let expected_w = text_w + 16.0; // 2 * h_padding
        let expected_h = text_h + 4.0; // 2 * v_padding
        assert!(
            (size.width - expected_w).abs() < 0.5,
            "pill width {:.2} should be text_w {:.2} + 16.0 = {:.2}",
            size.width,
            text_w,
            expected_w
        );
        assert!(
            (size.height - expected_h).abs() < 0.5,
            "pill height {:.2} should be text_h {:.2} + 4.0 = {:.2}",
            size.height,
            text_h,
            expected_h
        );
    }

    #[test]
    fn pill_render_emits_background_rect_and_text() {
        use crate::render::{Primitive, RenderContext};

        let env = env_with_measurer();
        let obs = Observable::new(42_i32);
        let view = reactive_text(obs, |v: &i32| format!("{v}"))
            .candidates(vec![Cow::Borrowed("999")])
            .padding(4.0, 2.0)
            .corner_radius(4.0)
            .background_color_fn(|_: &i32| Color::rgb(50, 130, 230));

        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let mut element = view.build(&mut ctx);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 50.0)),
            &mut layout_ctx,
        );

        let mut render_ctx = RenderContext::new();
        element.render(&mut render_ctx, size);
        let primitives = render_ctx.into_primitives();

        fn collect_text(primitives: &[Primitive]) -> Vec<String> {
            let mut out = Vec::new();
            for p in primitives {
                match p {
                    Primitive::Text(t) => out.push(t.content.to_string()),
                    Primitive::Group(g) => out.extend(collect_text(&g.primitives)),
                    _ => {}
                }
            }
            out
        }

        fn has_rect(primitives: &[Primitive]) -> bool {
            for p in primitives {
                match p {
                    Primitive::Rect(_) => return true,
                    Primitive::Group(g) if has_rect(&g.primitives) => {
                        return true;
                    }
                    _ => {}
                }
            }
            false
        }

        let texts = collect_text(&primitives);
        assert!(
            texts.iter().any(|t| t == "42"),
            "render must emit the text '42'; got: {texts:?}"
        );
        assert!(
            has_rect(&primitives),
            "render with background_color_fn must emit a Primitive::Rect for the pill"
        );
    }

    #[test]
    fn no_background_emits_text_only() {
        use crate::render::{Primitive, RenderContext};

        let env = env_with_measurer();
        let obs = Observable::new(7_i32);
        let view =
            reactive_text(obs, |v: &i32| format!("{v}")).candidates(vec![Cow::Borrowed("999")]);
        // No background_color_fn set — plain text path.

        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let mut element = view.build(&mut ctx);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 50.0)),
            &mut layout_ctx,
        );

        let mut render_ctx = RenderContext::new();
        element.render(&mut render_ctx, size);
        let primitives = render_ctx.into_primitives();

        fn has_rect(primitives: &[Primitive]) -> bool {
            for p in primitives {
                match p {
                    Primitive::Rect(_) => return true,
                    Primitive::Group(g) if has_rect(&g.primitives) => {
                        return true;
                    }
                    _ => {}
                }
            }
            false
        }

        assert!(
            !has_rect(&primitives),
            "no background_color_fn → render must NOT emit any Primitive::Rect; got: {primitives:?}"
        );
    }

    #[test]
    fn slot_width_matches_widest_candidate() {
        let env = env_with_measurer();
        let style = TextStyle::new().font_size(12.0);
        let widest = ["100.00", "999.00"]
            .iter()
            .map(|s| {
                env.get::<TextMeasurer>()
                    .unwrap()
                    .measure(s, &style, None)
                    .width
            })
            .fold(0.0_f32, f32::max);
        let obs = Observable::new(742.0_f32);
        let view = reactive_text(obs, |v: &f32| format!("{v:.2}"))
            .text_style(style.clone())
            .candidates(vec![Cow::Borrowed("100.00"), Cow::Borrowed("999.00")]);
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let mut element = view.build(&mut ctx);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(500.0, 100.0)),
            &mut layout_ctx,
        );
        assert!(
            size.width + 0.5 >= widest,
            "slot width {} must reserve at least widest candidate {widest}",
            size.width
        );
    }
}
