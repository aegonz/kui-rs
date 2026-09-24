//! [`StableTextSlot`] — a layout helper that reserves a stable horizontal
//! slot for a text-bearing child, sized to the widest of a fixed set of
//! candidate strings.
//!
//! Solves the classic jitter problem in horizontal stacks: when a child's
//! rendered string changes width (e.g. `"1m"` → `"15m"`, `"747.80"` →
//! `"1,234.50"`, `"MOCK"` → `"12 ms"`), the parent `HStack` redistributes
//! space and every downstream sibling slides horizontally. By reserving a
//! `min_width` equal to the widest candidate the consumer expects, the
//! slot's size stays constant and siblings stop shifting.
//!
//! Sizing is computed via the framework's [`crate::text::TextMeasurer`]
//! (queried from the `BuildContext` environment) so widths track the
//! active font, font-scale, and density without hardcoded constants.
//! When no measurer is available — bare unit-test harnesses are the
//! main case — `fallback_min_width` provides a deterministic floor.
//!
//! # Cross-framework analogues
//!
//! - **Flutter**: `SizedBox(width: ...)` wrapping the variable child,
//!   with `IntrinsicWidth` or a pre-measured `TextPainter` to find the
//!   widest candidate.
//! - **SwiftUI**: `.frame(minWidth: , alignment: .leading)`.
//! - **CSS**: `min-inline-size` with a sentinel `::before` pseudo-element.
//!
//! # Invariants
//!
//! - The `text_style` passed to [`StableTextSlot::new`] **must** match the
//!   style the child renders with (font family, size, weight). A mismatch
//!   produces a slot that under- or over-reserves.
//! - Use only when the candidate set is bounded and known. Do **not** use
//!   for free-form user input — the slot would not protect against
//!   unbounded growth, and the candidate list can't enumerate every
//!   possible value.
//!
//! # Example
//!
//! ```ignore
//! use std::borrow::Cow;
//! use kui::composites::stable_text_slot;
//! use kui::component::primitives::TextView;
//! use kui::layout::HorizontalAlignment;
//! use kui::style::TextStyle;
//!
//! let style = TextStyle::new().font_size(12.0);
//! let view = stable_text_slot(TextView::new("1m".to_string()).font_size(12.0), style)
//!     .candidates(vec![
//!         Cow::Borrowed("1m"), Cow::Borrowed("5m"), Cow::Borrowed("15m"),
//!         Cow::Borrowed("1H"), Cow::Borrowed("1D"),
//!     ])
//!     .alignment(HorizontalAlignment::Leading);
//! ```

use std::borrow::Cow;

use crate::component::layout::{Frame, FrameElement};
use crate::component::{BuildContext, View};
use crate::layout::HorizontalAlignment;
use crate::style::TextStyle;
use crate::text::TextMeasurer;

/// A composite that wraps `content` in a [`Frame`] whose `min_width` is
/// the maximum measured width of `candidates` under `text_style`.
///
/// See module docs for the rationale and invariants.
#[derive(Debug, Clone)]
pub struct StableTextSlot<V> {
    content: V,
    candidates: Cow<'static, [Cow<'static, str>]>,
    text_style: TextStyle,
    alignment: HorizontalAlignment,
    fallback_min_width: f32,
    extra_min_width: f32,
}

impl<V> StableTextSlot<V> {
    /// Create a new slot wrapping `content`. The `text_style` must match
    /// the style the content renders with — see the module-level
    /// invariants. Defaults: empty candidate set, leading alignment,
    /// 0.0 fallback width (no reservation when no measurer is present),
    /// 0.0 extra width (no chrome buffer).
    #[inline]
    pub fn new(content: V, text_style: TextStyle) -> Self {
        Self {
            content,
            candidates: Cow::Borrowed(&[]),
            text_style,
            alignment: HorizontalAlignment::Leading,
            fallback_min_width: 0.0,
            extra_min_width: 0.0,
        }
    }

    /// Set the candidate strings whose widest measured width becomes the
    /// reserved slot width. Accepts both `&'static [Cow<'static, str>]`
    /// (compile-time list of `Cow::Borrowed`) and an owned `Vec` for
    /// runtime-derived candidate sets.
    #[must_use]
    pub fn candidates(mut self, candidates: impl Into<Cow<'static, [Cow<'static, str>]>>) -> Self {
        self.candidates = candidates.into();
        self
    }

    /// Choose how the content sits within the reserved slot when it's
    /// narrower than the slot. Defaults to [`HorizontalAlignment::Leading`].
    #[must_use]
    pub const fn alignment(mut self, alignment: HorizontalAlignment) -> Self {
        self.alignment = alignment;
        self
    }

    /// Minimum width applied when no [`TextMeasurer`] is available in the
    /// build context (bare unit-test harnesses). Defaults to `0.0`.
    #[must_use]
    pub const fn fallback_min_width(mut self, width: f32) -> Self {
        self.fallback_min_width = width;
        self
    }

    /// Add a fixed pixel buffer to the measured candidate width. Use when
    /// the slot wraps a non-text child whose final width is `text + chrome`
    /// — for example a padded pill (`text + horizontal padding + rounded
    /// background`). Pass the chrome width here so the slot's reservation
    /// matches the rendered child's actual width and downstream siblings
    /// stay anchored.
    ///
    /// Defaults to `0.0` (no buffer) which is correct when the slot wraps
    /// a bare `TextView`.
    #[must_use]
    pub const fn extra_min_width(mut self, extra: f32) -> Self {
        self.extra_min_width = extra;
        self
    }

    fn resolve_min_width(&self, ctx: &BuildContext) -> f32 {
        let base = compute_min_width(ctx, &self.candidates, &self.text_style)
            .unwrap_or(self.fallback_min_width);
        base + self.extra_min_width
    }
}

impl<V: View + Clone> View for StableTextSlot<V> {
    type Element = FrameElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let min_width = self.resolve_min_width(ctx);
        Frame::new(self.content.clone())
            .min_width(min_width)
            .alignment(self.alignment)
            .build(ctx)
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let min_width = self.resolve_min_width(ctx);
        Frame::new(self.content.clone())
            .min_width(min_width)
            .alignment(self.alignment)
            .rebuild(element, ctx)
    }
}

/// Convenience constructor matching the `composites::*` ergonomics used
/// elsewhere (`text_list`, `format_shortcut`, etc.).
#[inline]
pub fn stable_text_slot<V>(content: V, text_style: TextStyle) -> StableTextSlot<V> {
    StableTextSlot::new(content, text_style)
}

fn compute_min_width(
    ctx: &BuildContext,
    candidates: &[Cow<'_, str>],
    style: &TextStyle,
) -> Option<f32> {
    if candidates.is_empty() {
        return None;
    }
    let measurer = ctx.get::<TextMeasurer>()?;
    // Each `measure` call routes through `TextMeasurer::measure_with_metrics`,
    // which consults the process-wide `ShapeCache` keyed on (font_id,
    // size_q, scale_q, locale_hash, content_hash, content_len). A stable
    // candidate set produces all hits after the first frame. See ADR-019.
    // No need to memoize the max here — per-string cache hits already
    // collapse this to ~zero work on steady-state rebuilds.
    Some(
        candidates
            .iter()
            .map(|s| measurer.measure(s, style, None).width)
            .fold(0.0_f32, f32::max),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::TextView;
    use crate::component::{Element, LayoutCtx};
    use crate::environment::Environment;
    use crate::layout::{BoxConstraints, LayoutOwner, Size};

    fn env_with_measurer() -> Environment {
        let mut env = Environment::new();
        env.insert(TextMeasurer::new());
        env
    }

    fn text_view_for(text: &'static str) -> TextView {
        TextView::new(text.to_string()).font_size(12.0)
    }

    #[test]
    fn build_does_not_panic_with_one_candidate() {
        let env = env_with_measurer();
        let style = TextStyle::new().font_size(12.0);
        let view = stable_text_slot(text_view_for("1m"), style)
            .candidates(vec![Cow::Borrowed("1m")])
            .alignment(HorizontalAlignment::Leading);
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let _element = view.build(&mut ctx);
    }

    #[test]
    fn slot_width_matches_widest_candidate_under_measurer() {
        let env = env_with_measurer();
        let style = TextStyle::new().font_size(12.0);
        let installed = env.get::<TextMeasurer>().expect("measurer installed");
        let widest = ["1m", "15m", "1M"]
            .iter()
            .map(|s| installed.measure(s, &style, None).width)
            .fold(0.0_f32, f32::max);
        let bare_one_m = installed.measure("1m", &style, None).width;

        let view = stable_text_slot(text_view_for("1m"), style.clone())
            .candidates(vec![
                Cow::Borrowed("1m"),
                Cow::Borrowed("15m"),
                Cow::Borrowed("1M"),
            ])
            .alignment(HorizontalAlignment::Leading);
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = view.build(&mut ctx);

        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let resolved = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(500.0, 100.0)),
            &mut layout_ctx,
        );
        // Reserved slot is at least as wide as the widest measured candidate.
        assert!(
            resolved.width + 0.5 >= widest,
            "slot width {} should reserve at least the widest candidate width {widest}",
            resolved.width,
        );
        // Sanity: the bare TextView for "1m" alone is narrower than the slot.
        assert!(
            resolved.width >= bare_one_m,
            "slot width {} must be >= bare '1m' width {bare_one_m}",
            resolved.width,
        );
    }

    #[test]
    fn alignment_swap_changes_inner_origin() {
        let env = env_with_measurer();
        let style = TextStyle::new().font_size(12.0);

        // Leading: child sits at x=0 within the slot.
        let leading = stable_text_slot(text_view_for("1m"), style.clone())
            .candidates(vec![Cow::Borrowed("1m"), Cow::Borrowed("15m")])
            .alignment(HorizontalAlignment::Leading);
        let trailing = stable_text_slot(text_view_for("1m"), style.clone())
            .candidates(vec![Cow::Borrowed("1m"), Cow::Borrowed("15m")])
            .alignment(HorizontalAlignment::Trailing);

        let leading_x = laid_out_child_origin_x(&env, leading);
        let trailing_x = laid_out_child_origin_x(&env, trailing);

        // Leading anchors the child at the slot's left edge; trailing
        // pushes it to the right. The two must differ.
        assert!(
            (trailing_x - leading_x).abs() > 0.5,
            "expected leading ({leading_x}) and trailing ({trailing_x}) child origins to differ",
        );
        assert!(
            leading_x.abs() < 0.5,
            "leading-aligned child should sit at x≈0 (got {leading_x})",
        );
        assert!(
            trailing_x > leading_x,
            "trailing-aligned child should sit further right than leading (leading={leading_x}, trailing={trailing_x})",
        );
    }

    #[test]
    fn extra_min_width_adds_chrome_buffer_to_measured_candidate() {
        let env = env_with_measurer();
        let style = TextStyle::new().font_size(12.0);
        let measured = env
            .get::<TextMeasurer>()
            .expect("measurer installed")
            .measure("1m", &style, None)
            .width;

        let view = stable_text_slot(text_view_for("1m"), style)
            .candidates(vec![Cow::Borrowed("1m")])
            .extra_min_width(20.0);
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = view.build(&mut ctx);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let resolved = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(500.0, 100.0)),
            &mut layout_ctx,
        );
        // The slot reserves measured candidate width PLUS the chrome buffer.
        assert!(
            (resolved.width - (measured + 20.0)).abs() < 0.5,
            "expected slot width = measured ({measured}) + extra (20) ≈ {}; got {}",
            measured + 20.0,
            resolved.width,
        );
    }

    #[test]
    fn fallback_min_width_used_when_no_measurer_present() {
        // Bare environment with no TextMeasurer installed.
        let env = Environment::new();
        let style = TextStyle::new().font_size(12.0);

        let view = stable_text_slot(text_view_for("1m"), style)
            .candidates(vec![Cow::Borrowed("1m"), Cow::Borrowed("15m")])
            .fallback_min_width(40.0);

        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = view.build(&mut ctx);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let resolved = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(500.0, 100.0)),
            &mut layout_ctx,
        );
        assert!(
            (resolved.width - 40.0).abs() < 0.5,
            "expected fallback to pin slot width to 40 (got {})",
            resolved.width,
        );
    }

    fn laid_out_child_origin_x(env: &Environment, view: impl View) -> f32 {
        let mut ctx = BuildContext::new(env);
        let mut element = view.build(&mut ctx);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, env, &transaction);
        // layout-v2: single-pass `layout` both measures and positions the
        // child; the old explicit `layout_children` pass is gone. The child's
        // origin is read back via `cached_child_bounds`.
        let _size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(500.0, 100.0)),
            &mut layout_ctx,
        );
        element.cached_child_bounds()[0].origin.x
    }
}
