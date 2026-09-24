//! Visual surface modifiers: opacity, blur, shader effects, shadow, font/color/control-size styling, mask, group wrappers, overlays, popups, sheets, and tooltips.
//!
//! Provides [`VisualModifiers`], one slice of the modifier API. See
//! [`super`] for the full surface; importing [`super::ViewExt`]
//! alone is not enough to call these methods — each sub-trait must
//! be in scope.

use crate::component::layout::{
    Background, Blur, Clipped, CompositingGroup, DrawingGroup, FontScope, Mask, Opacity, Overlay,
    ShaderEffect, Shadowed, StylingScope,
};
use crate::component::traits::View;
use crate::composites::{
    AlertAction, RepaintBoundary, alert_modal, confirmation_dialog_modal, popover, sheet_modal,
};
use crate::environment::{
    ControlSize, Density, EnvFont, ForegroundColor, LineLimit, MinimumScaleFactor, Tint,
    TruncationMode,
};
use crate::overlay::Placement;
use crate::overlay::{Modal, Popup, Tooltip};
use crate::state::Binding;
use crate::style::{Color, FontWeight, Shadow, TextOverflow};

/// Visual surface modifiers: opacity, blur, shader effects, shadow, font/color/control-size styling, mask, group wrappers, overlays, popups, sheets, and tooltips.
///
/// Auto-implemented for every [`View`]. Importing this trait brings the
/// methods below into scope; importing only [`super::ViewExt`] does not.
pub trait VisualModifiers: View + Sized {
    /// Multiply this view's rendered opacity.
    #[inline]
    fn opacity(self, opacity: f32) -> Opacity<Self> {
        Opacity::new(self, opacity)
    }

    /// Apply a Gaussian blur with the given radius (in points).
    ///
    /// Sub-pixel radii (`< 0.5`) are a no-op. The renderer caps the
    /// effective radius at `GroupEffect::MAX_BLUR_RADIUS`.
    #[inline]
    fn blur(self, radius: f32) -> Blur<Self> {
        Blur::new(self, radius)
    }

    /// Run a registered effect-flavor shader over this subtree.
    ///
    /// The renderer captures the wrapped content into a scratch texture
    /// and composites it back into the parent pass through the user
    /// fragment shader. `shader_id` must have been registered with
    /// [`ShaderFlavor::Effect`](crate::render::ShaderFlavor::Effect);
    /// pass new `uniforms` values across rebuilds to drive per-frame
    /// parameter updates.
    ///
    /// Mirrors Flutter's `ShaderMask` and SwiftUI's `colorEffect`.
    #[inline]
    fn shader_effect(
        self,
        shader_id: crate::render::ShaderId,
        uniforms: crate::render::ShaderUniforms,
    ) -> ShaderEffect<Self> {
        ShaderEffect::new(self, shader_id, uniforms)
    }

    /// Run a registered effect-flavor shader over this subtree, with
    /// per-frame uniforms produced by a closure that can sample layout
    /// size and animation values.
    ///
    /// The `configure` closure receives a [`ShaderEffectRegistrar`] for
    /// registering animations; each registered animation produces an
    /// [`AnimationHandle`] that can be sampled inside the returned
    /// uniforms closure via [`UniformContext::animation_value`]. The
    /// element observes every registered animation on mount and runs
    /// the closure each render to materialize fresh uniforms — animated
    /// shaders don't need an upstream `AnimatedBuilder` to drive the
    /// rebuild.
    ///
    /// Use this when the shader's uniforms depend on animation values
    /// or layout size; the static [`shader_effect`](Self::shader_effect)
    /// modifier remains the simpler path for fixed-value uniforms.
    #[inline]
    fn shader_effect_dynamic<Configure, F>(
        self,
        shader_id: crate::render::ShaderId,
        configure: Configure,
    ) -> crate::composites::DynamicShaderEffect<Self>
    where
        Configure: FnOnce(&mut crate::composites::ShaderEffectRegistrar) -> F,
        F: Fn(&crate::composites::UniformContext<'_>) -> crate::render::ShaderUniforms
            + Send
            + Sync
            + 'static,
    {
        crate::composites::DynamicShaderEffect::new(self, shader_id, configure)
    }

    /// Flatten this view's subtree into an offscreen scratch texture
    /// before compositing back into the parent.
    ///
    /// Mirrors SwiftUI `.compositingGroup()`. Useful when an outer
    /// modifier (e.g. `.opacity(0.5)`) should affect the composed image
    /// rather than each child independently — without the group, two
    /// overlapping rectangles inside a 50% opacity wrapper produce
    /// visible double-blending at the overlap.
    #[inline]
    fn compositing_group(self) -> CompositingGroup<Self> {
        CompositingGroup::new(self)
    }

    /// Cache this view's primitive output across frames.
    ///
    /// Mirrors Flutter's [`RepaintBoundary`][flutter] widget. The wrapped
    /// subtree's emitted primitives are captured on first render and
    /// replayed verbatim on subsequent renders as long as the boundary's
    /// `DirtyFlags` stay clean (no rebuild, no layout change, no paint
    /// invalidation). Sibling views that re-render every frame (e.g. a
    /// pointer-driven crosshair overlay) do *not* invalidate the
    /// boundary's cache.
    ///
    /// Use this for expensive static subtrees adjacent to high-frequency
    /// repaint sources: chart base layer alongside a crosshair, dashboard
    /// chrome alongside a live ticker, etc.
    ///
    /// [flutter]: https://api.flutter.dev/flutter/widgets/RepaintBoundary-class.html
    #[inline]
    fn repaint_boundary(self) -> RepaintBoundary<Self> {
        RepaintBoundary::new(self)
    }

    /// Mask this view by the alpha channel of `mask`.
    ///
    /// Mirrors SwiftUI `.mask(_:)` and CSS `mask:`. Hit-testing is
    /// unaffected — the mask is a visual filter only. The mask view
    /// is laid out at the same proposal as the content.
    ///
    /// v1 renderer note: the multiply-by-alpha shader lands in a
    /// follow-up renderer phase; until then, the renderer falls back
    /// to rendering the content unmasked (with a debug trace).
    #[inline]
    fn mask<MaskView: View>(self, mask: MaskView) -> Mask<Self, MaskView> {
        Mask::new(self, mask)
    }

    /// Flatten this view's subtree into an offscreen scratch texture
    /// and tag the output with a stable structural hash so identical
    /// subtrees can be served from a renderer-side cache without
    /// re-rasterization.
    ///
    /// Mirrors SwiftUI `.drawingGroup()`. Use this for expensive,
    /// largely-static subtrees (icon-heavy chrome, gradients,
    /// complex paths) that change rarely but render every frame.
    /// v1 falls back to the same path as `.compositing_group()` —
    /// the hash is recorded on the primitive so the future LRU
    /// scratch-texture cache can short-circuit re-rasterization
    /// without any modifier-side changes.
    #[inline]
    fn drawing_group(self) -> DrawingGroup<Self> {
        DrawingGroup::new(self)
    }

    /// Apply a [`Shadow`] to this view.
    ///
    /// V1 uses a specialized fast path: when the wrapped subtree renders
    /// to a single `Rect`, `Circle`/`Ellipse`, or `Text` primitive, the
    /// shadow is emitted via the corresponding existing renderer path. For
    /// composite subtrees the shadow is suppressed in v1 (with a debug
    /// trace); the FBO-backed v2 fallback ships in Phase 6.
    #[inline]
    fn shadow(self, shadow: Shadow) -> Shadowed<Self> {
        Shadowed::new(self, shadow)
    }

    /// Cascade a foreground color into descendants.
    ///
    /// Inherited by `TextView` (text color) and `SymbolView` (monochrome
    /// fill, when `.tint` is not set). Explicit colors set on the leaf
    /// primitive still win.
    #[inline]
    fn foreground_color(self, color: Color) -> StylingScope<Self, ForegroundColor> {
        StylingScope::new(self, ForegroundColor(color))
    }

    /// Cascade a tint color into descendant icons / symbols.
    ///
    /// Distinct from [`Self::foreground_color`] so a control can leave its
    /// text inherited while tinting its icons.
    #[inline]
    fn tint(self, color: Color) -> StylingScope<Self, Tint> {
        StylingScope::new(self, Tint(color))
    }

    /// Cascade a fully-specified font into descendants. Use the per-atom
    /// modifiers ([`Self::font_family`], [`Self::font_size`],
    /// [`Self::font_weight`], [`Self::italic`]) for sparse overrides.
    #[inline]
    fn font(self, spec: EnvFont) -> FontScope<Self> {
        FontScope::new(self, spec)
    }

    /// Cascade a font family into descendants. Other font atoms inherit
    /// independently.
    #[inline]
    fn font_family(self, family: impl Into<String>) -> FontScope<Self> {
        FontScope::new(self, EnvFont::family_only(family))
    }

    /// Cascade a font size into descendants. Other font atoms inherit
    /// independently.
    #[inline]
    fn font_size(self, size: f32) -> FontScope<Self> {
        FontScope::new(self, EnvFont::size_only(size))
    }

    /// Cascade a font weight into descendants. Other font atoms inherit
    /// independently.
    #[inline]
    fn font_weight(self, weight: FontWeight) -> FontScope<Self> {
        FontScope::new(self, EnvFont::weight_only(weight))
    }

    /// Cascade an italic flag into descendants. Other font atoms inherit
    /// independently.
    #[inline]
    fn italic(self, italic: bool) -> FontScope<Self> {
        FontScope::new(self, EnvFont::italic_only(italic))
    }

    /// Cap the number of lines `TextView`s in this subtree may wrap onto.
    /// `0` means unlimited (the default). Explicit `.max_lines` on the
    /// leaf wins.
    #[inline]
    fn line_limit(self, limit: u32) -> StylingScope<Self, LineLimit> {
        StylingScope::new(self, LineLimit(limit))
    }

    /// Cascade a truncation mode for text overflow. Explicit
    /// `.overflow` on the leaf wins.
    #[inline]
    fn truncation_mode(self, mode: TextOverflow) -> StylingScope<Self, TruncationMode> {
        StylingScope::new(self, TruncationMode(mode))
    }

    /// Allow `TextView`s in this subtree to shrink down to `factor` of
    /// their natural size in order to fit a single-line bound. `1.0`
    /// disables shrinking.
    ///
    /// The current implementation does a two-step scan (full size first,
    /// then `factor * font_size` if the natural width exceeds the
    /// proposal). Bounded binary search can be added later if real
    /// usage shows the need.
    #[inline]
    fn minimum_scale_factor(self, factor: f32) -> StylingScope<Self, MinimumScaleFactor> {
        StylingScope::new(self, MinimumScaleFactor(factor))
    }

    /// Cascade a [`ControlSize`] rung into this subtree. Every themed
    /// control under this view picks `Mini`/`Small`/`Regular`/`Large`
    /// font + padding + min sizing from the rung token table, unless the
    /// control's own style explicitly overrides those fields.
    ///
    /// Mirrors SwiftUI's `.controlSize(...)` modifier.
    #[inline]
    fn control_size(self, size: ControlSize) -> StylingScope<Self, ControlSize> {
        StylingScope::new(self, size)
    }

    /// Cascade a [`Density`] preference into this subtree. `Compact`
    /// shifts every control's effective `ControlSize` down one rung
    /// (with `Mini` as the floor). Useful for information-dense
    /// surfaces — flip it once at a layer root rather than overriding
    /// per-control sizing.
    ///
    /// Mirrors Material 3's density tokens.
    #[inline]
    fn control_density(self, density: Density) -> StylingScope<Self, Density> {
        StylingScope::new(self, density)
    }

    /// Add a background view behind this view.
    ///
    /// The background fills the full bounds, while this view (the content) is
    /// centered within those bounds by default. This is useful for creating
    /// full-width colored bars with centered text.
    ///
    /// # Example
    ///
    /// ```ignore
    /// // Simple background matching content size
    /// TextView::new("Hello")
    ///     .background(RectView::new().fill(Color::BLUE))
    ///
    /// // Full-width bar with centered text
    /// TextView::new("Centered")
    ///     .background(RectView::new().fill(Color::BLUE))
    ///     .fill_width()
    /// ```
    #[inline]
    fn background<B: View>(self, background: B) -> Background<Self, B> {
        Background::new(self, background)
    }

    /// Add an overlay view on top of this view.
    ///
    /// The overlay is positioned within this view's bounds according to alignment.
    ///
    /// # Example
    ///
    /// ```ignore
    /// RectView::new()
    ///     .fill(Color::BLUE)
    ///     .size(100.0, 100.0)
    ///     .overlay(TextView::new("Label"))
    /// ```
    #[inline]
    fn overlay<O: View>(self, overlay: O) -> Overlay<Self, O> {
        Overlay::new(self, overlay)
    }

    /// Clip this view's rendering to its laid-out bounds.
    ///
    /// Layout is a passthrough — the wrapper reports the child's natural
    /// size — so combine `.clipped()` with `.frame_*()` / `.max_width()` /
    /// `.max_height()` (or any parent that hands down a bounded proposal)
    /// to actually produce a rect that the child can overflow visually.
    /// Without that bound the wrapper clips to the child's own size and
    /// the modifier is a no-op.
    ///
    /// Use this when you want clipping but not the scrollbars or scroll
    /// affordance that come with `ScrollView`.
    ///
    /// # Example
    ///
    /// ```ignore
    /// huge_content
    ///     .max_height(120.0)   // bounds the reported size
    ///     .clipped()           // bounds the rendering
    /// ```
    #[inline]
    fn clipped(self) -> Clipped<Self> {
        Clipped::new(self)
    }

    /// Add a tooltip that shows on hover.
    ///
    /// This is the text convenience API. Use [`Self::tooltip_view`] when the
    /// tooltip should render arbitrary KUI content.
    ///
    /// # Example
    ///
    /// ```ignore
    /// Button::text("Help").tooltip("Click for more information")
    /// ```
    #[inline]
    fn tooltip(self, text: impl Into<String>) -> Tooltip<Self> {
        Tooltip::new(self, text)
    }

    /// Add a tooltip with arbitrary KUI view content.
    ///
    /// # Example
    ///
    /// ```ignore
    /// Button::text("AAPL").tooltip_view(|| {
    ///     VStack::new((
    ///         TextView::new("Apple Inc.").bold(),
    ///         TextView::new("Last: 184.20"),
    ///     ))
    /// })
    /// ```
    #[inline]
    fn tooltip_view<F, T>(self, content: F) -> Tooltip<Self>
    where
        F: Fn() -> T + Send + Sync + 'static,
        T: View + 'static,
    {
        Tooltip::new_view(self, content)
    }

    /// Add a popup that shows when triggered.
    ///
    /// # Arguments
    ///
    /// * `is_shown` - Whether the popup is currently visible
    /// * `content` - The content to show in the popup
    ///
    /// # Example
    ///
    /// ```ignore
    /// Button::text("Menu").with_popup(show_menu, || {
    ///     VStack::new((
    ///         Button::text("Option 1"),
    ///         Button::text("Option 2"),
    ///     ))
    /// })
    /// ```
    #[inline]
    fn with_popup<F, C>(self, is_shown: bool, content: F) -> Popup<Self>
    where
        F: Fn() -> C + Send + Sync + 'static,
        C: View + 'static,
    {
        Popup::new(self, is_shown, content)
    }

    /// Add a declarative modal overlay.
    ///
    /// # Arguments
    ///
    /// * `is_shown` - Whether the modal should be shown.
    /// * `content` - Factory that builds modal content when needed.
    ///
    /// # Example
    ///
    /// ```ignore
    /// Empty.with_modal(true, || {
    ///     RectView::new().size(320.0, 200.0)
    /// })
    /// ```
    #[inline]
    fn with_modal<F, M>(self, is_shown: bool, content: F) -> Modal<Self>
    where
        F: Fn() -> M + Send + Sync + 'static,
        M: View + 'static,
    {
        Modal::new(self, is_shown, content)
    }

    /// Add a declarative modal overlay with a custom scrim (backdrop dim)
    /// color.
    ///
    /// Like [`Self::with_modal`], but lets the caller override the
    /// backdrop dim color (defaults to ~40% black). The `scrim` is
    /// ignored if the modal's backdrop is later disabled.
    ///
    /// # Arguments
    ///
    /// * `is_shown` - Whether the modal should be shown.
    /// * `scrim` - The scrim (backdrop dim) color.
    /// * `content` - Factory that builds modal content when needed.
    #[inline]
    fn with_modal_scrim<F, M>(self, is_shown: bool, scrim: Color, content: F) -> Modal<Self>
    where
        F: Fn() -> M + Send + Sync + 'static,
        M: View + 'static,
    {
        self.with_modal(is_shown, content).scrim(scrim)
    }

    /// Declare a stack of overlay routes alongside this view.
    ///
    /// Where [`Self::with_popup`] / [`Self::with_modal`] each declare a
    /// single overlay, `overlay_stack` lets one view declare any number
    /// of routes in one place using the full
    /// [`OverlayRoute`](crate::overlay::OverlayRoute) vocabulary
    /// (barriers, focus scopes, focus regions, pop-intercept, …).
    ///
    /// The builder closure runs on every overlay-collection pass.
    /// Push routes conditionally — routes that appear/disappear across
    /// rebuilds are mounted/dismissed accordingly. Each route is
    /// identified by a stable, caller-chosen `u64` key passed to
    /// [`OverlayStackBuilder::push`]; this preserves the route's
    /// identity across rebuilds even when sibling routes come and go.
    ///
    /// # Example
    ///
    /// ```ignore
    /// use kui::overlay::{OverlayRoute, Placement};
    ///
    /// const MODAL_KEY: u64 = 0;
    /// const DROPDOWN_KEY: u64 = 1;
    ///
    /// view.overlay_stack(move |b| {
    ///     if state.show_modal {
    ///         b.push(MODAL_KEY, OverlayRoute::modal(modal_factory.clone()));
    ///     }
    ///     if state.show_dropdown {
    ///         b.push(
    ///             DROPDOWN_KEY,
    ///             OverlayRoute::popup(anchor, Placement::BottomStart, factory.clone())
    ///                 .focus_region_of(field_id),
    ///         );
    ///     }
    /// })
    /// ```
    #[inline]
    fn overlay_stack<F>(self, builder: F) -> crate::overlay::OverlayStack<Self>
    where
        F: Fn(&mut crate::overlay::OverlayStackBuilder) + Send + Sync + 'static,
    {
        crate::overlay::OverlayStack::new(self, builder)
    }

    /// Show a binding-driven alert modal with a structured title /
    /// message / actions layout. Mirrors SwiftUI `.alert(_:isPresented:)`.
    ///
    /// Dismissal — Esc, backdrop click, or any action being tapped —
    /// writes `false` back into `is_presented`.
    #[inline]
    fn alert(
        self,
        is_presented: Binding<bool>,
        title: impl Into<String>,
        message: Option<String>,
        actions: Vec<AlertAction>,
    ) -> Modal<Self> {
        alert_modal(self, is_presented, title, message, actions)
    }

    /// Show a binding-driven confirmation dialog. Same shape as
    /// [`Self::alert`] but the destructive action is rendered in red.
    /// Mirrors SwiftUI `.confirmationDialog(_:isPresented:)`.
    #[inline]
    fn confirmation_dialog(
        self,
        is_presented: Binding<bool>,
        title: impl Into<String>,
        message: Option<String>,
        actions: Vec<AlertAction>,
    ) -> Modal<Self> {
        confirmation_dialog_modal(self, is_presented, title, message, actions)
    }

    /// Show a binding-driven sheet modal. Mirrors SwiftUI
    /// `.sheet(isPresented:)`.
    ///
    /// `content` is invoked to build the sheet's view tree when the
    /// modal becomes visible.
    #[inline]
    fn sheet<F, V>(self, is_presented: Binding<bool>, content: F) -> Modal<Self>
    where
        F: Fn() -> V + Send + Sync + 'static,
        V: View + 'static,
    {
        sheet_modal(self, is_presented, content)
    }

    /// Show a binding-driven popover anchored to this view. Mirrors
    /// SwiftUI `.popover(isPresented:)`.
    #[inline]
    fn popover<F, V>(
        self,
        is_presented: Binding<bool>,
        placement: Placement,
        content: F,
    ) -> Popup<Self>
    where
        F: Fn() -> V + Send + Sync + 'static,
        V: View + 'static,
    {
        popover(self, is_presented, placement, content)
    }
}

impl<V: View + Sized> VisualModifiers for V {}
