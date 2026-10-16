//! `Button<C>` builder view and `ButtonElement` backing element.

use std::sync::Arc;

use parking_lot::Mutex;

use crate::accessibility::{
    AccessibilityAction, AccessibilityNode, AccessibilityRole, AccessibilityState,
};
use crate::component::primitives::{TextElement, TextView};
use crate::component::retained::RetainedRemovals;
use crate::component::{
    Accessible, AnyView, BuildContext, CommandContext, CommandProvider, DirtyFlags, Element,
    EventContext, EventHandler, EventOutcome, Focusable, InputEvent, Lifecycle, View,
};
use crate::environment::{Environment, KuiControlTheme};
use crate::gesture::PointerId;
use crate::input::{Command, CursorStyle, Key, KeyboardEvent, MouseButton, NamedKey};
use crate::interaction::{ElementId, FocusBehavior, PointerSession};
use crate::layout::{
    Axis, BoxConstraints, CornerRadii, EdgeInsets, LayoutCtx, Point, Rect, Size, SizeConstraint,
    Transform2D,
};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::{BoxStyle, RenderContext};
use crate::state::Binding;

use super::helpers::{button_content_style, control_content_environment};
use super::interaction::ButtonPressHandler;
use super::label::LabelElement;
use super::{ButtonAxisSizing, ButtonShape, ButtonStyle, ElementBox};
use crate::component::interactive::InteractionBindings;

/// Hash a [`ButtonStyle`] into the supplied hasher.
///
/// Bypasses `Hash`/`Eq` derivation (which `ButtonStyle` can't have due to
/// `f32` fields) by hashing the bit representation of each scalar. Used
/// by the per-element content-environment cache to detect style changes
/// without storing a deep snapshot of the previous style.
fn hash_button_style<H: std::hash::Hasher>(style: &ButtonStyle, h: &mut H) {
    use std::hash::Hash;

    // Color: hash the underlying u32.
    let color_bits = |c: crate::style::Color| -> u32 { c.to_rgba_u32() };
    h.write_u32(color_bits(style.background));
    h.write_u32(color_bits(style.background_hovered));
    h.write_u32(color_bits(style.background_pressed));
    h.write_u32(color_bits(style.text_color));
    // NOTE: `text_color_hovered` is deliberately NOT hashed here. This is the
    // content-environment cache key, and the child env (`button_content_style`
    // / `ControlContentStyle`) is built from `text_color` + `font_size` only.
    // Hashing the hover ink would force spurious child rebuilds on changes that
    // produce no env difference. Hover recolor is applied at render time via
    // `override_content_color_from`, which reads the live hover state directly.

    // Stroke: cover every field so caller-visible changes invalidate
    // the cache. `LineCap` and `LineJoin` are small unit-like enums; we
    // discriminate them by `match` arm to avoid relying on a derived
    // `Hash` impl that the upstream `Stroke` API might not carry.
    use crate::style::{LineCap, LineJoin, Stroke};
    let hash_stroke = |h: &mut H, s: Stroke| {
        h.write_u32(color_bits(s.color));
        h.write_u32(s.width.to_bits());
        h.write_u8(match s.line_cap {
            LineCap::Butt => 0,
            LineCap::Round => 1,
            LineCap::Square => 2,
        });
        h.write_u8(match s.line_join {
            LineJoin::Miter => 0,
            LineJoin::MiterClip => 1,
            LineJoin::Round => 2,
            LineJoin::Bevel => 3,
        });
        h.write_u32(s.miter_limit.to_bits());
    };
    hash_stroke(h, style.focus_ring);
    h.write_u32(style.focus_ring_offset.to_bits());

    let hash_shadow = |h: &mut H, shadow: &crate::style::Shadow| {
        h.write_u32(color_bits(shadow.color));
        h.write_u32(shadow.offset_x.to_bits());
        h.write_u32(shadow.offset_y.to_bits());
        h.write_u32(shadow.blur_radius.to_bits());
        h.write_u32(shadow.spread_radius.to_bits());
        h.write_u8(u8::from(shadow.inset));
    };
    h.write_usize(style.resting_shadows.len());
    for shadow in &style.resting_shadows {
        hash_shadow(h, shadow);
    }

    h.write_usize(style.focus_shadows.len());
    for shadow in &style.focus_shadows {
        // `Shadow` is `PartialEq` so its fields are well-defined; hash
        // every caller-visible field to keep the cache key conservative.
        hash_shadow(h, shadow);
    }
    match style.focus_keyline {
        Some(s) => {
            h.write_u8(1);
            hash_stroke(h, s);
        }
        None => h.write_u8(0),
    }
    h.write_u32(style.corner_radius.to_bits());
    match style.shape {
        ButtonShape::Rounded => h.write_u8(0),
        ButtonShape::Capsule => h.write_u8(1),
        ButtonShape::Rectangle => h.write_u8(2),
        ButtonShape::CustomRadii(r) => {
            h.write_u8(3);
            h.write_u32(r.top_left.to_bits());
            h.write_u32(r.top_right.to_bits());
            h.write_u32(r.bottom_right.to_bits());
            h.write_u32(r.bottom_left.to_bits());
        }
    }
    let EdgeInsets {
        top,
        right,
        bottom,
        left,
    } = style.padding;
    h.write_u32(top.to_bits());
    h.write_u32(right.to_bits());
    h.write_u32(bottom.to_bits());
    h.write_u32(left.to_bits());
    h.write_u32(style.min_size.width.to_bits());
    h.write_u32(style.min_size.height.to_bits());
    h.write_u32(style.font_size.to_bits());
    let sizing_tag = |s: ButtonAxisSizing| -> (u8, u32) {
        match s {
            ButtonAxisSizing::Content => (0, 0),
            ButtonAxisSizing::FillParent => (1, 0),
            ButtonAxisSizing::Fixed(v) => (2, v.to_bits()),
        }
    };
    let (wt, wv) = sizing_tag(style.width_sizing);
    h.write_u8(wt);
    h.write_u32(wv);
    let (ht, hv) = sizing_tag(style.height_sizing);
    h.write_u8(ht);
    h.write_u32(hv);
    // Hash the pointer-identity-free struct address sentinel to seal the
    // payload so `hash_button_style` cannot collide trivially with the
    // surrounding context. Cheap; just a constant.
    0xB0C5_u64.hash(h);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ButtonVariant {
    Default,
    Primary,
    Destructive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum ButtonCursor {
    #[default]
    Automatic,
    Inherit,
    Style(CursorStyle),
}

impl ButtonCursor {
    #[inline]
    fn resolve(self, disabled: bool) -> Option<CursorStyle> {
        match self {
            Self::Automatic => Some(if disabled {
                CursorStyle::NotAllowed
            } else {
                CursorStyle::Pointer
            }),
            Self::Inherit => None,
            Self::Style(cursor) => Some(cursor),
        }
    }
}

/// A button view.
pub struct Button<C: View = TextView> {
    /// The button content.
    content: C,
    /// Accessibility label for the semantic button node.
    pub(super) accessibility_label: Option<String>,
    /// Click callback.
    pub(super) on_click: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Button style.
    pub(super) style: ButtonStyle,
    /// Semantic style variant used when resolving themed defaults.
    variant: ButtonVariant,
    /// Whether the button is disabled.
    pub(super) disabled: bool,
    /// Cursor policy for this button's semantic hover region.
    cursor: ButtonCursor,
}

impl<C: View> Button<C> {
    /// Create a new button with arbitrary visual content.
    pub fn new(content: C) -> Self {
        Self {
            content,
            accessibility_label: None,
            on_click: None,
            style: ButtonStyle::default(),
            variant: ButtonVariant::Default,
            disabled: false,
            cursor: ButtonCursor::Automatic,
        }
    }

    /// Set the accessibility label for this semantic button.
    #[must_use]
    pub fn accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    /// Set the click handler.
    #[must_use]
    pub fn on_click<F: Fn() + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_click = Some(Arc::new(f));
        self
    }

    /// Set the button style.
    ///
    /// Fields the caller leaves at framework baseline (e.g. unchanged
    /// `min_size`, `padding`, `font_size`, `corner_radius`) inherit from
    /// the active `KuiControlTheme`. Only the fields the caller
    /// explicitly changes from baseline win over the theme. This is the
    /// same selective-override the framework uses for `.primary()` and
    /// `.destructive()` — there is no separate "explicit style bypass".
    #[must_use]
    pub fn style(mut self, style: ButtonStyle) -> Self {
        self.style = style;
        self
    }

    /// Set the control size preset directly on this button — bypasses any
    /// `Environment::control_size()` modifier above it. Most callers should
    /// prefer the modifier (`view.control_size(Small)`) for tree-wide
    /// density rather than per-button pinning.
    #[must_use]
    pub fn control_size(mut self, size: crate::environment::ControlSize) -> Self {
        self.style = self.style.control_size(size);
        self
    }

    /// Set the corner treatment.
    #[must_use]
    pub fn shape(mut self, shape: ButtonShape) -> Self {
        self.style = self.style.shape(shape);
        self
    }

    /// Expand width to parent proposal when constrained.
    #[must_use]
    pub fn fill_width(mut self) -> Self {
        self.style = self.style.fill_width();
        self
    }

    /// Expand height to parent proposal when constrained.
    #[must_use]
    pub fn fill_height(mut self) -> Self {
        self.style = self.style.fill_height();
        self
    }

    /// Expand both axes to parent proposals when constrained.
    #[must_use]
    pub fn fill(mut self) -> Self {
        self.style = self.style.fill();
        self
    }

    /// Force a fixed width.
    #[must_use]
    pub fn fixed_width(mut self, width: f32) -> Self {
        self.style = self.style.fixed_width(width);
        self
    }

    /// Force a fixed height.
    #[must_use]
    pub fn fixed_height(mut self, height: f32) -> Self {
        self.style = self.style.fixed_height(height);
        self
    }

    /// Force fixed width and height.
    #[must_use]
    pub fn fixed_size(mut self, width: f32, height: f32) -> Self {
        self.style = self.style.fixed_size(width, height);
        self
    }

    /// Make this a primary button.
    #[must_use]
    pub fn primary(mut self) -> Self {
        self.style = ButtonStyle::primary();
        self.variant = ButtonVariant::Primary;
        self
    }

    /// Make this a destructive button.
    #[must_use]
    pub fn destructive(mut self) -> Self {
        self.style = ButtonStyle::destructive();
        self.variant = ButtonVariant::Destructive;
        self
    }

    /// Disable the button.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Set the cursor shown while hovering this button.
    ///
    /// Buttons use a pointer cursor by default when enabled, and a not-allowed
    /// cursor when disabled. Use this to intentionally replace that behavior.
    #[must_use]
    pub fn cursor_style(mut self, cursor: CursorStyle) -> Self {
        self.cursor = ButtonCursor::Style(cursor);
        self
    }

    /// Opt out of the button's built-in cursor policy.
    ///
    /// The button will return `None` from cursor resolution, allowing an
    /// ancestor cursor or the default cursor to win.
    #[must_use]
    pub fn inherit_cursor(mut self) -> Self {
        self.cursor = ButtonCursor::Inherit;
        self
    }

    /// Restore the default button cursor policy.
    ///
    /// Enabled buttons resolve to [`CursorStyle::Pointer`]; disabled buttons
    /// resolve to [`CursorStyle::NotAllowed`].
    #[must_use]
    pub fn automatic_cursor(mut self) -> Self {
        self.cursor = ButtonCursor::Automatic;
        self
    }
}

impl Button<TextView> {
    /// Create a text button.
    pub fn text(label: impl Into<String>) -> Self {
        let label = label.into();
        Self::new(TextView::new(label.clone()).truncate()).accessibility_label(label)
    }
}

/// Button element.
pub struct ButtonElement {
    /// Unique element ID for interaction tracking.
    pub(super) id: ElementId,
    child: ElementBox,
    pub(super) child_bounds: [Rect; 1],
    child_size: Size,
    /// Padding actually applied to the content box, after collapsing under a
    /// tight frame. Equals `style.padding` whenever the frame has room for the
    /// child plus the declared padding; shrinks toward zero (per axis, ratio
    /// preserved) when an `Exact` frame is too tight to hold both. Recomputed
    /// by every `layout` pass and consumed by `layout_children`, so the content
    /// box always matches `layout`'s sizing.
    effective_padding: EdgeInsets,
    retained: RetainedRemovals,
    /// Accessibility label for the semantic button node.
    pub(super) accessibility_label: Option<String>,
    /// Click callback.
    on_click: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Button style.
    pub(super) style: ButtonStyle,
    /// Semantic style variant used when resolving themed defaults.
    variant: ButtonVariant,
    /// Whether the button is disabled.
    pub(super) disabled: bool,
    /// Cursor policy for this button's semantic hover region.
    cursor: ButtonCursor,
    /// Reactive binding for hover state (triggers rebuild on change).
    hovered: Binding<bool>,
    /// Reactive binding for pressed state (triggers rebuild on change).
    pub(super) pressed: Binding<bool>,
    /// Reactive binding for focus state (triggers rebuild on change).
    focused: Binding<bool>,
    /// Reactive binding for visible focus chrome.
    focus_visible: Binding<bool>,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
    /// Memoized child-content [`Environment`] keyed on `(style_hash,
    /// parent_env_fingerprint)`. `button_content_style` +
    /// `control_content_environment` are called on every render and layout
    /// pass; constructing the `Environment` allocates a fresh `Arc` parent
    /// snapshot, a `FxHashMap` of values, and one `Arc` per inserted
    /// value. dhat-heap attributed ~933 allocs/frame to this pair on the
    /// `chart_replay_spy_baseline` workload before this cache landed.
    /// When the resolved style and the inherited environment fingerprint
    /// are unchanged (the common steady-state case), this cache returns
    /// the same `Arc<Environment>` and the helpers allocate nothing.
    cached_env: Mutex<Option<(u64, Arc<Environment>)>>,
}

impl<C: View> View for Button<C> {
    type Element = ButtonElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let element_id = ElementId::new();
        let InteractionBindings {
            hovered: Some(hovered),
            pressed: Some(pressed),
            focused: Some(focused),
            focus_visible: Some(focus_visible),
            ..
        } = InteractionBindings::builder(ctx, element_id)
            .hovered()
            .pressed()
            .focused()
            .focus_visible()
            .build()
        else {
            unreachable!("requested slots are always populated by the builder")
        };
        let style_context = ctx.style_context();
        let style = self.resolve_style(ctx.control_theme(), &style_context);
        let content_style = button_content_style(&style);
        let env = control_content_environment(ctx.environment(), content_style);
        let child = ctx.with_environment(&env, |ctx| self.content.build_any(ctx));

        ButtonElement {
            id: element_id,
            child,
            child_bounds: [Rect::ZERO],
            child_size: Size::ZERO,
            effective_padding: style.padding,
            retained: RetainedRemovals::default(),
            accessibility_label: self.accessibility_label.clone(),
            on_click: self.on_click.clone(),
            style,
            variant: self.variant,
            disabled: self.disabled,
            cursor: self.cursor,
            hovered,
            pressed,
            focused,
            focus_visible,
            dirty: DirtyFlags::needs_rebuild(),
            cached_env: Mutex::new(None),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): style / config changes are
    /// content-level; the label subtree's outcome passes through. A
    /// content TYPE switch replaces the child (structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let style_context = ctx.style_context();
        let resolved_style = self.resolve_style(ctx.control_theme(), &style_context);
        // Swap in the resolved style before any helper call so
        // `content_environment` keys on the new style. The cache invalidates
        // implicitly via the hash mismatch — no explicit clear is needed.
        let style_changed = element.style != resolved_style;
        element.style = resolved_style;
        let env = element.content_environment(ctx.environment());
        let (child_outcome, matched) = ctx.with_environment(&env, |ctx| {
            Reconciler::reconcile_any_with_outcome(&self.content, element.child.as_mut(), ctx)
        });
        let child_outcome = if matched {
            child_outcome
        } else {
            let new_child =
                ctx.with_environment(&env, |ctx| Reconciler::build_settled(&self.content, ctx));
            let old = std::mem::replace(&mut element.child, new_child);
            element.retained.retain_or_unmount(
                old,
                element.child_bounds[0],
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            RebuildOutcome::StructureChanged
        };

        let became_disabled = !element.disabled && self.disabled;
        let own_changed = element.accessibility_label != self.accessibility_label
            || element.disabled != self.disabled
            || style_changed
            || element.variant != self.variant
            || element.cursor != self.cursor;

        element.accessibility_label = self.accessibility_label.clone();
        element.on_click = self.on_click.clone();
        element.variant = self.variant;
        element.disabled = self.disabled;
        element.cursor = self.cursor;
        if became_disabled {
            // Becoming disabled cancels any in-flight press/hover. The
            // disabled-guard in `on_event` short-circuits subsequent
            // MouseButton events, so cleanup must happen here rather than
            // wait for a later release that will be ignored.
            element.pressed.set(false);
            element.hovered.set(false);
        }
        element.dirty.clear_rebuild();

        let own = if own_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}

impl<C: View> Button<C> {
    fn resolve_style(
        &self,
        control_theme: Option<&Arc<dyn KuiControlTheme>>,
        style_context: &crate::responsive::StyleContext,
    ) -> ButtonStyle {
        let themed = control_theme.map(|theme| match self.variant {
            ButtonVariant::Default => theme.button_with_context(style_context),
            ButtonVariant::Primary => theme.primary_button_with_context(style_context),
            ButtonVariant::Destructive => theme.destructive_button_with_context(style_context),
        });

        let mut resolved = themed.unwrap_or_else(|| match self.variant {
            ButtonVariant::Default => ButtonStyle::default(),
            ButtonVariant::Primary => ButtonStyle::primary(),
            ButtonVariant::Destructive => ButtonStyle::destructive(),
        });

        let baseline = match self.variant {
            ButtonVariant::Default => ButtonStyle::default(),
            ButtonVariant::Primary => ButtonStyle::primary(),
            ButtonVariant::Destructive => ButtonStyle::destructive(),
        };
        // Selective override: any field the caller explicitly changed
        // (i.e. differs from `ButtonStyle::default()`) wins over the
        // theme. Untouched fields stay at theme's value. This is the
        // single resolution path for `.style()`, `.primary()`, and
        // `.destructive()`; there is no separate "explicit bypass".
        if self.style.background != baseline.background {
            resolved.background = self.style.background;
        }
        if self.style.background_hovered != baseline.background_hovered {
            resolved.background_hovered = self.style.background_hovered;
        }
        if self.style.background_pressed != baseline.background_pressed {
            resolved.background_pressed = self.style.background_pressed;
        }
        if self.style.text_color != baseline.text_color {
            resolved.text_color = self.style.text_color;
        }
        if self.style.text_color_hovered != baseline.text_color_hovered {
            resolved.text_color_hovered = self.style.text_color_hovered;
        }
        if self.style.corner_radius != baseline.corner_radius {
            resolved.corner_radius = self.style.corner_radius;
        }
        if self.style.shape != baseline.shape {
            resolved.shape = self.style.shape;
        }
        if self.style.padding != baseline.padding {
            resolved.padding = self.style.padding;
        }
        if self.style.min_size != baseline.min_size {
            resolved.min_size = self.style.min_size;
        }
        if self.style.font_size != baseline.font_size {
            resolved.font_size = self.style.font_size;
        }
        if self.style.width_sizing != baseline.width_sizing {
            resolved.width_sizing = self.style.width_sizing;
        }
        if self.style.height_sizing != baseline.height_sizing {
            resolved.height_sizing = self.style.height_sizing;
        }
        if self.style.focus_ring != baseline.focus_ring {
            resolved.focus_ring = self.style.focus_ring;
        }
        if self.style.focus_ring_offset != baseline.focus_ring_offset {
            resolved.focus_ring_offset = self.style.focus_ring_offset;
        }
        if self.style.resting_shadows != baseline.resting_shadows {
            resolved
                .resting_shadows
                .clone_from(&self.style.resting_shadows);
        }
        if self.style.focus_shadows != baseline.focus_shadows {
            resolved.focus_shadows.clone_from(&self.style.focus_shadows);
        }
        if self.style.focus_keyline != baseline.focus_keyline {
            resolved.focus_keyline = self.style.focus_keyline;
        }
        if self.style.border != baseline.border {
            resolved.border = self.style.border;
        }
        if self.style.border_hovered != baseline.border_hovered {
            resolved.border_hovered = self.style.border_hovered;
        }
        if self.style.border_pressed != baseline.border_pressed {
            resolved.border_pressed = self.style.border_pressed;
        }

        resolved
    }
}

impl ButtonElement {
    /// Resolve the child-content `Environment` for this button, reusing
    /// the cached `Arc` when neither the resolved [`ButtonStyle`] nor the
    /// parent environment's content fingerprint has changed.
    ///
    /// On a steady-state replay frame neither input changes between
    /// frames, so this returns the same `Arc<Environment>` every call —
    /// driving the per-call allocation cost down to zero. On the
    /// invalidation path (theme switch, style mutation, env override) the
    /// cache rebuilds once, then stays hot until the next invalidation.
    pub(super) fn content_environment(&self, parent_env: &Environment) -> Arc<Environment> {
        let key = Self::content_env_cache_key(&self.style, parent_env);
        let mut cache = self.cached_env.lock();
        if let Some((cached_key, ref env)) = *cache
            && cached_key == key
        {
            return Arc::clone(env);
        }
        let content_style = button_content_style(&self.style);
        let env = Arc::new(control_content_environment(parent_env, content_style));
        *cache = Some((key, Arc::clone(&env)));
        env
    }

    /// The hovered content ink to apply at render, if any.
    ///
    /// Returns `Some(color)` only when the pointer is over the button, the
    /// style sets a distinct `text_color_hovered`, and the button is neither
    /// pressed nor disabled (those states keep the resting ink). `None` means
    /// "leave the child's resting color untouched".
    fn hovered_ink(&self, is_hovered: bool, is_pressed: bool) -> Option<crate::style::Color> {
        if !is_hovered || is_pressed || self.disabled {
            return None;
        }
        self.style
            .text_color_hovered
            .filter(|&c| c != self.style.text_color)
    }

    /// Compute the cache key for [`Self::content_environment`].
    ///
    /// Combines a content hash of the resolved [`ButtonStyle`] with the
    /// parent environment's content fingerprint. The style hash uses
    /// `to_bits()` for `f32` fields so it is stable across runs and free
    /// of floating-point equality pitfalls; the env fingerprint uses
    /// `Arc::as_ptr` identity, which is content-stable across kui's
    /// `clone_from`/`Arc::clone` environment plumbing.
    fn content_env_cache_key(style: &ButtonStyle, parent_env: &Environment) -> u64 {
        use rustc_hash::FxHasher;
        use std::hash::{Hash, Hasher};

        let mut h = FxHasher::default();
        hash_button_style(style, &mut h);
        parent_env.content_fingerprint().hash(&mut h);
        h.finish()
    }

    fn resolve_axis_size(
        sizing: ButtonAxisSizing,
        intrinsic: f32,
        constraint: SizeConstraint,
    ) -> f32 {
        // `Content` and `Fixed` carry the user's intrinsic-or-declared size.
        // A parent `Exact` proposal must not stretch a button beyond that —
        // matching how Web buttons, SwiftUI buttons, and Flutter
        // ElevatedButton size themselves intrinsically and let the parent
        // align them within its slot. Only `FillParent` opts into consuming
        // the parent's full extent. We still clamp downward against
        // `AtMost`/`Exact` so an over-large declared size cannot overflow.
        match sizing {
            ButtonAxisSizing::Content => match constraint {
                SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => intrinsic.min(v),
                SizeConstraint::Unconstrained => intrinsic,
            },
            ButtonAxisSizing::Fixed(value) => match constraint {
                SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => value.min(v),
                SizeConstraint::Unconstrained => value,
            },
            ButtonAxisSizing::FillParent => constraint.max_value().unwrap_or(intrinsic),
        }
    }

    fn focus_bounds_and_radii(
        bounds: Rect,
        corner_radii: CornerRadii,
        offset: f32,
    ) -> (Rect, CornerRadii) {
        let focus_bounds = bounds.outset(EdgeInsets::all(offset));
        let focus_radii = CornerRadii {
            top_left: corner_radii.top_left + offset,
            top_right: corner_radii.top_right + offset,
            bottom_right: corner_radii.bottom_right + offset,
            bottom_left: corner_radii.bottom_left + offset,
        };
        (focus_bounds, focus_radii)
    }

    /// Draw the resting shadow stack behind the button background.
    ///
    /// Mirrors how [`Self::render_focus_chrome`] emits `focus_shadows`, but on
    /// the button's own bounds/radii and with no focus gate — these render
    /// every frame as an ambient glow. Call before the background fill so the
    /// shadows sit behind it.
    fn render_resting_shadows(
        &self,
        ctx: &mut RenderContext,
        bounds: Rect,
        corner_radii: CornerRadii,
    ) {
        if self.style.resting_shadows.is_empty() {
            return;
        }
        ctx.draw_rect(
            bounds,
            &BoxStyle::new()
                .corner_radii(corner_radii)
                .shadows(self.style.resting_shadows.clone()),
        );
    }

    fn render_focus_chrome(
        &self,
        ctx: &mut RenderContext,
        bounds: Rect,
        corner_radii: CornerRadii,
    ) {
        let (focus_bounds, focus_radii) =
            Self::focus_bounds_and_radii(bounds, corner_radii, self.style.focus_ring_offset);

        if !self.style.focus_shadows.is_empty() {
            ctx.draw_rect(
                focus_bounds,
                &BoxStyle::new()
                    .corner_radii(focus_radii)
                    .shadows(self.style.focus_shadows.clone()),
            );
        }

        if !self.style.focus_ring.is_none() {
            ctx.draw_rect(
                focus_bounds,
                &BoxStyle::new()
                    .stroke(self.style.focus_ring)
                    .corner_radii(focus_radii),
            );
        }
    }

    /// Check if the button is currently hovered.
    #[inline]
    pub fn is_hovered(&self) -> bool {
        self.hovered.try_get().unwrap_or(false)
    }

    /// Check if the button is currently pressed.
    #[inline]
    pub fn is_pressed(&self) -> bool {
        self.pressed.try_get().unwrap_or(false)
    }

    /// Check if the button is currently focused.
    #[inline]
    pub fn is_focused(&self) -> bool {
        self.focused.try_get().unwrap_or(false)
    }

    /// Check if the button should draw visible focus chrome.
    #[inline]
    pub fn is_focus_visible(&self) -> bool {
        self.focus_visible.try_get().unwrap_or(false)
    }

    fn activate_from_keyboard(&self, event: &KeyboardEvent) -> EventOutcome {
        if !self.is_focused() {
            return EventOutcome::ignored();
        }

        let KeyboardEvent::Pressed {
            key,
            repeat,
            modifiers,
            ..
        } = event
        else {
            return EventOutcome::ignored();
        };

        if *repeat || !modifiers.is_empty() {
            return EventOutcome::ignored();
        }

        if matches!(key, Key::Named(NamedKey::Enter | NamedKey::Space)) {
            return self.activate();
        }

        EventOutcome::ignored()
    }

    fn activate(&self) -> EventOutcome {
        if self.disabled {
            return EventOutcome::ignored();
        }
        if let Some(ref on_click) = self.on_click {
            on_click();
        }
        EventOutcome::handled()
    }

    fn child_uses_full_content_bounds(&self) -> bool {
        self.child.as_any().is::<TextElement>() || self.child.as_any().is::<LabelElement>()
    }

    /// Apply the release half of a press session: clear pressed, and
    /// fire `on_click` if the pointer is still inside `bounds` and the
    /// button is enabled.
    pub(super) fn handle_press_release(&mut self, cursor: Point, bounds: Rect) {
        self.pressed.set(false);
        if self.disabled || !bounds.contains(cursor) {
            return;
        }
        if let Some(ref on_click) = self.on_click {
            on_click();
        }
    }
}

/// Per-axis child proposal. An `Exact` axis with an **intrinsically-sized**
/// child (one that does not want to fill the axis) is passed through at full
/// size so the child reports its true natural size — enabling padding to
/// collapse under a tight frame instead of clipping the label. A **fill**
/// child (e.g. a `.flex(..)`/`fill_width` row), or any `AtMost`/`Unconstrained`
/// axis, is shrunk by the declared padding so the child fills (or wraps within)
/// the content area and the full declared padding is preserved — matching the
/// long-standing behavior. Without the fill gate, a fill child would expand to
/// the whole `Exact` frame and collapse the padding to zero.
fn child_axis_constraint(
    axis: SizeConstraint,
    declared_pad: f32,
    child_wants_fill: bool,
) -> SizeConstraint {
    match axis {
        // layout-v2: an intrinsically-sized (non-fill) child on a tight `Exact`
        // axis is proposed LOOSE (`AtMost(n)`), not tight `Exact(n)`. The old
        // two-phase `measure` treated `Exact` as a hint and returned the child's
        // natural size; the single-pass model treats `Exact` as binding, which
        // would force the label/icon to the full frame and defeat the
        // padding-collapse (and trip the owner's `constrain` invariant for a
        // smaller child). `AtMost(n)` lets the child report its natural size up
        // to the frame, which `effective_axis_padding` then uses to yield
        // padding under a tight frame. A fill child still gets the shrunk
        // content slot below.
        SizeConstraint::Exact(n) if !child_wants_fill => SizeConstraint::AtMost(n),
        SizeConstraint::Exact(n) => SizeConstraint::Exact((n - declared_pad).max(0.0)),
        SizeConstraint::AtMost(n) => SizeConstraint::AtMost((n - declared_pad).max(0.0)),
        SizeConstraint::Unconstrained => SizeConstraint::Unconstrained,
    }
}

/// Effective total padding on an axis. On an `Exact` axis the padding yields to
/// the leftover space after the child (`frame − child`, capped at the declared
/// total, never negative) so a tight frame collapses padding instead of
/// clipping the child. On `AtMost`/`Unconstrained` axes the full declared
/// padding is kept — the child was measured against the shrunk proposal and so
/// already fits inside the content area.
fn effective_axis_padding(declared_total: f32, child_extent: f32, axis: SizeConstraint) -> f32 {
    match axis {
        SizeConstraint::Exact(n) => (n - child_extent).clamp(0.0, declared_total),
        SizeConstraint::AtMost(_) | SizeConstraint::Unconstrained => declared_total,
    }
}

/// Project one axis of incoming [`BoxConstraints`] back into the legacy
/// [`SizeConstraint`] vocabulary the button's sizing helpers
/// (`child_axis_constraint`, `effective_axis_padding`, `resolve_axis_size`)
/// were written against. A tight axis is an `Exact` frame, a bounded-but-loose
/// axis is `AtMost`, and an unbounded axis is `Unconstrained` — the inverse of
/// [`BoxConstraints::from_proposed`]. This keeps the (intricate, padding-collapse)
/// sizing algorithm byte-for-byte while letting it run off the new constraint
/// type. (A `min > 0` loose axis collapses to `AtMost(max)`; buttons are only
/// fed tight/loose/unbounded boxes in practice, so the lost floor is moot.)
#[inline]
fn axis_constraint(tight: bool, bounded: bool, max: f32) -> SizeConstraint {
    if tight {
        SizeConstraint::Exact(max)
    } else if bounded {
        SizeConstraint::AtMost(max)
    } else {
        SizeConstraint::Unconstrained
    }
}

impl Element for ButtonElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass port of the two-phase button layout. The intricate
        // padding-collapse + axis-sizing algorithm is preserved verbatim by
        // projecting the incoming `BoxConstraints` back into the per-axis
        // `SizeConstraint` vocabulary its helpers were written against
        // (`axis_constraint`), measuring the child through `ctx.layout_child`,
        // then folding the old `layout_children` positioning into the tail.
        //
        // UNCERTAIN: the old layout scoped a content `Environment` via
        // `ctx.scoped(&env, tx)` before measuring the child (resolved font
        // size/color for the label). The layout-time scope is still dropped
        // HERE even though `LayoutCtx::layout_child_in_env` exists and the
        // env-scoping wrappers thread through it since audit C-023 — the
        // button's content env would need the C-022 identity-cache treatment
        // on this hot path first. The child subtree is still BUILT under the
        // content env at build/rebuild, and render re-scopes via
        // `content_environment`, so text measured under the wrong env atoms
        // is the only exposure; flagged for green-up.
        let width_axis = axis_constraint(
            constraints.has_tight_width(),
            constraints.has_bounded_width(),
            constraints.max.width,
        );
        let height_axis = axis_constraint(
            constraints.has_tight_height(),
            constraints.has_bounded_height(),
            constraints.max.height,
        );

        let pad = self.style.padding;
        // Measure the child per-axis. An `Exact` axis is passed through at full
        // size so an intrinsically-sized child (text, icon) reports its true
        // natural size clamped to the frame — that is what lets a tight
        // `.frame_height/.frame_width` collapse padding instead of clipping the
        // label. `AtMost`/`Unconstrained` axes are shrunk by the declared
        // padding exactly as before, so wrapping content keeps wrapping within
        // the content area and padding is preserved (no regression for buttons
        // sized by their parent's available space).
        // A fill child should fill the *content* area (padding preserved); an
        // intrinsic child on a tight `Exact` axis is measured at full size so
        // its natural size is known and padding can yield. Decide per axis.
        let fill_w = self.child.wants_fill(Axis::Horizontal);
        let fill_h = self.child.wants_fill(Axis::Vertical);
        let child_w = child_axis_constraint(width_axis, pad.horizontal(), fill_w);
        let child_h = child_axis_constraint(height_axis, pad.vertical(), fill_h);
        // Project the per-axis `SizeConstraint` slots into a `[min, max]` box:
        // only `Exact` pins a floor, and `Unconstrained` is the only unbounded
        // axis (the inverse of `BoxConstraints::from_proposed`).
        let lo = |c: SizeConstraint| match c {
            SizeConstraint::Exact(v) => v,
            SizeConstraint::AtMost(_) | SizeConstraint::Unconstrained => 0.0,
        };
        let hi = |c: SizeConstraint| match c {
            SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => v,
            SizeConstraint::Unconstrained => f32::INFINITY,
        };
        let child_constraints = BoxConstraints::new(
            Size::new(lo(child_w), lo(child_h)),
            Size::new(hi(child_w), hi(child_h)),
        );
        self.child_size = ctx.layout_child(&mut self.child, child_constraints, true);

        // Effective padding: on an `Exact` axis reserve the leftover space
        // (frame − child) as padding, capped at the declared amount, so a tight
        // frame yields padding rather than clipping the child. Non-`Exact` axes
        // keep the full declared padding (the child already fits the content
        // area it was measured against).
        let eff_pad_h = effective_axis_padding(pad.horizontal(), self.child_size.width, width_axis);
        let eff_pad_v = effective_axis_padding(pad.vertical(), self.child_size.height, height_axis);
        // Scale the declared insets to the effective total, preserving the
        // left/right (top/bottom) ratio so asymmetric padding stays asymmetric.
        let h_scale = if pad.horizontal() > 0.0 {
            eff_pad_h / pad.horizontal()
        } else {
            1.0
        };
        let v_scale = if pad.vertical() > 0.0 {
            eff_pad_v / pad.vertical()
        } else {
            1.0
        };
        self.effective_padding = EdgeInsets::new(
            pad.top * v_scale,
            pad.right * h_scale,
            pad.bottom * v_scale,
            pad.left * h_scale,
        );

        let content_size = Size::new(
            self.child_size.width + eff_pad_h,
            self.child_size.height + eff_pad_v,
        );
        let size = Size::new(
            content_size.width.max(self.style.min_size.width),
            content_size.height.max(self.style.min_size.height),
        );

        let width = Self::resolve_axis_size(self.style.width_sizing, size.width, width_axis);
        let height = Self::resolve_axis_size(self.style.height_sizing, size.height, height_axis);
        // layout-v2: a control treats a parent `Exact` as a CEILING, not a
        // contract — `resolve_axis_size` already produced the styled/intrinsic
        // size clamped DOWN to the proposal. We must NOT raise it back up to a
        // tight constraint min (that is what `constraints.constrain` would do),
        // or a 22px button inside an Exact(_, 44) parent would stretch to 44.
        // Clamp only against the max so an over-large declared size can't
        // overflow the box; the lower bound is the control's own intent.
        // Parents that genuinely want to stretch a control must propose loose
        // constraints (post-cluster-1, stacks/frames loosen the cross axis), so
        // the control's sub-min return never reaches the owner's invariant.
        let own = Size::new(
            width.min(constraints.max.width),
            height.min(constraints.max.height),
        );

        // Fold the old `layout_children` arrange pass: position the child within
        // the content box (insets applied) and store its LOCAL bounds. Text/Label
        // children take the full content box; other children center. The old
        // recursion into `child.layout_children` is gone — `ctx.layout_child`
        // already laid the child's subtree out.
        let local_bounds = Rect::new(Point::ZERO, own);
        let content_bounds = local_bounds.inset(self.effective_padding);
        self.child_bounds[0] = if self.child_uses_full_content_bounds() {
            // Text / Label content fills the full padded content box so it can
            // center its glyphs across the whole height (vertical centering) and
            // ellipsize to the full width. layout-v2: the initial measurement
            // above was LOOSE (to learn natural size for padding-collapse), so it
            // returned the natural ~19.6px label height — re-lay the child out
            // TIGHT at the content box so its internal text fills that box. The
            // old two-phase engine did this in the separate `layout_children`
            // pass; the single pass folds it in here.
            self.child_size = ctx.layout_child(
                &mut self.child,
                BoxConstraints::tight(content_bounds.size),
                true,
            );
            content_bounds
        } else {
            // Main axis keeps the floor: there is no over-wide-child case to fix here,
            // and centering width is scoped out (see the vertical note below). An
            // over-wide non-text child stays left-pinned rather than overflowing both
            // edges.
            let x = content_bounds.origin.x
                + ((content_bounds.size.width - self.child_size.width) * 0.5).max(0.0);
            // Center on the cross axis WITHOUT a non-negative floor: a child
            // taller than the padding-shrunk content box (e.g. a pre-padded
            // HStack row in a fixed_height button) must straddle the frame
            // symmetrically, not be pinned to the top padding line (which reads
            // as bottom-aligned despite VerticalAlignment::Center). Fitting
            // children (child <= content) already have offset >= 0, unchanged.
            let y = content_bounds.origin.y
                + (content_bounds.size.height - self.child_size.height) * 0.5;
            Rect::from_xywh(x, y, self.child_size.width, self.child_size.height)
        };

        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        // Read state from bindings (with fallback for unmounted state)
        let is_pressed = self.pressed.try_get().unwrap_or(false);
        let is_hovered = self.hovered.try_get().unwrap_or(false);
        let is_focus_visible = self.focus_visible.try_get().unwrap_or(false);

        // Determine background color based on state
        let bg_color = if self.disabled {
            self.style.background.with_alpha(128) // 50% opacity
        } else if is_pressed {
            self.style.background_pressed
        } else if is_hovered {
            self.style.background_hovered
        } else {
            self.style.background
        };

        // Local bounds at origin
        let bounds = Rect::new(Point::ZERO, size);

        // Draw background
        let corner_radii = match self.style.shape {
            ButtonShape::Rounded => CornerRadii::all(self.style.corner_radius),
            ButtonShape::Capsule => CornerRadii::all(size.height * 0.5),
            ButtonShape::Rectangle => CornerRadii::ZERO,
            ButtonShape::CustomRadii(radii) => radii,
        };
        // Ambient resting glow sits behind everything (focus chrome + fill).
        self.render_resting_shadows(ctx, bounds, corner_radii);
        let show_focus = is_focus_visible && !self.disabled;
        if show_focus {
            self.render_focus_chrome(ctx, bounds, corner_radii);
        }

        let mut box_style = BoxStyle::new().fill(bg_color).corner_radii(corner_radii);
        if show_focus && let Some(keyline) = self.style.focus_keyline {
            box_style = box_style.stroke(keyline);
        }
        ctx.draw_rect(bounds, &box_style);

        // State-dependent border on the button edge (independent of focus
        // chrome). Hover/pressed fall back to the resting border when unset.
        let state_border = if is_pressed {
            self.style.border_pressed.or(self.style.border)
        } else if is_hovered {
            self.style.border_hovered.or(self.style.border)
        } else {
            self.style.border
        };
        if let Some(stroke) = state_border {
            ctx.draw_rect(
                bounds,
                &BoxStyle::new().stroke(stroke).corner_radii(corner_radii),
            );
        }

        let content_start = ctx.len();
        // `RenderContext::with_environment` takes an owned `Environment`,
        // so the cached `Arc` content has to be materialized as an owned
        // value here. `Environment::clone` reuses inner `Arc<dyn Any>`
        // pointers via `Arc::clone`, so the only allocation on this path
        // is the new `FxHashMap` shell — one allocation per render frame
        // per button instead of the three the helpers used to perform
        // (parent.child + insert + parent-snapshot Arc).
        let env = (*self.content_environment(ctx.environment())).clone();
        ctx.with_environment(env, |ctx| {
            self.retained.render(ctx);
            ctx.push_transform(Transform2D::from_translation(self.child_bounds[0].origin));
            self.child.render_culled(ctx, self.child_bounds[0].size);
            ctx.pop_transform();
        });
        // Hovered ink: the child's resting color is baked in at build, so
        // recolor the emitted content foreground here — the same render-time,
        // state-driven model the background-hover path uses. Applied before
        // the disabled dim (which never coincides with hover ink).
        if let Some(ink) = self.hovered_ink(is_hovered, is_pressed) {
            ctx.override_content_color_from(content_start, ink);
        }
        if self.disabled {
            ctx.multiply_opacity_from(
                content_start,
                button_content_style(&self.style).disabled_opacity,
            );
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_command_provider(&self) -> Option<&dyn CommandProvider> {
        Some(self)
    }

    fn as_command_provider_mut(&mut self) -> Option<&mut dyn CommandProvider> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        // `ButtonStyle::fill_width()` / `fill_height()` set the per-axis sizing
        // to `FillParent`, promising the button expands to the parent's
        // proposal on that axis. A `Stack`'s cross-axis fill pass
        // (`propose_cross_axis_fills`) only re-proposes `Exact(max_cross)` to
        // children that report `wants_fill(cross_axis) == true`, so without this
        // override a `fill_width` button inside a content-sized `VStack` is
        // skipped and silently keeps its natural width. Opting in here makes the
        // documented fill behavior compose inside stacks (and any other
        // fill-aware container). `Content`/`Fixed` axes stay `false`, so
        // intrinsically-sized buttons are unaffected.
        //
        // This is intentionally independent of `ceilings_axis` (ADR-027), which
        // governs how the button reacts to a *tight* `Exact` proposal it is
        // handed directly. Under the cross-fill pass's re-proposed
        // `Exact(max_cross)`, a `FillParent` axis genuinely resolves to
        // `max_cross` (see `resolve_axis_size`), so the owner's
        // `constrain(returned) == returned` invariant still holds.
        let sizing = match axis {
            Axis::Horizontal => self.style.width_sizing,
            Axis::Vertical => self.style.height_sizing,
        };
        matches!(sizing, ButtonAxisSizing::FillParent)
    }

    fn ceilings_axis(&self, _axis: Axis) -> bool {
        // SwiftUI-style ceiling sizing (ADR-027): a button treats a tight
        // `Exact` proposal on EITHER axis as a ceiling, returning its
        // intrinsic/styled size clamped DOWN to the proposal (see
        // `resolve_axis_size` and the `width.min(max)` / `height.min(max)`
        // clamp in `layout`). It never stretches to fill a tight constraint;
        // instead it centers its own content within the slot its parent gives
        // it. A `Frame` must therefore NOT re-propose `Exact` to a button to
        // re-center it — that would trip the owner's `constrain(returned) ==
        // returned` invariant for any sub-max button.
        true
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }

    fn cursor_style(&self) -> Option<CursorStyle> {
        self.cursor.resolve(self.disabled)
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }

    fn children(&self) -> &[ElementBox] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementBox] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn allows_passive_hover_descendant_hit_testing(&self) -> bool {
        true
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }
}

impl Focusable for ButtonElement {
    fn focus_behavior(&self) -> FocusBehavior {
        if self.disabled {
            FocusBehavior::disabled()
        } else {
            FocusBehavior::focusable()
        }
    }
}

impl CommandProvider for ButtonElement {
    fn on_command(
        &mut self,
        command: &Command,
        _ctx: &CommandContext,
        _bounds: Rect,
    ) -> EventOutcome {
        if command.id() == Command::ACTIVATE_ID {
            self.activate()
        } else {
            EventOutcome::ignored()
        }
    }
}

impl Accessible for ButtonElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let mut node = AccessibilityNode::new(AccessibilityRole::Button)
            .element_id(self.id)
            .state(AccessibilityState {
                focused: self.is_focused(),
                selected: false,
                toggled: None,
                expanded: None,
                multiselectable: false,
                disabled: self.disabled,
            });
        if !self.disabled {
            node = node
                .action(AccessibilityAction::Focus)
                .action(AccessibilityAction::Press);
        }
        if let Some(label) = &self.accessibility_label {
            node = node.name(label.clone());
        }
        Some(node)
    }

    fn is_semantic_boundary(&self) -> bool {
        true
    }
}

impl Lifecycle for ButtonElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for ButtonElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::MouseLeft { .. } => {
                // set() only marks dirty if value actually changes
                self.hovered.set(false);
                // Do NOT clear `pressed` on `MouseLeft`. The implicit pointer
                // capture from `EventOutcome::capture_current(ctx)` (returned on
                // press) keeps routing the eventual release event to this
                // element regardless of cursor position, so the natural
                // press → drag-out → drag-back → release-in flow has to be
                // preserved. macOS in fullscreen also fires spurious
                // `CursorLeft` events ~3ms after a press triggers a relayout,
                // even when the cursor has not actually moved out — clearing
                // press state here drops those clicks on the floor.
                EventOutcome::handled()
            }
            InputEvent::FocusLost { .. } => {
                self.focused.set(false);
                self.focus_visible.set(false);
                EventOutcome::handled()
            }
            _ if self.disabled => EventOutcome::ignored(),
            // Handle synthesized hover events from the container
            InputEvent::PointerEntered { .. } => {
                // set() only marks dirty if value actually changes
                self.hovered.set(true);
                EventOutcome::handled()
            }
            InputEvent::FocusGained { visible, .. } => {
                self.focused.set(true);
                self.focus_visible.set(*visible);
                EventOutcome::handled()
            }
            InputEvent::FocusVisibilityChanged { visible, .. } => {
                self.focus_visible.set(*visible);
                EventOutcome::handled()
            }
            InputEvent::Keyboard { event, .. } => self.activate_from_keyboard(event),
            // Track hover based on mouse position (fallback if not using centralized hover)
            InputEvent::MouseMoved { x, y, .. } => {
                let point = crate::layout::Point::new(*x, *y);
                let now_hovered = bounds.contains(point);
                // set() only marks dirty if value actually changes
                self.hovered.set(now_hovered);
                // MouseMoved is a broadcast event, don't consume it
                EventOutcome::ignored()
            }
            InputEvent::MouseButton {
                button,
                pressed,
                x,
                y,
                ..
            } => {
                if *button != MouseButton::Left || !*pressed {
                    return EventOutcome::ignored();
                }
                let point = Point::new(*x, *y);
                if !bounds.contains(point) {
                    return EventOutcome::ignored();
                }
                self.pressed.set(true);
                if !ctx.request_session(PointerSession::cooperative(
                    PointerId::mouse_button(MouseButton::Left),
                    self.id,
                    point,
                    Box::new(ButtonPressHandler),
                )) {
                    self.pressed.set(false);
                    return EventOutcome::ignored();
                }
                EventOutcome::capture_current(ctx)
            }
            _ => EventOutcome::ignored(),
        }
    }
}
